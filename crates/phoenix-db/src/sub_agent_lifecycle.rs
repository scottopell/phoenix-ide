use super::*;
use phoenix_core::domain::sm_state::{ContinueSubagentInput, SubAgentMode, ToolInput};

#[derive(Clone, Copy)]
enum ExistingChildTerminal {
    RequireExactProjection,
    ReturnAuthenticOutcome,
}

struct ChildTerminalProjection {
    state: ConvState,
    cause: SubAgentTerminalCause,
    /// The receipt this call committed, if it committed one.
    receipt: Option<Message>,
}

/// Allocates the receipt's sequence. Called only once a receipt is certain to be
/// inserted; if the transaction then fails, the caller owns the allocated number.
pub type ReceiptSequence<'a> = &'a (dyn Fn() -> i64 + Send + Sync);

/// Answer the child's submitting call in the transaction that accepts it. The
/// newest agent message must carry exactly that submission; anything else is
/// left for startup repair, which labels it.
async fn write_submission_receipt_tx(
    tx: &mut Transaction<'_, Sqlite>,
    child_conversation_id: &str,
    state_json: &str,
    cause: SubAgentTerminalCause,
    terminal_at: DateTime<Utc>,
    allocate_sequence: ReceiptSequence<'_>,
) -> DbResult<Option<Message>> {
    let rows: Vec<OrphanToolHistoryRow> = sqlx::query_as(NEWEST_ROUND_SQL)
        .bind(child_conversation_id)
        .fetch_all(&mut **tx)
        .await?;
    // The rows are read under the write lock, so the newest assistant message is
    // the one this terminal accepts whatever the clock has done since.
    let Some((assistant_id, tool_use_id, text)) =
        sub_agent_submission(&rows, state_json, cause.as_db_str())
    else {
        return Ok(None);
    };
    let answered = rows.iter().any(|(_, _, message_type, content, _)| {
        message_type == "tool"
            && serde_json::from_str::<ToolContent>(content)
                .is_ok_and(|result| result.tool_use_id == tool_use_id)
    });
    if answered {
        return Ok(None);
    }
    let receipt = Message {
        origin: InputOrigin::SystemGenerated,
        message_id: phoenix_core::domain::tool_result_identity::tool_result_message_id(
            assistant_id,
            &tool_use_id,
        ),
        conversation_id: child_conversation_id.to_string(),
        sequence_id: allocate_sequence(),
        message_type: MessageType::Tool,
        content: MessageContent::Tool(ToolContent::new(&tool_use_id, text, false)),
        display_data: None,
        usage_data: None,
        created_at: terminal_at,
    };
    insert_message_tx(tx, &receipt).await?;
    Ok(Some(receipt))
}

#[derive(Debug)]
struct ParentReconcileSource {
    transcript_generation: i64,
    active_turn: Option<(i64, i64)>,
}

impl ParentReconcileSource {
    fn from_row(row: &sqlx::sqlite::SqliteRow) -> DbResult<Self> {
        let active_turn = match (
            row.try_get::<Option<i64>, _>("turn_id")?,
            row.try_get::<Option<i64>, _>("turn_generation")?,
        ) {
            (Some(turn), Some(generation)) => Some((turn, generation)),
            (None, None) => None,
            _ => {
                return Err(lifecycle_conflict(
                    "parent reconciliation has a partial turn source",
                ))
            }
        };
        Ok(Self {
            transcript_generation: row.try_get("transcript_generation")?,
            active_turn,
        })
    }
}

impl Database {
    pub async fn establish_live_parent_reconcile_action(
        &self,
        conversation_id: &str,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<()>> {
        self.establish_live_parent_reconcile_action_with_cut(
            conversation_id,
            TerminalEvidenceTransactionCut::None,
        )
        .await
    }

    async fn establish_live_parent_reconcile_action_with_cut(
        &self,
        conversation_id: &str,
        cut: TerminalEvidenceTransactionCut,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<()>> {
        use crate::workflow::LocalAuthorityResult;
        let mut tx = match self.pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        let prepared = async {
            let row = sqlx::query(
                "SELECT c.transcript_generation, t.turn_id, t.generation AS turn_generation
                 FROM conversations c LEFT JOIN durable_turns t ON t.conversation_id = c.id
                 AND t.owns_conversation = 1 AND t.terminal_kind IS NULL WHERE c.id = ?1",
            )
            .bind(conversation_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| DbError::ConversationNotFound(conversation_id.into()))?;
            let source = ParentReconcileSource::from_row(&row)?;
            sqlx::query(ESTABLISH_PARENT_RECONCILE_ACTION_SQL)
                .bind(conversation_id)
                .bind(phoenix_time::utc_now().to_rfc3339())
                .execute(&mut *tx)
                .await?;
            Ok::<_, DbError>(source)
        }
        .await;
        let source = match prepared {
            Ok(source) => source,
            Err(error) => {
                return match tx.rollback().await {
                    Ok(()) => LocalAuthorityResult::DurableFactEstablished(Err(error)),
                    Err(_) => LocalAuthorityResult::DurableFactUnclassified,
                }
            }
        };
        if cut == TerminalEvidenceTransactionCut::BeforeCommit {
            return match tx.rollback().await {
                Ok(()) => LocalAuthorityResult::DurableFactEstablished(Err(
                    DbError::Serialization("injected parent reconciliation rollback".into()),
                )),
                Err(_) => LocalAuthorityResult::DurableFactUnclassified,
            };
        }
        if let Err(error) = cut.commit(tx).await {
            tracing::warn!(%conversation_id, %error, "classifying parent reconciliation commit");
            if cut.classifier_unavailable() {
                self.pool.close().await;
            }
            return self
                .classify_live_parent_reconcile_action(conversation_id, &source)
                .await;
        }
        LocalAuthorityResult::DurableFactEstablished(Ok(()))
    }

    async fn classify_live_parent_reconcile_action(
        &self,
        conversation_id: &str,
        source: &ParentReconcileSource,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<()>> {
        use crate::workflow::LocalAuthorityResult;
        let observed = sqlx::query_scalar::<_, bool>(
            "SELECT action = 'Reconcile' AND transcript_generation = ?2
             AND turn_id IS ?3 AND turn_generation IS ?4
             FROM startup_parent_actions WHERE conversation_id = ?1",
        )
        .bind(conversation_id)
        .bind(source.transcript_generation)
        .bind(source.active_turn.map(|(turn, _)| turn))
        .bind(source.active_turn.map(|(_, generation)| generation))
        .fetch_optional(&self.pool)
        .await;
        match observed {
            Ok(Some(true)) => LocalAuthorityResult::DurableFactEstablished(Ok(())),
            Ok(Some(false) | None) | Err(_) => LocalAuthorityResult::DurableFactUnclassified,
        }
    }
}

pub(crate) fn terminal_sub_agent_outcome(
    state: ConvState,
    cause: Option<SubAgentTerminalCause>,
) -> Option<phoenix_core::domain::sm_state::SubAgentOutcome> {
    use phoenix_core::domain::sm_state::SubAgentOutcome;
    if let ConvState::Completed { result } = state {
        Some(
            if cause == Some(SubAgentTerminalCause::ImplicitCompletion) {
                SubAgentOutcome::ImplicitCompletion { result }
            } else {
                SubAgentOutcome::Success { result }
            },
        )
    } else if let ConvState::Failed { error, error_kind } = state {
        Some(match cause {
            Some(SubAgentTerminalCause::TimedOut) => SubAgentOutcome::TimedOut,
            Some(SubAgentTerminalCause::BudgetExhausted)
                if error_kind == ErrorKind::TurnLimitExhausted =>
            {
                SubAgentOutcome::BudgetExhausted {
                    report: (!error.is_empty()).then_some(error),
                }
            }
            Some(SubAgentTerminalCause::TurnLimit)
                if error_kind == ErrorKind::TurnLimitExhausted =>
            {
                SubAgentOutcome::BudgetExhausted {
                    report: (!error.trim().is_empty()
                        && error != "Sub-agent exceeded turn limit with no terminal output")
                        .then_some(error),
                }
            }
            _ => SubAgentOutcome::Failure { error, error_kind },
        })
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAgentExecutionAuthority {
    ReadOnly,
    WriteCapable,
}

impl SubAgentExecutionAuthority {
    const fn as_db_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WriteCapable => "write_capable",
        }
    }

    fn from_db_str(value: &str) -> DbResult<Self> {
        match value {
            "read_only" => Ok(Self::ReadOnly),
            "write_capable" => Ok(Self::WriteCapable),
            other => Err(DbError::Serialization(format!(
                "unknown sub-agent execution authority {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAgentTerminalCause {
    SubmitResult,
    SubmitError,
    TimedOut,
    Cancelled,
    TurnLimit,
    BudgetExhausted,
    ImplicitCompletion,
    RuntimeFailure,
    ContextExhausted,
}

impl SubAgentTerminalCause {
    const fn as_db_str(self) -> &'static str {
        match self {
            Self::SubmitResult => "submit_result",
            Self::SubmitError => "submit_error",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::TurnLimit => "turn_limit",
            Self::BudgetExhausted => "budget_exhausted",
            Self::ImplicitCompletion => "implicit_completion",
            Self::RuntimeFailure => "runtime_failure",
            Self::ContextExhausted => "context_exhausted",
        }
    }

    pub(super) fn from_db_str(value: &str) -> DbResult<Self> {
        match value {
            "submit_result" => Ok(Self::SubmitResult),
            "submit_error" => Ok(Self::SubmitError),
            "timed_out" => Ok(Self::TimedOut),
            "cancelled" => Ok(Self::Cancelled),
            "turn_limit" => Ok(Self::TurnLimit),
            "budget_exhausted" => Ok(Self::BudgetExhausted),
            "implicit_completion" => Ok(Self::ImplicitCompletion),
            "runtime_failure" => Ok(Self::RuntimeFailure),
            "context_exhausted" => Ok(Self::ContextExhausted),
            other => Err(DbError::Serialization(format!(
                "unknown sub-agent terminal cause {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubAgentRunAdmission {
    pub child_conversation_id: String,
    pub execution_authority: SubAgentExecutionAuthority,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubAgentChildAdmission {
    pub run: SubAgentRunAdmission,
    pub slug: String,
    pub environment: phoenix_core::domain::sm_state::ConversationExecutionEnvironment,
    pub model: String,
    pub conv_mode: ConvMode,
    pub llm_language: phoenix_core::llm_language::LlmLanguage,
    pub connection: String,
    pub effort: Option<ModelEffort>,
    pub persona: Option<String>,
    pub initial_message_id: String,
    pub initial_task: String,
    pub max_turns: u32,
    pub timeout_millis: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AtomicSubAgentBatchAdmission {
    pub batch_id: String,
    pub parent_conversation_id: String,
    pub parent_scope: Option<WorkScopeId>,
    pub parallel_work_qualified: bool,
    pub children: Vec<SubAgentChildAdmission>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubAgentInitialDispatch {
    pub outcome: SubAgentInitialDispatchOutcome,
    pub max_turns: u32,
    pub timeout_millis: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubAgentBatchAdmission {
    pub batch_id: String,
    pub parent_conversation_id: String,
    pub parallel_work_qualified: bool,
    pub runs: Vec<SubAgentRunAdmission>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAgentBatchAdmissionOutcome {
    Admitted,
    Replayed,
}

#[derive(Clone, Copy)]
enum SubAgentAdmissionCommit {
    Normal,
    #[cfg(test)]
    CommittedError,
    #[cfg(test)]
    RolledBackError,
    #[cfg(test)]
    CommittedLookupUnavailable,
}

impl SubAgentAdmissionCommit {
    async fn execute(self, transaction: Transaction<'_, Sqlite>) -> DbResult<()> {
        match self {
            Self::Normal => transaction.commit().await.map_err(Into::into),
            #[cfg(test)]
            Self::CommittedError | Self::CommittedLookupUnavailable => {
                transaction.commit().await?;
                Err(DbError::Serialization(
                    "injected sub-agent admission commit acknowledgement failure".into(),
                ))
            }
            #[cfg(test)]
            Self::RolledBackError => {
                transaction.rollback().await?;
                Err(DbError::Serialization(
                    "injected sub-agent admission commit failure".into(),
                ))
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SubAgentAcceptanceCommit {
    Normal,
    #[cfg(test)]
    CommittedError,
    #[cfg(test)]
    RolledBackError,
    #[cfg(test)]
    CommittedLookupUnavailable,
}

impl SubAgentAcceptanceCommit {
    async fn execute(self, transaction: Transaction<'_, Sqlite>) -> DbResult<()> {
        match self {
            Self::Normal => transaction.commit().await.map_err(Into::into),
            #[cfg(test)]
            Self::CommittedError | Self::CommittedLookupUnavailable => {
                transaction.commit().await?;
                Err(DbError::Serialization(
                    "injected sub-agent acceptance commit acknowledgement failure".into(),
                ))
            }
            #[cfg(test)]
            Self::RolledBackError => {
                transaction.rollback().await?;
                Err(DbError::Serialization(
                    "injected sub-agent acceptance commit failure".into(),
                ))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAgentInitialDispatchOutcome {
    Claimed,
    AlreadyClaimed,
    CancelledBeforeDispatch,
    AlreadyTerminal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubAgentInitialDispatchAuthority {
    Established(SubAgentInitialDispatch),
    Rejected(String),
    Unclassified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAgentCancellationOutcome {
    CancelledBeforeDispatch,
    DeliverToRuntime(SubAgentTerminalCause),
    AlreadyRequested,
    AlreadyTerminal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAgentTerminalOutcome {
    Recorded,
    Replayed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubAgentParentAcceptanceOutcome {
    Accepted,
    Replayed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwedSubAgentTerminal {
    pub run_id: String,
    pub parent_conversation_id: String,
    pub child_conversation_id: String,
    pub cause: SubAgentTerminalCause,
    pub terminal_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnactivatedSubAgentTerminal {
    pub run_id: String,
    pub child_conversation_id: String,
    pub mode: SubAgentMode,
    pub outcome: phoenix_core::domain::sm_state::SubAgentOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubAgentSpawnInvocation {
    pub parent_conversation_id: String,
    pub assistant_message_id: String,
    pub tool_use_id: String,
    pub batch_id: String,
}

impl SubAgentSpawnInvocation {
    #[must_use]
    pub fn owns_state(&self, state: &ConvState) -> bool {
        if let ConvState::ToolExecuting {
            current_tool,
            assistant_message,
            ..
        } = state
        {
            return current_tool.id == self.tool_use_id
                && matches!(current_tool.name(), "spawn_agents" | "continue_subagent")
                && assistant_message.message_id == self.assistant_message_id;
        }
        matches!(state, ConvState::CancellingTool {
                tool_use_id,
                assistant_message,
                ..
            } if *tool_use_id == self.tool_use_id
                    && assistant_message.message_id == self.assistant_message_id
        )
    }
}

#[derive(Debug, Clone)]
pub struct SubAgentContinuationAdmission {
    pub run_id: String,
    pub mode: SubAgentMode,
    pub replayed: bool,
    pub instruction: Option<Message>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubAgentContinuationOrigin {
    pub parent_conversation_id: String,
    pub assistant_message_id: String,
    pub tool_use_id: String,
    pub child_conversation_id: String,
}

const CONTINUATION_INSTRUCTION: &str = "Continue the prior assignment.";

pub const CONTINUATION_RUN_REFUSAL: &str = "Cannot continue: the child may be unavailable to the current parent, or the run may not be the latest run or may not have been accepted by the parent. Re-read the latest owned result, if available, and use its child_id and after_run_id.";

const CONTINUATION_ADMISSION_LOOKUP: &str = "
    SELECT r.run_id, r.child_conversation_id, r.predecessor_run_id, r.max_turns,
           r.execution_authority, r.instruction_supplied, m.content
    FROM sub_agent_batches b
    JOIN sub_agent_runs r ON r.batch_id = b.batch_id
    JOIN messages m ON m.message_id = 'sub-agent-continuation:' || r.run_id
                   AND m.conversation_id = r.child_conversation_id
    WHERE b.parent_conversation_id = ?1
      AND b.origin_assistant_message_id = ?2 AND b.origin_tool_use_id = ?3
      AND r.predecessor_run_id IS NOT NULL";

fn mode_for_sub_agent_authority(authority: SubAgentExecutionAuthority) -> SubAgentMode {
    match authority {
        SubAgentExecutionAuthority::ReadOnly => SubAgentMode::Explore,
        SubAgentExecutionAuthority::WriteCapable => SubAgentMode::Work,
    }
}

fn read_continuation_replay(
    row: &sqlx::sqlite::SqliteRow,
    input: &ContinueSubagentInput,
) -> DbResult<SubAgentContinuationAdmission> {
    let stored_content: serde_json::Value = serde_json::from_str(row.try_get("content")?)
        .map_err(|error| DbError::Serialization(error.to_string()))?;
    let message = MessageContent::from_stored_json(MessageType::User, stored_content)
        .map_err(DbError::Serialization)?;
    let expected = MessageContent::user(
        input
            .instruction
            .as_deref()
            .unwrap_or(CONTINUATION_INSTRUCTION),
    );
    if row.try_get::<String, _>("child_conversation_id")? != input.child_id
        || row.try_get::<String, _>("predecessor_run_id")? != input.after_run_id
        || row.try_get::<u32, _>("max_turns")? != input.additional_turns
        || row.try_get::<bool, _>("instruction_supplied")? != input.instruction.is_some()
        || message != expected
    {
        return Err(lifecycle_conflict(
            "continuation call was already admitted with different arguments",
        ));
    }
    Ok(SubAgentContinuationAdmission {
        run_id: row.try_get("run_id")?,
        mode: mode_for_sub_agent_authority(SubAgentExecutionAuthority::from_db_str(
            row.try_get("execution_authority")?,
        )?),
        replayed: true,
        instruction: None,
    })
}

#[derive(Debug, Clone)]
pub struct UnactivatedSubAgentMembership {
    pub invocation: SubAgentSpawnInvocation,
    pub previous_state: ConvState,
    pub members: Vec<phoenix_core::domain::sm_state::PendingSubAgent>,
}

impl UnactivatedSubAgentMembership {
    /// # Errors
    /// Returns a lifecycle conflict for a different origin or inconsistent members.
    pub fn reconciled_state(&self) -> DbResult<ConvState> {
        if !self.invocation.owns_state(&self.previous_state) {
            return Err(lifecycle_conflict(
                "unactivated membership lost its exact spawn origin",
            ));
        }
        let mut state = self.previous_state.clone();
        let (ConvState::ToolExecuting {
            pending_sub_agents: pending,
            ..
        }
        | ConvState::CancellingTool {
            pending_sub_agents: pending,
            ..
        }) = &mut state
        else {
            unreachable!("spawn origin checked")
        };
        let mut seen = std::collections::HashSet::new();
        for member in &self.members {
            if !seen.insert(&member.agent_id) {
                return Err(lifecycle_conflict("duplicate unactivated member"));
            }
            match pending
                .iter()
                .find(|existing| existing.agent_id == member.agent_id)
            {
                Some(existing) if existing != member => {
                    return Err(lifecycle_conflict(
                        "unactivated member differs from parent pending",
                    ))
                }
                Some(_) => {}
                None => pending.push(member.clone()),
            }
        }
        Ok(state)
    }
}

#[derive(PartialEq)]
struct UnactivatedChildProjection {
    run_id: String,
    state: String,
    cancellation_at: i64,
    terminal_at: i64,
    cause: String,
}

fn unix_micros_to_datetime(value: i64) -> DbResult<DateTime<Utc>> {
    DateTime::<Utc>::from_timestamp_micros(value).ok_or_else(|| {
        DbError::Serialization(format!("invalid sub-agent lifecycle timestamp {value}"))
    })
}

fn lifecycle_conflict(message: impl Into<String>) -> DbError {
    DbError::SubAgentLifecycleConflict(message.into())
}

fn validate_batch_input(batch: &SubAgentBatchAdmission) -> DbResult<()> {
    if batch.batch_id.trim().is_empty() || batch.parent_conversation_id.trim().is_empty() {
        return Err(lifecycle_conflict("batch and parent ids must be non-empty"));
    }
    if batch.runs.is_empty() {
        return Err(lifecycle_conflict(
            "a sub-agent batch must contain at least one run",
        ));
    }
    let mut child_ids = std::collections::HashSet::with_capacity(batch.runs.len());
    for run in &batch.runs {
        if run.child_conversation_id.trim().is_empty() {
            return Err(lifecycle_conflict(
                "child conversation id must be non-empty",
            ));
        }
        if !child_ids.insert(run.child_conversation_id.as_str()) {
            return Err(lifecycle_conflict(format!(
                "duplicate child conversation {}",
                run.child_conversation_id
            )));
        }
    }
    if !batch.parallel_work_qualified
        && batch
            .runs
            .iter()
            .filter(|run| run.execution_authority == SubAgentExecutionAuthority::WriteCapable)
            .count()
            > 1
    {
        return Err(lifecycle_conflict(
            "unqualified parent cannot admit multiple write-capable runs",
        ));
    }
    Ok(())
}

async fn existing_batch_matches(
    tx: &mut Transaction<'_, Sqlite>,
    batch: &SubAgentBatchAdmission,
) -> DbResult<Option<bool>> {
    let Some(header) = sqlx::query(
        "SELECT parent_conversation_id, parallel_work_qualified
         FROM sub_agent_batches WHERE batch_id = ?1",
    )
    .bind(&batch.batch_id)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(None);
    };
    if header.try_get::<String, _>("parent_conversation_id")? != batch.parent_conversation_id
        || header.try_get::<bool, _>("parallel_work_qualified")? != batch.parallel_work_qualified
    {
        return Ok(Some(false));
    }
    let rows = sqlx::query(
        "SELECT child_conversation_id, execution_authority
         FROM sub_agent_runs WHERE batch_id = ?1 ORDER BY ordinal",
    )
    .bind(&batch.batch_id)
    .fetch_all(&mut **tx)
    .await?;
    if rows.len() != batch.runs.len() {
        return Ok(Some(false));
    }
    for (row, expected) in rows.iter().zip(&batch.runs) {
        if row.try_get::<String, _>("child_conversation_id")? != expected.child_conversation_id
            || SubAgentExecutionAuthority::from_db_str(
                &row.try_get::<String, _>("execution_authority")?,
            )? != expected.execution_authority
        {
            return Ok(Some(false));
        }
    }
    Ok(Some(true))
}

#[allow(clippy::missing_errors_doc)]
impl Database {
    pub async fn sub_agent_run_for_child(&self, child_id: &str) -> DbResult<(String, u32, u64)> {
        let (run_id, max_turns, timeout_millis) = sqlx::query_as::<_, (String, u32, i64)>(
            "SELECT run_id, max_turns, timeout_millis FROM sub_agent_runs
             WHERE child_conversation_id = ?1 AND superseded_terminal_state IS NULL",
        )
        .bind(child_id)
        .fetch_one(&self.pool)
        .await?;
        let timeout_millis = u64::try_from(timeout_millis)
            .map_err(|_| lifecycle_conflict("invalid sub-agent timeout"))?;
        Ok((run_id, max_turns, timeout_millis))
    }

    pub async fn sub_agent_child_for_run(&self, run_id: &str) -> DbResult<String> {
        sqlx::query_scalar("SELECT child_conversation_id FROM sub_agent_runs WHERE run_id = ?1")
            .bind(run_id)
            .fetch_one(&self.pool)
            .await
            .map_err(Into::into)
    }

    pub async fn sub_agent_terminal_outcome_for_run(
        &self,
        run_id: &str,
    ) -> DbResult<Option<phoenix_core::domain::sm_state::SubAgentOutcome>> {
        let terminal = sqlx::query_as::<_, (String, String)>(
            "SELECT COALESCE(r.superseded_terminal_state, c.state), r.terminal_cause
             FROM sub_agent_runs r JOIN conversations c ON c.id = r.child_conversation_id
             WHERE r.run_id = ?1 AND r.terminal_cause IS NOT NULL",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        terminal
            .map(|(state, cause)| {
                let state = serde_json::from_str(&state)
                    .map_err(|error| DbError::Serialization(error.to_string()))?;
                terminal_sub_agent_outcome(state, Some(SubAgentTerminalCause::from_db_str(&cause)?))
                    .ok_or_else(|| {
                        lifecycle_conflict("sub-agent run has no authentic terminal projection")
                    })
            })
            .transpose()
    }

    pub async fn sub_agent_continuation_replay(
        &self,
        invocation: &SubAgentSpawnInvocation,
        input: &ContinueSubagentInput,
    ) -> DbResult<Option<SubAgentContinuationAdmission>> {
        let row = sqlx::query(CONTINUATION_ADMISSION_LOOKUP)
            .bind(&invocation.parent_conversation_id)
            .bind(&invocation.assistant_message_id)
            .bind(&invocation.tool_use_id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref()
            .map(|row| read_continuation_replay(row, input))
            .transpose()
    }

    pub async fn sub_agent_continuation_origin(
        &self,
        run_id: &str,
    ) -> DbResult<Option<SubAgentContinuationOrigin>> {
        let row = sqlx::query(
            "SELECT r.child_conversation_id, b.parent_conversation_id, b.origin_assistant_message_id,
                    b.origin_tool_use_id
             FROM sub_agent_runs r JOIN sub_agent_batches b ON b.batch_id = r.batch_id
             WHERE r.run_id = ?1 AND r.predecessor_run_id IS NOT NULL",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            Ok(SubAgentContinuationOrigin {
                parent_conversation_id: row.try_get("parent_conversation_id")?,
                assistant_message_id: row.try_get("origin_assistant_message_id")?,
                tool_use_id: row.try_get("origin_tool_use_id")?,
                child_conversation_id: row.try_get("child_conversation_id")?,
            })
        })
        .transpose()
    }

    pub async fn is_sub_agent_continuation_parent(
        &self,
        parent_id: &str,
        child_id: &str,
    ) -> DbResult<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM sub_agent_continuation_parents
                 WHERE parent_conversation_id = ?1 AND child_conversation_id = ?2
             )",
        )
        .bind(parent_id)
        .bind(child_id)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn admit_sub_agent_continuation(
        &self,
        invocation: &SubAgentSpawnInvocation,
        input: &ContinueSubagentInput,
        parent_scope: Option<&WorkScopeId>,
        parallel_work_qualified: bool,
        timeout_millis: u64,
        now: DateTime<Utc>,
        instruction_sequence: i64,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<SubAgentContinuationAdmission>> {
        use crate::workflow::LocalAuthorityResult;
        let mut tx = match self.pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        let admission = Self::prepare_sub_agent_continuation(
            &mut tx,
            invocation,
            input,
            parent_scope,
            parallel_work_qualified,
            timeout_millis,
            now,
            instruction_sequence,
        )
        .await;
        let admission = match admission {
            Ok(admission) => admission,
            Err(error) => {
                return match tx.rollback().await {
                    Ok(()) => LocalAuthorityResult::DurableFactEstablished(Err(error)),
                    Err(_) => LocalAuthorityResult::DurableFactUnclassified,
                };
            }
        };
        if admission.replayed {
            return LocalAuthorityResult::DurableFactEstablished(
                tx.rollback().await.map(|()| admission).map_err(Into::into),
            );
        }
        if let Err(error) = tx.commit().await {
            let matches = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM sub_agent_runs r
                 JOIN sub_agent_batches b ON b.batch_id = r.batch_id
                 JOIN messages m ON m.message_id = 'sub-agent-continuation:' || r.run_id
                                AND m.conversation_id = r.child_conversation_id
                 WHERE r.run_id = ?1 AND b.parent_conversation_id = ?2
                   AND b.origin_assistant_message_id = ?3 AND b.origin_tool_use_id = ?4)",
            )
            .bind(&admission.run_id)
            .bind(&invocation.parent_conversation_id)
            .bind(&invocation.assistant_message_id)
            .bind(&invocation.tool_use_id)
            .fetch_one(&self.pool)
            .await;
            return match matches {
                Ok(true) => LocalAuthorityResult::DurableFactEstablished(Ok(admission)),
                Ok(false) => LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
                Err(_) => LocalAuthorityResult::DurableFactUnclassified,
            };
        }
        LocalAuthorityResult::DurableFactEstablished(Ok(admission))
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn prepare_sub_agent_continuation(
        tx: &mut Transaction<'_, Sqlite>,
        invocation: &SubAgentSpawnInvocation,
        input: &ContinueSubagentInput,
        parent_scope: Option<&WorkScopeId>,
        parallel_work_qualified: bool,
        timeout_millis: u64,
        now: DateTime<Utc>,
        instruction_sequence: i64,
    ) -> DbResult<SubAgentContinuationAdmission> {
        let existing = sqlx::query(CONTINUATION_ADMISSION_LOOKUP)
            .bind(&invocation.parent_conversation_id)
            .bind(&invocation.assistant_message_id)
            .bind(&invocation.tool_use_id)
            .fetch_optional(&mut **tx)
            .await?;
        if let Some(row) = existing {
            return read_continuation_replay(&row, input);
        }
        let timeout_millis = i64::try_from(timeout_millis)
            .ok()
            .filter(|timeout| *timeout > 0)
            .ok_or_else(|| lifecycle_conflict("invalid sub-agent timeout"))?;
        if input.additional_turns == 0
            || input
                .instruction
                .as_ref()
                .is_some_and(|text| text.trim().is_empty())
        {
            return Err(lifecycle_conflict(
                "continuation needs a positive budget and any instruction must be nonblank",
            ));
        }
        let record = sqlx::query(
            "SELECT child.state AS child_state, parent.state AS parent_state,
                    parent.work_scope_id AS parent_scope, r.execution_authority, r.terminal_cause
             FROM sub_agent_runs r
             JOIN conversations child ON child.id = r.child_conversation_id
             JOIN sub_agent_continuation_parents authorized ON authorized.child_conversation_id = child.id
             JOIN conversations parent ON parent.id = authorized.parent_conversation_id
             WHERE r.run_id = ?1 AND child.id = ?2 AND parent.id = ?3
               AND r.parent_accepted_at_unix_micros IS NOT NULL
               AND r.superseded_terminal_state IS NULL",
        )
        .bind(&input.after_run_id)
        .bind(&input.child_id)
        .bind(&invocation.parent_conversation_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| lifecycle_conflict(CONTINUATION_RUN_REFUSAL))?;
        let actual_parent_scope: Option<String> = record.try_get("parent_scope")?;
        if actual_parent_scope.as_deref() != parent_scope.map(WorkScopeId::as_str) {
            return Err(lifecycle_conflict(
                "parent WorkScope changed before continuation admission",
            ));
        }
        let parent_state: ConvState = serde_json::from_str(record.try_get("parent_state")?)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        if !matches!(parent_state, ConvState::ToolExecuting { ref current_tool, .. }
            if matches!(&current_tool.input, ToolInput::ContinueSubagent(request) if request == input))
            || !invocation.owns_state(&parent_state)
        {
            return Err(lifecycle_conflict(
                "continuation lost its exact selected parent call",
            ));
        }
        let authority =
            SubAgentExecutionAuthority::from_db_str(record.try_get("execution_authority")?)?;
        let old_state: String = record.try_get("child_state")?;
        let child_state: ConvState = serde_json::from_str(&old_state)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        let cause = SubAgentTerminalCause::from_db_str(record.try_get("terminal_cause")?)?;
        match (cause, child_state) {
            (SubAgentTerminalCause::SubmitResult, ConvState::Completed { .. }) => {
                if input.instruction.is_none() {
                    return Err(lifecycle_conflict(
                        "a completed run requires a follow-up instruction",
                    ));
                }
                let newest: Vec<OrphanToolHistoryRow> = sqlx::query_as(NEWEST_ROUND_SQL)
                    .bind(&input.child_id)
                    .fetch_all(&mut **tx)
                    .await?;
                let opening_sequence: Option<i64> =
                    sqlx::query_scalar("SELECT sequence_id FROM messages WHERE message_id = ?1")
                        .bind(format!("sub-agent-continuation:{}", input.after_run_id))
                        .fetch_optional(&mut **tx)
                        .await?;
                let submission = sub_agent_submission(&newest, &old_state, cause.as_db_str());
                if !submission.is_some_and(|(assistant_id, _, _)| {
                    newest.iter().any(|(message_id, seq, _, _, _)| {
                        message_id == assistant_id
                            && opening_sequence.is_none_or(|opening| *seq > opening)
                    })
                }) {
                    return Err(lifecycle_conflict(
                        "the preceding run did not explicitly submit a result",
                    ));
                }
            }
            (
                SubAgentTerminalCause::TurnLimit | SubAgentTerminalCause::BudgetExhausted,
                ConvState::Failed {
                    error_kind: ErrorKind::TurnLimitExhausted,
                    ..
                },
            ) => {}
            _ => {
                return Err(lifecycle_conflict(
                    "run outcome is not eligible for continuation",
                ))
            }
        }
        sqlx::query("UPDATE sub_agent_runs SET superseded_terminal_state = ?2 WHERE run_id = ?1")
            .bind(&input.after_run_id)
            .bind(old_state)
            .execute(&mut **tx)
            .await?;
        sqlx::query(ESTABLISH_PARENT_RECONCILE_ACTION_SQL)
            .bind(&invocation.parent_conversation_id)
            .bind(now.to_rfc3339())
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "INSERT INTO sub_agent_batches (
                batch_id, parent_conversation_id, parallel_work_qualified, admitted_at_unix_micros,
                origin_assistant_message_id, origin_tool_use_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&invocation.batch_id)
        .bind(&invocation.parent_conversation_id)
        .bind(parallel_work_qualified)
        .bind(now.timestamp_micros())
        .bind(&invocation.assistant_message_id)
        .bind(&invocation.tool_use_id)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO sub_agent_runs (
                 child_conversation_id, batch_id, predecessor_run_id, instruction_supplied, ordinal,
                 execution_authority, max_turns, timeout_millis
             ) VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7)",
        )
        .bind(&input.child_id)
        .bind(&invocation.batch_id)
        .bind(&input.after_run_id)
        .bind(input.instruction.is_some())
        .bind(authority.as_db_str())
        .bind(input.additional_turns)
        .bind(timeout_millis)
        .execute(&mut **tx)
        .await?;
        let instruction = Message {
            origin: InputOrigin::SubAgentTask,
            message_id: format!("sub-agent-continuation:{}", invocation.batch_id),
            conversation_id: input.child_id.clone(),
            sequence_id: instruction_sequence,
            message_type: MessageType::User,
            content: MessageContent::user(
                input
                    .instruction
                    .as_deref()
                    .unwrap_or(CONTINUATION_INSTRUCTION),
            ),
            display_data: None,
            usage_data: None,
            created_at: now,
        };
        insert_message_tx(tx, &instruction).await?;
        let idle = serde_json::to_string(&ConvState::Idle)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        crate::list_write::query(
            "UPDATE conversations SET state = ?2, state_kind = 'idle', state_updated_at = ?3, updated_at = ?3
             WHERE id = ?1",
        )
        .bind(&input.child_id)
        .bind(idle)
        .bind(now.to_rfc3339())
        .execute(&mut **tx)
        .await?;
        Ok(SubAgentContinuationAdmission {
            run_id: invocation.batch_id.clone(),
            mode: mode_for_sub_agent_authority(authority),
            replayed: false,
            instruction: Some(instruction),
        })
    }

    pub async fn admit_sub_agent_batch(
        &self,
        batch: &SubAgentBatchAdmission,
    ) -> DbResult<SubAgentBatchAdmissionOutcome> {
        validate_batch_input(batch)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(matches) = existing_batch_matches(&mut tx, batch).await? {
            tx.commit().await?;
            return if matches {
                Ok(SubAgentBatchAdmissionOutcome::Replayed)
            } else {
                Err(lifecycle_conflict(format!(
                    "batch id {} was already admitted with different membership",
                    batch.batch_id
                )))
            };
        }

        let admitted_at = phoenix_time::utc_now().timestamp_micros();
        sqlx::query(
            "INSERT INTO sub_agent_batches (
                 batch_id, parent_conversation_id, parallel_work_qualified,
                 admitted_at_unix_micros
             ) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(&batch.batch_id)
        .bind(&batch.parent_conversation_id)
        .bind(batch.parallel_work_qualified)
        .bind(admitted_at)
        .execute(&mut *tx)
        .await?;

        for (ordinal, run) in batch.runs.iter().enumerate() {
            let ordinal = i64::try_from(ordinal)
                .map_err(|_| lifecycle_conflict("sub-agent ordinal exceeds i64"))?;
            sqlx::query(
                "INSERT INTO sub_agent_runs (
                     child_conversation_id, batch_id, ordinal, execution_authority,
                     max_turns, timeout_millis
                 ) VALUES (?1, ?2, ?3, ?4, 1, 1)",
            )
            .bind(&run.child_conversation_id)
            .bind(&batch.batch_id)
            .bind(ordinal)
            .bind(run.execution_authority.as_db_str())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(SubAgentBatchAdmissionOutcome::Admitted)
    }

    #[allow(clippy::too_many_lines)]
    pub async fn admit_sub_agent_batch_atomically(
        &self,
        batch: &AtomicSubAgentBatchAdmission,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<SubAgentBatchAdmissionOutcome>> {
        self.admit_sub_agent_batch_atomically_with_commit(batch, SubAgentAdmissionCommit::Normal)
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn admit_sub_agent_batch_atomically_with_commit(
        &self,
        batch: &AtomicSubAgentBatchAdmission,
        commit: SubAgentAdmissionCommit,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<SubAgentBatchAdmissionOutcome>> {
        use crate::workflow::LocalAuthorityResult;
        let prepared = self.prepare_atomic_sub_agent_batch(batch).await;
        let (tx, outcome) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
        };
        match commit.execute(tx).await {
            Ok(()) => LocalAuthorityResult::DurableFactEstablished(Ok(outcome)),
            Err(error) => match self.classify_atomic_sub_agent_batch(batch, commit).await {
                Ok(Some(true)) => LocalAuthorityResult::DurableFactEstablished(Ok(outcome)),
                Ok(None) => LocalAuthorityResult::DurableFactEstablished(Err(error)),
                Ok(Some(false)) => {
                    LocalAuthorityResult::DurableFactEstablished(Err(lifecycle_conflict(format!(
                        "batch id {} committed with different membership",
                        batch.batch_id
                    ))))
                }
                Err(_) => LocalAuthorityResult::DurableFactUnclassified,
            },
        }
    }

    async fn classify_atomic_sub_agent_batch(
        &self,
        batch: &AtomicSubAgentBatchAdmission,
        commit: SubAgentAdmissionCommit,
    ) -> DbResult<Option<bool>> {
        let _ = commit;
        #[cfg(test)]
        if matches!(commit, SubAgentAdmissionCommit::CommittedLookupUnavailable) {
            return Err(DbError::Serialization(
                "injected sub-agent admission classification failure".into(),
            ));
        }
        let lifecycle = SubAgentBatchAdmission {
            batch_id: batch.batch_id.clone(),
            parent_conversation_id: batch.parent_conversation_id.clone(),
            parallel_work_qualified: batch.parallel_work_qualified,
            runs: batch
                .children
                .iter()
                .map(|child| child.run.clone())
                .collect(),
        };
        let mut tx = self.pool.begin_with("BEGIN").await?;
        let classification = existing_batch_matches(&mut tx, &lifecycle).await?;
        tx.rollback().await?;
        Ok(classification)
    }

    #[allow(clippy::too_many_lines)]
    async fn prepare_atomic_sub_agent_batch<'a>(
        &'a self,
        batch: &AtomicSubAgentBatchAdmission,
    ) -> DbResult<(Transaction<'a, Sqlite>, SubAgentBatchAdmissionOutcome)> {
        let lifecycle = SubAgentBatchAdmission {
            batch_id: batch.batch_id.clone(),
            parent_conversation_id: batch.parent_conversation_id.clone(),
            parallel_work_qualified: batch.parallel_work_qualified,
            runs: batch
                .children
                .iter()
                .map(|child| child.run.clone())
                .collect(),
        };
        validate_batch_input(&lifecycle)?;
        if batch.children.iter().any(|child| {
            child.slug.trim().is_empty()
                || child
                    .environment
                    .working_dir()
                    .is_some_and(|cwd| cwd.as_os_str().is_empty())
                || child.model.trim().is_empty()
                || child.connection.trim().is_empty()
                || child.initial_message_id.trim().is_empty()
                || child.initial_task.trim().is_empty()
                || child.max_turns == 0
                || child.timeout_millis == 0
        }) {
            return Err(lifecycle_conflict(
                "sub-agent admission fields must be non-empty",
            ));
        }

        let inputs: Vec<&std::path::Path> = batch
            .children
            .iter()
            .filter_map(|child| child.environment.working_dir())
            .collect();
        let (mut tx, conflict) = crate::product_creation::input_custody::reservation_preflight(
            &self.pool,
            |reservations| reservations.conflicts("", &inputs),
        )
        .await?;
        if let Some(matches) = existing_batch_matches(&mut tx, &lifecycle).await? {
            return if matches {
                Ok((tx, SubAgentBatchAdmissionOutcome::Replayed))
            } else {
                Err(lifecycle_conflict(format!(
                    "batch id {} was already admitted with different membership",
                    batch.batch_id
                )))
            };
        }

        if conflict.map_err(DbError::Serialization)? {
            return Err(lifecycle_conflict(
                "sub-agent cwd conflicts with a creation reservation",
            ));
        }
        let parent = sqlx::query(
            "SELECT work_scope_id, product_conversation_id, runtime_role FROM conversations WHERE id = ?1",
        )
        .bind(&batch.parent_conversation_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| lifecycle_conflict("sub-agent parent does not exist"))?;
        let inherited_scope = parent
            .try_get::<Option<String>, _>("work_scope_id")?
            .map(WorkScopeId::parse)
            .transpose()
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        if inherited_scope.as_ref() != batch.parent_scope.as_ref() {
            return Err(lifecycle_conflict(
                "parent WorkScope changed before batch admission",
            ));
        }
        let product_conversation_id: String = parent.try_get("product_conversation_id")?;
        let coordinator_parent = parent.try_get::<String, _>("runtime_role")? == "coordinator";
        for child in &batch.children {
            if child.environment.working_dir().is_none() != coordinator_parent
                || (coordinator_parent
                    && (child.run.execution_authority != SubAgentExecutionAuthority::ReadOnly
                        || !matches!(
                            child.conv_mode,
                            ConvMode::Explore {
                                worktree_path: None,
                                ..
                            }
                        )))
            {
                return Err(lifecycle_conflict("Coordinator children require Explore mode without an ambient filesystem or WorkScope; ordinary children require a filesystem"));
            }
        }
        let now = phoenix_time::utc_now();
        let now_text = now.to_rfc3339();
        let idle = serde_json::to_string(&ConvState::Idle)
            .map_err(|error| DbError::Serialization(error.to_string()))?;

        sqlx::query(
            "INSERT INTO startup_parent_actions
                 (conversation_id, action, transcript_generation,
                  turn_id, turn_generation, created_at)
             SELECT c.id, 'Reconcile', c.transcript_generation,
                    t.turn_id, t.generation, ?2
             FROM conversations AS c
             LEFT JOIN durable_turns AS t ON t.conversation_id = c.id
                 AND t.owns_conversation = 1 AND t.terminal_kind IS NULL
             WHERE c.id = ?1
             ON CONFLICT(conversation_id) DO NOTHING",
        )
        .bind(&batch.parent_conversation_id)
        .bind(phoenix_time::utc_now().to_rfc3339())
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO sub_agent_batches (
                 batch_id, parent_conversation_id, parallel_work_qualified,
                 admitted_at_unix_micros
             ) VALUES (?1, ?2, ?3, ?4)",
        )
        .bind(&batch.batch_id)
        .bind(&batch.parent_conversation_id)
        .bind(batch.parallel_work_qualified)
        .bind(now.timestamp_micros())
        .execute(&mut *tx)
        .await?;

        for (ordinal, child) in batch.children.iter().enumerate() {
            let ordinal = i64::try_from(ordinal)
                .map_err(|_| lifecycle_conflict("sub-agent ordinal exceeds i64"))?;
            let cm = conv_mode_columns(&child.conv_mode);
            let title = schema::title_from_slug(&child.slug);
            crate::list_write::query(
                "INSERT INTO conversations (
                     id, product_conversation_id, slug, title, parent_conversation_id,
                     user_initiated, state, state_kind, state_updated_at, created_at, updated_at,
                     archived, transcript_generation, model, effort, llm_language, cm_kind,
                     cm_task_id, cm_task_title, cm_next_taskmd_id_hint, runtime_role,
                     work_scope_id, sub_agent_cwd_override, service_tier, access_plan
                 ) VALUES (
                     ?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8, ?8, ?8, 0, 1, ?9, ?10,
                     ?11, ?12, ?13, ?14, ?15, 'sub_agent', ?16, ?17, ?18, ?19
                 )",
            )
            .bind(&child.run.child_conversation_id)
            .bind(&product_conversation_id)
            .bind(&child.slug)
            .bind(title)
            .bind(&batch.parent_conversation_id)
            .bind(&idle)
            .bind(conv_state_kind(&ConvState::Idle))
            .bind(&now_text)
            .bind(&child.model)
            .bind(child.effort.map(ModelEffort::as_wire_name))
            .bind(child.llm_language.as_str())
            .bind(cm.kind)
            .bind(cm.task_id)
            .bind(cm.task_title)
            .bind(cm.next_taskmd_id_hint)
            .bind(match &child.environment {
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::NoFilesystem => {
                    None
                }
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    ..
                } => batch.parent_scope.as_ref().map(WorkScopeId::as_str),
            })
            .bind(
                child
                    .environment
                    .working_dir()
                    .map(|cwd| cwd.to_string_lossy().into_owned()),
            )
            .bind(ServiceTier::Standard.as_wire_name())
            .bind(&child.connection)
            .execute(&mut *tx)
            .await?;
            if let Some(persona) = &child.persona {
                sqlx::query(
                    "INSERT INTO sub_agent_personas (conversation_id, persona) VALUES (?1, ?2)",
                )
                .bind(&child.run.child_conversation_id)
                .bind(persona)
                .execute(&mut *tx)
                .await?;
            }
            let content = MessageContent::user(&child.initial_task);
            let content_json = serde_json::to_string(&content.to_stored_json())
                .map_err(|error| DbError::Serialization(error.to_string()))?;
            crate::list_write::query(
                "INSERT INTO messages (
                     message_id, conversation_id, sequence_id, message_type, content, created_at, origin_kind
                 ) VALUES (?1, ?2, 1, ?3, ?4, ?5, 'sub_agent_task')",
            )
            .bind(&child.initial_message_id)
            .bind(&child.run.child_conversation_id)
            .bind(content.message_type().to_string())
            .bind(content_json)
            .bind(&now_text)
            .execute(&mut *tx)
            .await?;
            let admitted_message = Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::SubAgentTask,
                message_id: child.initial_message_id.clone(),
                conversation_id: child.run.child_conversation_id.clone(),
                sequence_id: 1,
                message_type: content.message_type(),
                content,
                display_data: None,
                usage_data: None,
                created_at: now,
            };
            crate::retrieval::fts_index_message_tx(
                &mut tx,
                &admitted_message,
                crate::sqlite_telemetry::ParentSqliteObserver::UninstrumentedNested,
            )
            .await?;
            sqlx::query(
                "INSERT INTO sub_agent_runs (
                     child_conversation_id, batch_id, ordinal, execution_authority,
                     max_turns, timeout_millis
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .bind(&child.run.child_conversation_id)
            .bind(&batch.batch_id)
            .bind(ordinal)
            .bind(child.run.execution_authority.as_db_str())
            .bind(i64::from(child.max_turns))
            .bind(
                i64::try_from(child.timeout_millis)
                    .map_err(|_| lifecycle_conflict("sub-agent timeout exceeds i64"))?,
            )
            .execute(&mut *tx)
            .await?;
        }
        Ok((tx, SubAgentBatchAdmissionOutcome::Admitted))
    }

    pub async fn establish_unactivated_sub_agent_membership(
        &self,
        membership: &UnactivatedSubAgentMembership,
        state_updated_at: DateTime<Utc>,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ConvState>> {
        self.establish_unactivated_sub_agent_membership_with_cut(
            membership,
            state_updated_at,
            TerminalEvidenceTransactionCut::None,
        )
        .await
    }

    async fn establish_unactivated_sub_agent_membership_with_cut(
        &self,
        membership: &UnactivatedSubAgentMembership,
        state_updated_at: DateTime<Utc>,
        cut: TerminalEvidenceTransactionCut,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ConvState>> {
        use crate::workflow::LocalAuthorityResult;
        let prepared = async {
            let state = membership.reconciled_state()?;
            let origin = &membership.invocation;
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let current: String = sqlx::query_scalar("SELECT state FROM conversations WHERE id = ?1")
                .bind(&origin.parent_conversation_id).fetch_one(&mut *tx).await?;
            let current: ConvState = serde_json::from_str(&current).map_err(|e| DbError::Serialization(e.to_string()))?;
            if current != membership.previous_state {
                return Err(lifecycle_conflict("parent changed before unactivated membership commit"));
            }
            let members: Vec<(String, bool)> = sqlx::query_as(
                "SELECT r.run_id,
                        r.initial_dispatch_claimed_at_unix_micros IS NULL
                        AND r.terminal_at_unix_micros IS NOT NULL
                        AND r.parent_accepted_at_unix_micros IS NULL
                 FROM sub_agent_runs r
                 JOIN sub_agent_batches b ON b.batch_id = r.batch_id
                 WHERE b.batch_id = ?1 AND b.parent_conversation_id = ?2 ORDER BY r.ordinal",
            ).bind(&origin.batch_id).bind(&origin.parent_conversation_id).fetch_all(&mut *tx).await?;
            if members.is_empty() || !members.iter().all(|(_, valid)| *valid)
                || !members.iter().map(|(child, _)| child).eq(membership.members.iter().map(|member| &member.agent_id)) {
                return Err(lifecycle_conflict("unactivated membership lacks exact terminal batch"));
            }
            let encoded = serde_json::to_string(&state).map_err(|e| DbError::Serialization(e.to_string()))?;
            crate::list_write::query("UPDATE conversations SET state = ?2, state_kind = ?3, state_updated_at = ?4, updated_at = ?5 WHERE id = ?1")
                .bind(&origin.parent_conversation_id).bind(&encoded).bind(crate::conv_state_kind(&state))
                .bind(state_updated_at.to_rfc3339()).bind(phoenix_time::utc_now().to_rfc3339()).execute(&mut *tx).await?;
            Ok::<_, DbError>((tx, state, encoded))
        }.await;
        let (tx, state, encoded) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
        };
        if let Err(error) = cut.commit(tx).await {
            let classified = if cut.classifier_unavailable() {
                Err(sqlx::Error::PoolClosed)
            } else {
                sqlx::query_scalar::<_, bool>(
                    "SELECT state = ?2 AND state_updated_at = ?3 FROM conversations WHERE id = ?1",
                )
                .bind(&membership.invocation.parent_conversation_id)
                .bind(&encoded)
                .bind(state_updated_at.to_rfc3339())
                .fetch_one(&self.pool)
                .await
            };
            return match classified {
                Ok(true) => LocalAuthorityResult::DurableFactEstablished(Ok(state)),
                Ok(false) => LocalAuthorityResult::DurableFactEstablished(Err(error)),
                Err(_) => LocalAuthorityResult::DurableFactUnclassified,
            };
        }
        LocalAuthorityResult::DurableFactEstablished(Ok(state))
    }

    pub async fn close_live_unactivated_sub_agent_batch(
        &self,
        batch: &SubAgentBatchAdmission,
        cancelled_at: DateTime<Utc>,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<Vec<UnactivatedSubAgentTerminal>>> {
        self.close_live_unactivated_sub_agent_batch_with_cut(
            batch,
            cancelled_at,
            TerminalEvidenceTransactionCut::None,
        )
        .await
    }

    async fn close_live_unactivated_sub_agent_batch_with_cut(
        &self,
        batch: &SubAgentBatchAdmission,
        cancelled_at: DateTime<Utc>,
        cut: TerminalEvidenceTransactionCut,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<Vec<UnactivatedSubAgentTerminal>>> {
        use crate::workflow::LocalAuthorityResult;
        let (tx, projections, outcomes) = match self
            .prepare_live_unactivated_closure(batch, cancelled_at)
            .await
        {
            Ok(prepared) => prepared,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
        };
        if let Err(error) = cut.commit(tx).await {
            let classified = if cut.classifier_unavailable() {
                Err(DbError::Serialization(
                    "unactivated closure classification unavailable".into(),
                ))
            } else {
                self.classify_live_unactivated_closure(batch, &projections)
                    .await
            };
            return match classified {
                Ok(true) => LocalAuthorityResult::DurableFactEstablished(Ok(outcomes)),
                Ok(false) => LocalAuthorityResult::DurableFactEstablished(Err(error)),
                Err(_) => LocalAuthorityResult::DurableFactUnclassified,
            };
        }
        LocalAuthorityResult::DurableFactEstablished(Ok(outcomes))
    }

    async fn live_unactivated_projection(
        tx: &mut Transaction<'_, Sqlite>,
        run_id: &str,
    ) -> DbResult<Option<UnactivatedChildProjection>> {
        let row = sqlx::query(
            "SELECT c.state, r.cancellation_requested_at_unix_micros,
                    r.terminal_at_unix_micros, r.terminal_cause
             FROM sub_agent_runs r JOIN conversations c ON c.id = r.child_conversation_id
             WHERE r.run_id = ?1
               AND r.initial_dispatch_claimed_at_unix_micros IS NULL
               AND r.parent_accepted_at_unix_micros IS NULL
               AND r.cancellation_requested_at_unix_micros IS NOT NULL
               AND r.terminal_at_unix_micros IS NOT NULL",
        )
        .bind(run_id)
        .fetch_optional(&mut **tx)
        .await?;
        row.map(|row| {
            Ok(UnactivatedChildProjection {
                run_id: run_id.into(),
                state: row.try_get("state")?,
                cancellation_at: row.try_get("cancellation_requested_at_unix_micros")?,
                terminal_at: row.try_get("terminal_at_unix_micros")?,
                cause: row.try_get("terminal_cause")?,
            })
        })
        .transpose()
    }

    async fn classify_live_unactivated_closure(
        &self,
        batch: &SubAgentBatchAdmission,
        projections: &[UnactivatedChildProjection],
    ) -> DbResult<bool> {
        let mut tx = self.pool.begin_with("BEGIN").await?;
        let mut matches = existing_batch_matches(&mut tx, batch).await? == Some(true);
        for projection in projections {
            matches &= Self::live_unactivated_projection(&mut tx, &projection.run_id)
                .await?
                .as_ref()
                == Some(projection);
        }
        tx.rollback().await?;
        Ok(matches)
    }

    async fn prepare_live_unactivated_closure<'a>(
        &'a self,
        batch: &SubAgentBatchAdmission,
        cancelled_at: DateTime<Utc>,
    ) -> DbResult<(
        Transaction<'a, Sqlite>,
        Vec<UnactivatedChildProjection>,
        Vec<UnactivatedSubAgentTerminal>,
    )> {
        validate_batch_input(batch)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if existing_batch_matches(&mut tx, batch).await? != Some(true) {
            return Err(lifecycle_conflict(
                "live unactivated closure has no exact admitted batch",
            ));
        }
        let state = ConvState::Failed {
            error: "Sub-agent cancelled before parent activation".into(),
            error_kind: ErrorKind::Cancelled,
        };
        let state =
            serde_json::to_string(&state).map_err(|e| DbError::Serialization(e.to_string()))?;
        let mut projections = Vec::with_capacity(batch.runs.len());
        let mut outcomes = Vec::with_capacity(batch.runs.len());
        for run in &batch.runs {
            let child = &run.child_conversation_id;
            let (run_id, was_terminal) = sqlx::query_as::<_, (String, bool)>(
                "SELECT run_id, terminal_at_unix_micros IS NOT NULL FROM sub_agent_runs
                 WHERE child_conversation_id = ?1 AND batch_id = ?2",
            )
            .bind(child)
            .bind(&batch.batch_id)
            .fetch_one(&mut *tx)
            .await?;
            let changed = sqlx::query(
                "UPDATE sub_agent_runs
                 SET cancellation_requested_at_unix_micros = COALESCE(cancellation_requested_at_unix_micros, ?2),
                     cancellation_cause = COALESCE(cancellation_cause, 'cancelled'),
                     terminal_cause = COALESCE(terminal_cause, 'cancelled'),
                     terminal_at_unix_micros = COALESCE(terminal_at_unix_micros, ?2)
                 WHERE run_id = ?1
                   AND initial_dispatch_claimed_at_unix_micros IS NULL
                   AND parent_accepted_at_unix_micros IS NULL",
            ).bind(&run_id).bind(cancelled_at.timestamp_micros())
                .execute(&mut *tx).await?.rows_affected();
            if changed != 1 {
                return Err(lifecycle_conflict(format!(
                    "live unactivated child {child} was dispatched or accepted"
                )));
            }
            if !was_terminal {
                crate::list_write::query("UPDATE conversations SET state = ?2, state_kind = 'failed', state_updated_at = ?3, updated_at = ?3 WHERE id = ?1")
                    .bind(child).bind(&state).bind(cancelled_at.to_rfc3339()).execute(&mut *tx).await?;
            }
            let projection = Self::live_unactivated_projection(&mut tx, &run_id)
                .await?
                .ok_or_else(|| {
                    lifecycle_conflict("live unactivated closure lacks terminal projection")
                })?;
            let terminal_state = serde_json::from_str(&projection.state)
                .map_err(|e| DbError::Serialization(e.to_string()))?;
            let cause = SubAgentTerminalCause::from_db_str(&projection.cause)?;
            let outcome =
                terminal_sub_agent_outcome(terminal_state, Some(cause)).ok_or_else(|| {
                    lifecycle_conflict("live unactivated child has no authentic terminal outcome")
                })?;
            outcomes.push(UnactivatedSubAgentTerminal {
                run_id,
                child_conversation_id: child.clone(),
                mode: mode_for_sub_agent_authority(run.execution_authority),
                outcome,
            });
            projections.push(projection);
        }
        Ok((tx, projections, outcomes))
    }

    pub async fn abandon_all_unactivated_sub_agent_batches(
        &self,
        abandoned_at: DateTime<Utc>,
    ) -> DbResult<()> {
        let candidates = sqlx::query_as::<_, (String, String, String)>(
            "SELECT DISTINCT r.batch_id, r.run_id, parent.state
             FROM sub_agent_runs r
             JOIN sub_agent_batches batch ON batch.batch_id = r.batch_id
             JOIN conversations parent ON parent.id = batch.parent_conversation_id
             WHERE r.initial_dispatch_claimed_at_unix_micros IS NULL
               AND r.terminal_at_unix_micros IS NULL
               AND r.predecessor_run_id IS NULL
               AND NOT EXISTS (
                   SELECT 1 FROM sub_agent_runs claimed
                   WHERE claimed.batch_id = r.batch_id
                     AND claimed.initial_dispatch_claimed_at_unix_micros IS NOT NULL
               )",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut batch_ids = std::collections::BTreeSet::new();
        for (batch_id, child_id, parent_state) in candidates {
            let state: ConvState = serde_json::from_str(&parent_state)
                .map_err(|error| DbError::Serialization(error.to_string()))?;
            let adopted = match state {
                ConvState::ToolExecuting {
                    pending_sub_agents, ..
                } => pending_sub_agents,
                ConvState::AwaitingSubAgents { pending, .. }
                | ConvState::CancellingSubAgents { pending, .. } => pending,
                ConvState::Idle
                | ConvState::LlmRequesting { .. }
                | ConvState::SeededLlmRequesting { .. }
                | ConvState::ServerOverloadRetrying { .. }
                | ConvState::Provisioning { .. }
                | ConvState::CreationCancelled { .. }
                | ConvState::CancellingTool { .. }
                | ConvState::Completed { .. }
                | ConvState::Failed { .. }
                | ConvState::CreationFailed { .. }
                | ConvState::Error { .. }
                | ConvState::AwaitingRecovery { .. }
                | ConvState::AwaitingContinuation { .. }
                | ConvState::RecoverableContinuationFailure { .. }
                | ConvState::AwaitingTaskApproval { .. }
                | ConvState::AwaitingUserResponse { .. }
                | ConvState::ContextExhausted { .. }
                | ConvState::HandedOff { .. }
                | ConvState::Terminal => Vec::new(),
            }
            .iter()
            .any(|pending| pending.agent_id == child_id);
            if !adopted {
                batch_ids.insert(batch_id);
            }
        }
        for batch_id in batch_ids {
            self.abandon_unactivated_sub_agent_batch(&batch_id, abandoned_at)
                .await?;
        }
        Ok(())
    }

    pub async fn abandon_unactivated_sub_agent_batch(
        &self,
        batch_id: &str,
        abandoned_at: DateTime<Utc>,
    ) -> DbResult<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let at = abandoned_at.timestamp_micros();
        let children = sqlx::query_scalar::<_, String>(
            "SELECT child_conversation_id FROM sub_agent_runs
             WHERE batch_id = ?1
               AND initial_dispatch_claimed_at_unix_micros IS NULL
               AND terminal_at_unix_micros IS NULL
             ORDER BY ordinal",
        )
        .bind(batch_id)
        .fetch_all(&mut *tx)
        .await?;
        let changed = sqlx::query(
            "UPDATE sub_agent_runs
             SET cancellation_requested_at_unix_micros = ?2,
                 terminal_cause = 'cancelled', terminal_at_unix_micros = ?2,
                 parent_accepted_at_unix_micros = ?2
             WHERE batch_id = ?1
               AND initial_dispatch_claimed_at_unix_micros IS NULL
               AND terminal_at_unix_micros IS NULL",
        )
        .bind(batch_id)
        .bind(at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed != u64::try_from(children.len()).unwrap_or(u64::MAX) {
            return Err(lifecycle_conflict(format!(
                "unactivated batch {batch_id} no longer has exact unclaimed membership"
            )));
        }
        let failed_state = ConvState::Failed {
            error: "Sub-agent activation cancelled because parent membership was not committed"
                .to_string(),
            error_kind: ErrorKind::Cancelled,
        };
        let failed = serde_json::to_string(&failed_state)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        for child in children {
            crate::list_write::query(
                "UPDATE conversations
                 SET state = ?2, state_kind = 'failed', state_updated_at = ?3, updated_at = ?3
                 WHERE id = ?1",
            )
            .bind(&child)
            .bind(&failed)
            .bind(abandoned_at.to_rfc3339())
            .execute(&mut *tx)
            .await?;
        }
        if let Err(error) = tx.commit().await {
            let remaining = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sub_agent_runs
                 WHERE batch_id = ?1
                   AND initial_dispatch_claimed_at_unix_micros IS NULL
                   AND (terminal_at_unix_micros IS NULL
                        OR parent_accepted_at_unix_micros IS NULL)",
            )
            .bind(batch_id)
            .fetch_one(&self.pool)
            .await;
            return match remaining {
                Ok(0) => Ok(()),
                Ok(_) => Err(error.into()),
                Err(_) => Err(DbError::Serialization(
                    "unactivated batch cleanup commit could not be classified".to_string(),
                )),
            };
        }
        Ok(())
    }

    pub async fn sub_agent_parent_conversation_id(&self, run_id: &str) -> DbResult<String> {
        sqlx::query_scalar(
            "SELECT b.parent_conversation_id
             FROM sub_agent_runs r
             JOIN sub_agent_batches b ON b.batch_id = r.batch_id
             WHERE r.run_id = ?1",
        )
        .bind(run_id)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn sub_agent_continuation_dispatch_config(
        &self,
        child_id: &str,
        run_id: &str,
    ) -> DbResult<Option<(u32, u64)>> {
        let row: Option<(i64, i64)> = sqlx::query_as(
            "SELECT max_turns, timeout_millis FROM sub_agent_runs
             WHERE child_conversation_id = ?1 AND run_id = ?2",
        )
        .bind(child_id)
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|(max_turns, timeout_millis)| {
            Ok((
                u32::try_from(max_turns)
                    .map_err(|_| lifecycle_conflict("invalid persisted max turns"))?,
                u64::try_from(timeout_millis)
                    .map_err(|_| lifecycle_conflict("invalid persisted timeout"))?,
            ))
        })
        .transpose()
    }

    pub async fn claim_sub_agent_initial_dispatch(
        &self,
        run_id: &str,
        claimed_at: DateTime<Utc>,
    ) -> SubAgentInitialDispatchAuthority {
        let mut wrote_claim = false;
        match self
            .claim_sub_agent_initial_dispatch_inner(run_id, claimed_at, &mut wrote_claim)
            .await
        {
            Ok(dispatch) => SubAgentInitialDispatchAuthority::Established(dispatch),
            Err(error) => match self
                .classify_sub_agent_initial_dispatch(
                    run_id,
                    wrote_claim.then(|| claimed_at.timestamp_micros()),
                )
                .await
            {
                Ok(Some(dispatch)) => SubAgentInitialDispatchAuthority::Established(dispatch),
                Ok(None) => SubAgentInitialDispatchAuthority::Rejected(error.to_string()),
                Err(classification_error) => {
                    tracing::error!(%error, %classification_error, %run_id, "initial dispatch claim commit could not be classified");
                    SubAgentInitialDispatchAuthority::Unclassified
                }
            },
        }
    }

    async fn classify_sub_agent_initial_dispatch(
        &self,
        run_id: &str,
        owned_claim_at: Option<i64>,
    ) -> DbResult<Option<SubAgentInitialDispatch>> {
        let row = sqlx::query(
            "SELECT initial_dispatch_claimed_at_unix_micros,
                    cancellation_requested_at_unix_micros,
                    terminal_at_unix_micros, max_turns, timeout_millis
             FROM sub_agent_runs WHERE run_id = ?1",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let recorded_claim =
            row.try_get::<Option<i64>, _>("initial_dispatch_claimed_at_unix_micros")?;
        let outcome = if row
            .try_get::<Option<i64>, _>("terminal_at_unix_micros")?
            .is_some()
        {
            SubAgentInitialDispatchOutcome::AlreadyTerminal
        } else if let Some(recorded) = recorded_claim {
            if Some(recorded) == owned_claim_at {
                SubAgentInitialDispatchOutcome::Claimed
            } else {
                SubAgentInitialDispatchOutcome::AlreadyClaimed
            }
        } else if row
            .try_get::<Option<i64>, _>("cancellation_requested_at_unix_micros")?
            .is_some()
        {
            SubAgentInitialDispatchOutcome::CancelledBeforeDispatch
        } else {
            return Ok(None);
        };
        Ok(Some(SubAgentInitialDispatch {
            outcome,
            max_turns: u32::try_from(row.try_get::<i64, _>("max_turns")?)
                .map_err(|_| lifecycle_conflict("invalid persisted max turns"))?,
            timeout_millis: u64::try_from(row.try_get::<i64, _>("timeout_millis")?)
                .map_err(|_| lifecycle_conflict("invalid persisted timeout"))?,
        }))
    }

    async fn claim_sub_agent_initial_dispatch_inner(
        &self,
        run_id: &str,
        claimed_at: DateTime<Utc>,
        wrote_claim: &mut bool,
    ) -> DbResult<SubAgentInitialDispatch> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let changed = sqlx::query(
            "UPDATE sub_agent_runs
             SET initial_dispatch_claimed_at_unix_micros = ?2
             WHERE run_id = ?1
               AND cancellation_requested_at_unix_micros IS NULL
               AND initial_dispatch_claimed_at_unix_micros IS NULL
               AND terminal_at_unix_micros IS NULL",
        )
        .bind(run_id)
        .bind(claimed_at.timestamp_micros())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        *wrote_claim = changed == 1;
        let outcome = if *wrote_claim {
            SubAgentInitialDispatchOutcome::Claimed
        } else {
            let row = sqlx::query(
                "SELECT cancellation_requested_at_unix_micros,
                        initial_dispatch_claimed_at_unix_micros, terminal_at_unix_micros,
                        max_turns, timeout_millis
                 FROM sub_agent_runs WHERE run_id = ?1",
            )
            .bind(run_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| lifecycle_conflict(format!("unknown sub-agent run {run_id}")))?;
            if row
                .try_get::<Option<i64>, _>("terminal_at_unix_micros")?
                .is_some()
            {
                SubAgentInitialDispatchOutcome::AlreadyTerminal
            } else if row
                .try_get::<Option<i64>, _>("initial_dispatch_claimed_at_unix_micros")?
                .is_some()
            {
                SubAgentInitialDispatchOutcome::AlreadyClaimed
            } else {
                SubAgentInitialDispatchOutcome::CancelledBeforeDispatch
            }
        };
        let config: (i64, i64) = sqlx::query_as(
            "SELECT max_turns, timeout_millis FROM sub_agent_runs WHERE run_id = ?1",
        )
        .bind(run_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(SubAgentInitialDispatch {
            outcome,
            max_turns: u32::try_from(config.0)
                .map_err(|_| lifecycle_conflict("invalid persisted max turns"))?,
            timeout_millis: u64::try_from(config.1)
                .map_err(|_| lifecycle_conflict("invalid persisted timeout"))?,
        })
    }

    pub async fn request_sub_agent_cancellation(
        &self,
        run_id: &str,
        cause: SubAgentTerminalCause,
        requested_at: DateTime<Utc>,
    ) -> DbResult<SubAgentCancellationOutcome> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let at = requested_at.timestamp_micros();
        let cancelled_before_dispatch = sqlx::query(
            "UPDATE sub_agent_runs
             SET cancellation_requested_at_unix_micros = ?2, cancellation_cause = ?3,
                 terminal_cause = ?3, terminal_at_unix_micros = ?2
             WHERE run_id = ?1
               AND cancellation_requested_at_unix_micros IS NULL
               AND initial_dispatch_claimed_at_unix_micros IS NULL
               AND terminal_at_unix_micros IS NULL",
        )
        .bind(run_id)
        .bind(at)
        .bind(cause.as_db_str())
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if cancelled_before_dispatch {
            let failed = ConvState::Failed {
                error: "Sub-agent cancelled before initial dispatch".to_string(),
                error_kind: ErrorKind::Cancelled,
            };
            let serialized = serde_json::to_string(&failed)
                .map_err(|error| DbError::Serialization(error.to_string()))?;
            let updated_at = requested_at.to_rfc3339();
            crate::list_write::query(
                "UPDATE conversations
                 SET state = ?2, state_kind = 'failed',
                     state_updated_at = ?3, updated_at = ?3
                 WHERE id = (SELECT child_conversation_id FROM sub_agent_runs WHERE run_id = ?1)",
            )
            .bind(run_id)
            .bind(serialized)
            .bind(updated_at)
            .execute(&mut *tx)
            .await?;
        }

        let outcome = if cancelled_before_dispatch {
            SubAgentCancellationOutcome::CancelledBeforeDispatch
        } else {
            let changed = sqlx::query(
                "UPDATE sub_agent_runs
                 SET cancellation_requested_at_unix_micros = ?2, cancellation_cause = ?3
                 WHERE run_id = ?1 AND terminal_at_unix_micros IS NULL
                   AND cancellation_requested_at_unix_micros IS NULL",
            )
            .bind(run_id)
            .bind(at)
            .bind(cause.as_db_str())
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1;
            let row = sqlx::query(
                "SELECT initial_dispatch_claimed_at_unix_micros, terminal_at_unix_micros,
                        cancellation_cause
                 FROM sub_agent_runs WHERE run_id = ?1",
            )
            .bind(run_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| lifecycle_conflict(format!("unknown sub-agent run {run_id}")))?;
            if row
                .try_get::<Option<i64>, _>("terminal_at_unix_micros")?
                .is_some()
            {
                SubAgentCancellationOutcome::AlreadyTerminal
            } else if changed {
                let persisted = SubAgentTerminalCause::from_db_str(
                    &row.try_get::<String, _>("cancellation_cause")?,
                )?;
                SubAgentCancellationOutcome::DeliverToRuntime(persisted)
            } else {
                SubAgentCancellationOutcome::AlreadyRequested
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn record_sub_agent_terminal(
        &self,
        run_id: &str,
        cause: SubAgentTerminalCause,
        terminal_at: DateTime<Utc>,
    ) -> DbResult<SubAgentTerminalOutcome> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let at = terminal_at.timestamp_micros();
        let changed = sqlx::query(
            "UPDATE sub_agent_runs SET terminal_cause = ?2, terminal_at_unix_micros = ?3
             WHERE run_id = ?1 AND terminal_at_unix_micros IS NULL",
        )
        .bind(run_id)
        .bind(cause.as_db_str())
        .bind(at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let outcome = if changed == 1 {
            SubAgentTerminalOutcome::Recorded
        } else {
            let row = sqlx::query(
                "SELECT terminal_cause, terminal_at_unix_micros
                 FROM sub_agent_runs WHERE run_id = ?1",
            )
            .bind(run_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| lifecycle_conflict(format!("unknown sub-agent run {run_id}")))?;
            let existing_cause = row.try_get::<Option<String>, _>("terminal_cause")?;
            let existing_at = row.try_get::<Option<i64>, _>("terminal_at_unix_micros")?;
            if existing_cause.as_deref() == Some(cause.as_db_str()) && existing_at == Some(at) {
                SubAgentTerminalOutcome::Replayed
            } else {
                return Err(lifecycle_conflict(format!(
                    "sub-agent run {run_id} already has different terminal evidence"
                )));
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn terminalize_sub_agent_cancellation_backstop(
        &self,
        run_id: &str,
        cause: SubAgentTerminalCause,
        terminal_at: DateTime<Utc>,
    ) -> crate::workflow::LocalAuthorityResult<
        DbResult<phoenix_core::domain::sm_state::SubAgentOutcome>,
    > {
        use crate::workflow::LocalAuthorityResult;
        let error_kind = match cause {
            SubAgentTerminalCause::TimedOut => ErrorKind::TimedOut,
            SubAgentTerminalCause::Cancelled => ErrorKind::Cancelled,
            SubAgentTerminalCause::SubmitResult
            | SubAgentTerminalCause::ImplicitCompletion
            | SubAgentTerminalCause::SubmitError
            | SubAgentTerminalCause::TurnLimit
            | SubAgentTerminalCause::BudgetExhausted
            | SubAgentTerminalCause::ContextExhausted
            | SubAgentTerminalCause::RuntimeFailure => {
                return LocalAuthorityResult::DurableFactEstablished(Err(lifecycle_conflict(
                    format!(
                        "cancellation backstop cannot establish terminal cause {}",
                        cause.as_db_str()
                    ),
                )))
            }
        };
        let state = ConvState::Failed {
            error: "Sub-agent did not report within the cancellation deadline".to_string(),
            error_kind,
        };
        match self
            .establish_child_terminal_projection(
                run_id,
                &state,
                terminal_at,
                cause,
                terminal_at,
                ExistingChildTerminal::ReturnAuthenticOutcome,
                None,
                TerminalEvidenceTransactionCut::None,
            )
            .await
        {
            LocalAuthorityResult::DurableFactEstablished(result) => {
                LocalAuthorityResult::DurableFactEstablished(result.and_then(|projection| {
                    terminal_sub_agent_outcome(projection.state, Some(projection.cause)).ok_or_else(
                        || lifecycle_conflict("child terminal evidence has no terminal outcome"),
                    )
                }))
            }
            LocalAuthorityResult::DurableFactUnclassified => {
                LocalAuthorityResult::DurableFactUnclassified
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub async fn update_child_state_and_record_sub_agent_terminal(
        &self,
        run_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        cause: SubAgentTerminalCause,
        terminal_at: DateTime<Utc>,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<()>> {
        self.establish_child_terminal_projection(
            run_id,
            state,
            state_updated_at,
            cause,
            terminal_at,
            ExistingChildTerminal::RequireExactProjection,
            None,
            TerminalEvidenceTransactionCut::None,
        )
        .await
        .map_established(|_| ())
    }

    /// [`Self::update_child_state_and_record_sub_agent_terminal`], answering the
    /// child's submitting call in the same transaction. Returns the receipt if
    /// one was written.
    ///
    /// # Errors
    ///
    /// The result is an error when the lifecycle row rejects the terminal or a
    /// write fails.
    pub async fn record_sub_agent_terminal_with_receipt(
        &self,
        run_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        cause: SubAgentTerminalCause,
        terminal_at: DateTime<Utc>,
        allocate_sequence: ReceiptSequence<'_>,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<Option<Message>>> {
        self.establish_child_terminal_projection(
            run_id,
            state,
            state_updated_at,
            cause,
            terminal_at,
            ExistingChildTerminal::RequireExactProjection,
            Some(allocate_sequence),
            TerminalEvidenceTransactionCut::None,
        )
        .await
        .map_established(|projection| projection.receipt)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn establish_child_terminal_projection(
        &self,
        run_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        cause: SubAgentTerminalCause,
        terminal_at: DateTime<Utc>,
        existing_terminal: ExistingChildTerminal,
        receipt_sequence: Option<ReceiptSequence<'_>>,
        cut: TerminalEvidenceTransactionCut,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<ChildTerminalProjection>> {
        use crate::workflow::LocalAuthorityResult;
        let state_json = match serde_json::to_string(state) {
            Ok(state) => state,
            Err(error) => {
                return LocalAuthorityResult::DurableFactEstablished(Err(DbError::Serialization(
                    error.to_string(),
                )))
            }
        };
        let state_kind = crate::conv_state_kind(state);
        let mut tx = match self.begin_settlement_write().await {
            Ok(tx) => tx,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        let existing = sqlx::query(
            "SELECT r.child_conversation_id, r.terminal_cause, r.terminal_at_unix_micros,
                    COALESCE(r.superseded_terminal_state, c.state) AS state
             FROM sub_agent_runs r
             JOIN conversations c ON c.id = r.child_conversation_id
             WHERE r.run_id = ?1",
        )
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await;
        let existing = match existing {
            Ok(Some(row)) => row,
            Ok(None) => {
                return LocalAuthorityResult::DurableFactEstablished(Err(lifecycle_conflict(
                    format!("sub-agent run {run_id} has no lifecycle row"),
                )))
            }
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        let existing_cause = match existing.try_get::<Option<String>, _>("terminal_cause") {
            Ok(cause) => cause,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        let child_id: String = match existing.try_get("child_conversation_id") {
            Ok(id) => id,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        let existing_at = match existing.try_get::<Option<i64>, _>("terminal_at_unix_micros") {
            Ok(at) => at,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error.into())),
        };
        if existing_cause.is_some() || existing_at.is_some() {
            let existing_state = match existing
                .try_get::<String, _>("state")
                .map_err(DbError::from)
                .and_then(|json| {
                    serde_json::from_str::<ConvState>(&json)
                        .map_err(|error| DbError::Serialization(error.to_string()))
                }) {
                Ok(state) => state,
                Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
            };
            if matches!(
                existing_terminal,
                ExistingChildTerminal::ReturnAuthenticOutcome
            ) {
                let existing_cause = match existing_cause
                    .as_deref()
                    .map(SubAgentTerminalCause::from_db_str)
                    .transpose()
                {
                    Ok(Some(cause)) if existing_at.is_some() => cause,
                    Ok(_) => {
                        return LocalAuthorityResult::DurableFactEstablished(Err(
                            lifecycle_conflict("incomplete child terminal evidence"),
                        ))
                    }
                    Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
                };
                return LocalAuthorityResult::DurableFactEstablished(Ok(ChildTerminalProjection {
                    state: existing_state,
                    cause: existing_cause,
                    receipt: None,
                }));
            }
            if existing_cause.as_deref() == Some(cause.as_db_str()) && existing_state == *state {
                return LocalAuthorityResult::DurableFactEstablished(Ok(ChildTerminalProjection {
                    state: existing_state,
                    cause,
                    receipt: None,
                }));
            }
            return LocalAuthorityResult::DurableFactEstablished(Err(lifecycle_conflict(format!(
                "sub-agent run {run_id} already has different terminal evidence"
            ))));
        }
        if let Err(error) = sqlx::query(
            "UPDATE sub_agent_runs
             SET terminal_cause = ?2, terminal_at_unix_micros = ?3
             WHERE run_id = ?1
               AND terminal_cause IS NULL AND terminal_at_unix_micros IS NULL",
        )
        .bind(run_id)
        .bind(cause.as_db_str())
        .bind(terminal_at.timestamp_micros())
        .execute(&mut *tx)
        .await
        {
            return LocalAuthorityResult::DurableFactEstablished(Err(error.into()));
        }
        if let Err(error) = crate::list_write::query(
            "UPDATE conversations
             SET state = ?2, state_kind = ?3, state_updated_at = ?4, updated_at = ?4
             WHERE id = ?1",
        )
        .bind(&child_id)
        .bind(&state_json)
        .bind(state_kind)
        .bind(state_updated_at.to_rfc3339())
        .execute(&mut *tx)
        .await
        {
            return LocalAuthorityResult::DurableFactEstablished(Err(error.into()));
        }
        let receipt = match receipt_sequence {
            Some(allocate_sequence) => {
                match write_submission_receipt_tx(
                    &mut tx,
                    &child_id,
                    &state_json,
                    cause,
                    terminal_at,
                    allocate_sequence,
                )
                .await
                {
                    Ok(receipt) => receipt,
                    Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
                }
            }
            None => None,
        };
        if let Err(error) = cut.commit(tx).await {
            let classified = if cut.classifier_unavailable() {
                Err(sqlx::Error::PoolClosed)
            } else {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM sub_agent_runs r
                 JOIN conversations c ON c.id = r.child_conversation_id
                 WHERE r.run_id = ?1
                   AND r.terminal_cause = ?2
                   AND r.terminal_at_unix_micros IS NOT NULL
                   AND COALESCE(r.superseded_terminal_state, c.state) = ?3
                   AND (r.superseded_terminal_state IS NOT NULL OR c.state_updated_at = ?4)",
                )
                .bind(run_id)
                .bind(cause.as_db_str())
                .bind(&state_json)
                .bind(state_updated_at.to_rfc3339())
                .fetch_one(&self.pool)
                .await
            };
            return match classified {
                Ok(1) => {
                    LocalAuthorityResult::DurableFactEstablished(Ok(ChildTerminalProjection {
                        state: state.clone(),
                        cause,
                        receipt,
                    }))
                }
                Ok(_) => LocalAuthorityResult::DurableFactEstablished(Err(error)),
                Err(_) => LocalAuthorityResult::DurableFactUnclassified,
            };
        }
        LocalAuthorityResult::DurableFactEstablished(Ok(ChildTerminalProjection {
            state: state.clone(),
            cause,
            receipt,
        }))
    }

    pub async fn update_parent_state_and_accept_sub_agent(
        &self,
        parent_conversation_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        run_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<SubAgentParentAcceptanceOutcome>> {
        self.update_parent_state_and_accept_sub_agent_with_commit(
            parent_conversation_id,
            state,
            state_updated_at,
            run_id,
            accepted_at,
            SubAgentAcceptanceCommit::Normal,
        )
        .await
    }

    async fn update_parent_state_and_accept_sub_agent_with_commit(
        &self,
        parent_conversation_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        run_id: &str,
        accepted_at: DateTime<Utc>,
        commit: SubAgentAcceptanceCommit,
    ) -> crate::workflow::LocalAuthorityResult<DbResult<SubAgentParentAcceptanceOutcome>> {
        use crate::workflow::LocalAuthorityResult;
        let prepared = self
            .prepare_parent_state_and_sub_agent_acceptance(
                parent_conversation_id,
                state,
                state_updated_at,
                run_id,
                accepted_at,
            )
            .await;
        let (tx, outcome) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return LocalAuthorityResult::DurableFactEstablished(Err(error)),
        };
        match commit.execute(tx).await {
            Ok(()) => LocalAuthorityResult::DurableFactEstablished(Ok(outcome)),
            Err(error) => match self
                .classify_parent_state_and_sub_agent_acceptance(
                    parent_conversation_id,
                    state,
                    state_updated_at,
                    run_id,
                    accepted_at,
                    commit,
                )
                .await
            {
                Ok(true) => LocalAuthorityResult::DurableFactEstablished(Ok(outcome)),
                Ok(false) => LocalAuthorityResult::DurableFactEstablished(Err(error)),
                Err(_) => LocalAuthorityResult::DurableFactUnclassified,
            },
        }
    }

    pub(super) async fn prepare_parent_state_and_sub_agent_acceptance<'a>(
        &'a self,
        parent_conversation_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        run_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> DbResult<(Transaction<'a, Sqlite>, SubAgentParentAcceptanceOutcome)> {
        let mut tx = self.begin_settlement_write().await?;
        let state_json = serde_json::to_string(state)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        let updated = crate::list_write::query(
            "UPDATE conversations
             SET state = ?2, state_kind = ?3, state_updated_at = ?4, updated_at = ?5
             WHERE id = ?1",
        )
        .bind(parent_conversation_id)
        .bind(state_json)
        .bind(crate::conv_state_kind(state))
        .bind(state_updated_at.to_rfc3339())
        .bind(phoenix_time::utc_now().to_rfc3339())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated != 1 {
            return Err(DbError::ConversationNotFound(
                parent_conversation_id.to_string(),
            ));
        }
        let accepted = sqlx::query(
            "UPDATE sub_agent_runs SET parent_accepted_at_unix_micros = ?2
             WHERE run_id = ?1
               AND terminal_at_unix_micros IS NOT NULL
               AND parent_accepted_at_unix_micros IS NULL
               AND batch_id IN (SELECT batch_id FROM sub_agent_batches WHERE parent_conversation_id = ?3)",
        )
        .bind(run_id)
        .bind(accepted_at.timestamp_micros())
        .bind(parent_conversation_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let outcome = if accepted == 1 {
            SubAgentParentAcceptanceOutcome::Accepted
        } else {
            let existing: Option<i64> = sqlx::query_scalar(
                "SELECT r.parent_accepted_at_unix_micros FROM sub_agent_runs r
                 JOIN sub_agent_batches b ON b.batch_id = r.batch_id
                 WHERE r.run_id = ?1 AND b.parent_conversation_id = ?2",
            )
            .bind(run_id)
            .bind(parent_conversation_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
            if existing.is_some() {
                SubAgentParentAcceptanceOutcome::Replayed
            } else {
                return Err(lifecycle_conflict(format!(
                    "sub-agent run {run_id} has no terminal evidence to accept"
                )));
            }
        };
        Ok((tx, outcome))
    }

    #[allow(clippy::too_many_arguments)]
    async fn classify_parent_state_and_sub_agent_acceptance(
        &self,
        parent_conversation_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        run_id: &str,
        accepted_at: DateTime<Utc>,
        commit: SubAgentAcceptanceCommit,
    ) -> DbResult<bool> {
        let _ = commit;
        #[cfg(test)]
        if matches!(commit, SubAgentAcceptanceCommit::CommittedLookupUnavailable) {
            return Err(DbError::Serialization(
                "injected sub-agent acceptance classification failure".into(),
            ));
        }
        let expected_state = serde_json::to_string(state)
            .map_err(|error| DbError::Serialization(error.to_string()))?;
        let row = sqlx::query(
            "SELECT c.state, c.state_updated_at, r.parent_accepted_at_unix_micros
             FROM conversations c
             JOIN sub_agent_runs r ON r.run_id = ?2
             JOIN sub_agent_batches b ON b.batch_id = r.batch_id AND b.parent_conversation_id = c.id
             WHERE c.id = ?1",
        )
        .bind(parent_conversation_id)
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some_and(|row| {
            row.try_get::<String, _>("state").ok().as_deref() == Some(expected_state.as_str())
                && row.try_get::<String, _>("state_updated_at").ok().as_deref()
                    == Some(state_updated_at.to_rfc3339().as_str())
                && row
                    .try_get::<Option<i64>, _>("parent_accepted_at_unix_micros")
                    .ok()
                    .flatten()
                    == Some(accepted_at.timestamp_micros())
        }))
    }

    pub async fn sub_agent_lifecycle_exists(&self, run_id: &str) -> DbResult<bool> {
        let exists: i64 =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sub_agent_runs WHERE run_id = ?1)")
                .bind(run_id)
                .fetch_one(&self.pool)
                .await?;
        Ok(exists != 0)
    }

    pub async fn sub_agent_terminal_is_accepted(&self, run_id: &str) -> DbResult<bool> {
        let accepted: Option<i64> = sqlx::query_scalar(
            "SELECT parent_accepted_at_unix_micros
             FROM sub_agent_runs WHERE run_id = ?1",
        )
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?
        .flatten();
        Ok(accepted.is_some())
    }

    pub async fn accept_sub_agent_terminal(
        &self,
        run_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> DbResult<SubAgentParentAcceptanceOutcome> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let changed = sqlx::query(
            "UPDATE sub_agent_runs SET parent_accepted_at_unix_micros = ?2
             WHERE run_id = ?1
               AND terminal_at_unix_micros IS NOT NULL
               AND parent_accepted_at_unix_micros IS NULL",
        )
        .bind(run_id)
        .bind(accepted_at.timestamp_micros())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let outcome = if changed == 1 {
            SubAgentParentAcceptanceOutcome::Accepted
        } else {
            let row: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
                "SELECT terminal_at_unix_micros, parent_accepted_at_unix_micros
                 FROM sub_agent_runs WHERE run_id = ?1",
            )
            .bind(run_id)
            .fetch_optional(&mut *tx)
            .await?;
            match row {
                Some((Some(_), Some(_))) => SubAgentParentAcceptanceOutcome::Replayed,
                Some((None, _)) => {
                    return Err(lifecycle_conflict(format!(
                        "sub-agent run {run_id} is not terminal"
                    )))
                }
                None => {
                    return Err(lifecycle_conflict(format!(
                        "unknown sub-agent run {run_id}"
                    )))
                }
                Some((Some(_), None)) => {
                    unreachable!("matching update must accept an unaccepted terminal")
                }
            }
        };
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn owed_sub_agent_terminals(
        &self,
        parent_conversation_id: &str,
    ) -> DbResult<Vec<OwedSubAgentTerminal>> {
        let rows = sqlx::query(
            "SELECT batch.parent_conversation_id, run.child_conversation_id, run.run_id,
                    run.terminal_cause, run.terminal_at_unix_micros
             FROM sub_agent_runs run
             JOIN sub_agent_batches batch ON batch.batch_id = run.batch_id
             WHERE batch.parent_conversation_id = ?1
               AND run.terminal_at_unix_micros IS NOT NULL
               AND run.parent_accepted_at_unix_micros IS NULL
             ORDER BY run.terminal_at_unix_micros, run.child_conversation_id",
        )
        .bind(parent_conversation_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(OwedSubAgentTerminal {
                    run_id: row.try_get("run_id")?,
                    parent_conversation_id: row.try_get("parent_conversation_id")?,
                    child_conversation_id: row.try_get("child_conversation_id")?,
                    cause: SubAgentTerminalCause::from_db_str(
                        &row.try_get::<String, _>("terminal_cause")?,
                    )?,
                    terminal_at: unix_micros_to_datetime(row.try_get("terminal_at_unix_micros")?)?,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_core::domain::sm_state::SubAgentOutcome;

    async fn reconcile_parent(db: &Database, id: &str, active_turn: bool) -> ParentReconcileSource {
        db.create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        if active_turn {
            use phoenix_core::domain::sm_event::{
                PreparedDirectTurnDelivery, PreparedDirectTurnPayload,
                SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnIdentity,
            };
            use phoenix_workflow::{
                AcceptedDisposition, ClientTurnKey, ConversationAuthority, PreparedTurn, Timestamp,
            };
            let key = format!("{id}-input");
            let payload = PreparedDirectTurnPayload::from_parts(
                SubmittedDirectTurnIdentity {
                    message_id: key.clone(),
                    origin: InputOrigin::UserApi,
                    text: "source".into(),
                    images: vec![],
                    files: vec![],
                    user_agent: None,
                    skill_invocation: None,
                    expansion_policy: SubmittedDirectTurnExpansionPolicy::LiteralText,
                },
                PreparedDirectTurnDelivery {
                    text: "source".into(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    user_agent: None,
                    skill_invocation: None,
                },
            );
            db.workflow_repository()
                .accept_authoritative_turn(&crate::workflow::AcceptAuthoritativeTurn {
                    client_key: ClientTurnKey::new(&key).unwrap(),
                    prepared: PreparedTurn::from_exact_payload(
                        &ConversationAuthority(id.into()),
                        payload.to_exact_bytes().unwrap(),
                    ),
                    disposition: AcceptedDisposition::Runtime,
                    accepted_at: Timestamp(1),
                })
                .await
                .established()
                .unwrap()
                .unwrap();
        }
        let row = sqlx::query(
            "SELECT c.transcript_generation, t.turn_id, t.generation AS turn_generation
            FROM conversations c LEFT JOIN durable_turns t ON t.conversation_id=c.id
            AND t.owns_conversation=1 AND t.terminal_kind IS NULL WHERE c.id=?1",
        )
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        let source = ParentReconcileSource::from_row(&row).unwrap();
        assert_eq!(source.active_turn.is_some(), active_turn);
        source
    }

    #[tokio::test]
    async fn live_parent_reconcile_preserves_upsert_and_nullable_or_active_source() {
        for active_turn in [false, true] {
            let db = Database::open_in_memory().await.unwrap();
            let source = reconcile_parent(&db, "parent", active_turn).await;
            db.establish_parent_reconcile_action("parent")
                .await
                .unwrap();
            sqlx::query(
                "UPDATE startup_parent_actions SET action='Cancel' WHERE conversation_id='parent'",
            )
            .execute(db.pool())
            .await
            .unwrap();
            let action_id: i64 = sqlx::query_scalar(
                "SELECT action_id FROM startup_parent_actions WHERE conversation_id='parent'",
            )
            .fetch_one(db.pool())
            .await
            .unwrap();
            db.establish_live_parent_reconcile_action("parent")
                .await
                .established()
                .unwrap()
                .unwrap();
            assert!(matches!(
                db.classify_live_parent_reconcile_action("parent", &source)
                    .await,
                crate::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(()))
            ));
            let current_id: i64 = sqlx::query_scalar(
                "SELECT action_id FROM startup_parent_actions WHERE conversation_id='parent'",
            )
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(
                current_id, action_id,
                "the existing UPSERT must preserve action identity"
            );
            let children: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs")
                .fetch_one(db.pool())
                .await
                .unwrap();
            assert_eq!(children, 0);
        }
    }

    #[tokio::test]
    async fn live_parent_reconcile_classifies_real_rollback_and_commit_ack_loss() {
        for active_turn in [false, true] {
            for cut in [
                TerminalEvidenceTransactionCut::BeforeCommit,
                TerminalEvidenceTransactionCut::AfterCommit,
            ] {
                let db = Database::open_in_memory().await.unwrap();
                reconcile_parent(&db, "parent", active_turn).await;
                let result = db
                    .establish_live_parent_reconcile_action_with_cut("parent", cut)
                    .await;
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM startup_parent_actions WHERE conversation_id='parent'",
                )
                .fetch_one(db.pool())
                .await
                .unwrap();
                if cut == TerminalEvidenceTransactionCut::BeforeCommit {
                    assert!(matches!(
                        result,
                        crate::workflow::LocalAuthorityResult::DurableFactEstablished(Err(_))
                    ));
                    assert_eq!(count, 0);
                } else {
                    assert!(matches!(
                        result,
                        crate::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(()))
                    ));
                    assert_eq!(count, 1);
                }
            }
        }
    }

    #[tokio::test]
    async fn live_parent_reconcile_sql_failure_is_definite_after_acknowledged_rollback() {
        let db = Database::open_in_memory().await.unwrap();
        reconcile_parent(&db, "parent", false).await;
        sqlx::query(
            "CREATE TRIGGER reject_live_parent_reconcile BEFORE INSERT ON startup_parent_actions
            BEGIN SELECT RAISE(ABORT, 'parent action denied'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let result = db
            .establish_live_parent_reconcile_action("parent")
            .await
            .established()
            .unwrap()
            .unwrap_err();
        assert!(result.to_string().contains("parent action denied"));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM startup_parent_actions")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn live_parent_reconcile_classifier_requires_exact_action_and_source() {
        for active_turn in [false, true] {
            let db = Database::open_in_memory().await.unwrap();
            let source = reconcile_parent(&db, "parent", active_turn).await;
            let foreign = reconcile_parent(&db, "foreign", true).await;
            for mutation in [
                "UPDATE startup_parent_actions SET action='Cancel' WHERE conversation_id='parent'",
                "UPDATE startup_parent_actions SET transcript_generation=transcript_generation+1 WHERE conversation_id='parent'",
                "UPDATE startup_parent_actions SET turn_id=?1, turn_generation=?2 WHERE conversation_id='parent'",
                "DELETE FROM startup_parent_actions WHERE conversation_id='parent'",
            ] {
                db.establish_live_parent_reconcile_action("parent").await.established().unwrap().unwrap();
                let query = sqlx::query(mutation);
                if mutation.contains("?1") {
                    let (turn, generation) = foreign.active_turn.unwrap();
                    query.bind(turn).bind(generation).execute(db.pool()).await.unwrap();
                } else { query.execute(db.pool()).await.unwrap(); }
                assert!(matches!(db.classify_live_parent_reconcile_action("parent", &source).await,
                    crate::workflow::LocalAuthorityResult::DurableFactUnclassified));
            }
            if active_turn {
                db.establish_live_parent_reconcile_action("parent")
                    .await
                    .established()
                    .unwrap()
                    .unwrap();
                sqlx::query("UPDATE startup_parent_actions SET turn_generation=turn_generation+1 WHERE conversation_id='parent'")
                    .execute(db.pool()).await.unwrap();
                assert!(matches!(
                    db.classify_live_parent_reconcile_action("parent", &source)
                        .await,
                    crate::workflow::LocalAuthorityResult::DurableFactUnclassified
                ));
                db.establish_live_parent_reconcile_action("parent")
                    .await
                    .established()
                    .unwrap()
                    .unwrap();
                sqlx::query("UPDATE startup_parent_actions SET turn_id=NULL,turn_generation=NULL WHERE conversation_id='parent'")
                    .execute(db.pool()).await.unwrap();
                assert!(matches!(
                    db.classify_live_parent_reconcile_action("parent", &source)
                        .await,
                    crate::workflow::LocalAuthorityResult::DurableFactUnclassified
                ));
            }
        }
    }

    #[tokio::test]
    async fn live_parent_reconcile_unknown_read_retains_committed_sqlite_action() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("parent-action.db");
        let db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        reconcile_parent(&db, "parent", true).await;
        assert!(matches!(
            db.establish_live_parent_reconcile_action_with_cut(
                "parent",
                TerminalEvidenceTransactionCut::AfterCommitLookupUnavailable
            )
            .await,
            crate::workflow::LocalAuthorityResult::DurableFactUnclassified
        ));
        assert!(db.pool().is_closed());
        let reopened = Database::open(path.to_str().unwrap()).await.unwrap();
        let record: (String, Option<i64>, Option<i64>) = sqlx::query_as(
            "SELECT action,turn_id,turn_generation FROM startup_parent_actions WHERE conversation_id='parent'")
            .fetch_one(reopened.pool()).await.unwrap();
        assert_eq!(record.0, "Reconcile");
        assert!(record.1.is_some() && record.2.is_some());
    }

    fn native_spawn_state() -> ConvState {
        use phoenix_core::domain::sm_state::{
            AssistantMessage, SpawnAgentsInput, ToolCall, ToolInput,
        };
        ConvState::ToolExecuting {
            current_tool: ToolCall::new(
                "spawn",
                ToolInput::SpawnAgents(SpawnAgentsInput { tasks: vec![] }),
            ),
            remaining_tools: vec![],
            completed_results: vec![],
            pending_sub_agents: vec![],
            assistant_message: AssistantMessage::new("assistant".into(), vec![], None, None),
        }
    }

    fn native_membership() -> UnactivatedSubAgentMembership {
        UnactivatedSubAgentMembership {
            invocation: SubAgentSpawnInvocation {
                parent_conversation_id: "parent".into(),
                assistant_message_id: "assistant".into(),
                tool_use_id: "spawn".into(),
                batch_id: "batch".into(),
            },
            previous_state: native_spawn_state(),
            members: vec![phoenix_core::domain::sm_state::PendingSubAgent {
                child_id: None,
                agent_id: "child".into(),
                task: "work".into(),
                mode: phoenix_core::domain::sm_state::SubAgentMode::Work,
            }],
        }
    }

    #[tokio::test]
    async fn live_unactivated_membership_classifies_commit_and_retains_owed_terminal() {
        for cut in [
            TerminalEvidenceTransactionCut::BeforeCommit,
            TerminalEvidenceTransactionCut::AfterCommit,
            TerminalEvidenceTransactionCut::AfterCommitLookupUnavailable,
        ] {
            let db = Database::open_in_memory().await.unwrap();
            let scope = atomic_parent(&db).await;
            db.admit_sub_agent_batch_atomically(&atomic_batch("batch", scope))
                .await
                .established()
                .unwrap()
                .unwrap();
            db.close_live_unactivated_sub_agent_batch(
                &batch(
                    "batch",
                    "parent",
                    false,
                    &[("child", SubAgentExecutionAuthority::WriteCapable)],
                ),
                phoenix_time::utc_now(),
            )
            .await
            .established()
            .unwrap()
            .unwrap();
            let membership = native_membership();
            let phase_entered_at = phoenix_time::utc_now() - chrono::Duration::days(1);
            db.update_conversation_state_at("parent", &membership.previous_state, phase_entered_at)
                .await
                .unwrap();
            let result = db
                .establish_unactivated_sub_agent_membership_with_cut(
                    &membership,
                    phase_entered_at,
                    cut,
                )
                .await;
            match cut {
                TerminalEvidenceTransactionCut::BeforeCommit => {
                    assert!(result.established().unwrap().is_err());
                    assert_eq!(
                        db.get_conversation("parent").await.unwrap().state,
                        membership.previous_state
                    );
                }
                TerminalEvidenceTransactionCut::AfterCommit => assert_eq!(
                    result.established().unwrap().unwrap(),
                    membership.reconciled_state().unwrap()
                ),
                TerminalEvidenceTransactionCut::AfterCommitLookupUnavailable => assert!(matches!(
                    result,
                    crate::workflow::LocalAuthorityResult::DurableFactUnclassified
                )),
                TerminalEvidenceTransactionCut::None => unreachable!(),
            }
            let parent = db.get_conversation("parent").await.unwrap();
            assert_eq!(parent.state_updated_at, phase_entered_at);
            assert!(parent.updated_at > phase_entered_at);
            assert!(!db.sub_agent_terminal_is_accepted("child").await.unwrap());
            assert_eq!(
                db.owed_sub_agent_terminals("parent").await.unwrap().len(),
                1
            );
        }
    }

    #[tokio::test]
    async fn live_unactivated_membership_rejects_different_origin_or_batch() {
        let db = Database::open_in_memory().await.unwrap();
        let scope = atomic_parent(&db).await;
        db.admit_sub_agent_batch_atomically(&atomic_batch("batch", scope))
            .await
            .established()
            .unwrap()
            .unwrap();
        db.close_live_unactivated_sub_agent_batch(
            &batch(
                "batch",
                "parent",
                false,
                &[("child", SubAgentExecutionAuthority::WriteCapable)],
            ),
            phoenix_time::utc_now(),
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        let membership = native_membership();
        db.update_conversation_state("parent", &membership.previous_state)
            .await
            .unwrap();
        for field in ["parent", "assistant", "tool", "batch", "child"] {
            let mut wrong = membership.clone();
            match field {
                "parent" => wrong.invocation.parent_conversation_id = "other".into(),
                "assistant" => wrong.invocation.assistant_message_id = "other".into(),
                "tool" => wrong.invocation.tool_use_id = "other".into(),
                "batch" => wrong.invocation.batch_id = "other".into(),
                "child" => wrong.members[0].agent_id = "other".into(),
                _ => unreachable!(),
            }
            assert!(
                db.establish_unactivated_sub_agent_membership(&wrong, phoenix_time::utc_now())
                    .await
                    .established()
                    .unwrap()
                    .is_err(),
                "{field}"
            );
            assert_eq!(
                db.get_conversation("parent").await.unwrap().state,
                membership.previous_state
            );
        }
    }

    #[tokio::test]
    async fn live_unactivated_closure_sql_failure_rolls_back_every_child() {
        let db = Database::open_in_memory().await.unwrap();
        let scope = atomic_parent(&db).await;
        let mut admission = atomic_batch("batch", scope);
        admission.children[0].run.execution_authority = SubAgentExecutionAuthority::ReadOnly;
        let mut second = admission.children[0].clone();
        second.run.child_conversation_id = "child-2".into();
        second.slug = "child-2".into();
        second.initial_message_id = "initial-2".into();
        admission.children.push(second);
        db.admit_sub_agent_batch_atomically(&admission)
            .await
            .established()
            .unwrap()
            .unwrap();
        sqlx::query("CREATE TRIGGER reject_second_terminal BEFORE UPDATE OF terminal_cause ON sub_agent_runs WHEN NEW.child_conversation_id = 'child-2' BEGIN SELECT RAISE(ABORT, 'known second terminal failure'); END").execute(db.pool()).await.unwrap();
        let closure = batch(
            "batch",
            "parent",
            false,
            &[
                ("child", SubAgentExecutionAuthority::ReadOnly),
                ("child-2", SubAgentExecutionAuthority::ReadOnly),
            ],
        );
        assert!(db
            .close_live_unactivated_sub_agent_batch(&closure, phoenix_time::utc_now())
            .await
            .established()
            .unwrap()
            .is_err());
        for child in ["child", "child-2"] {
            assert!(matches!(
                db.get_conversation(child).await.unwrap().state,
                ConvState::Idle
            ));
            let row: (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as("SELECT cancellation_requested_at_unix_micros, terminal_at_unix_micros, parent_accepted_at_unix_micros FROM sub_agent_runs WHERE child_conversation_id = ?1").bind(child).fetch_one(db.pool()).await.unwrap();
            assert_eq!(row, (None, None, None));
        }
    }

    async fn parent_with_children(db: &Database, parent: &str, children: &[&str]) {
        db.create_conversation(parent, parent, "/tmp", true, None, Some("gpt-6.2-sol"))
            .await
            .unwrap();
        for child in children {
            db.create_conversation(
                child,
                child,
                "/tmp",
                false,
                Some(parent),
                Some("gpt-6-luna"),
            )
            .await
            .unwrap();
        }
    }

    fn batch(
        batch_id: &str,
        parent: &str,
        parallel_work_qualified: bool,
        children: &[(&str, SubAgentExecutionAuthority)],
    ) -> SubAgentBatchAdmission {
        SubAgentBatchAdmission {
            batch_id: batch_id.to_string(),
            parent_conversation_id: parent.to_string(),
            parallel_work_qualified,
            runs: children
                .iter()
                .map(|(child, authority)| SubAgentRunAdmission {
                    child_conversation_id: (*child).to_string(),
                    execution_authority: *authority,
                })
                .collect(),
        }
    }

    async fn open_pair(name: &str) -> (tempfile::TempDir, Database, Database) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        let first = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        let second = Database::open(path.to_str().unwrap()).await.unwrap();
        migrations::run_pending_migrations(second.pool())
            .await
            .unwrap();
        (dir, first, second)
    }

    fn atomic_batch(
        batch_id: &str,
        parent_scope: Option<WorkScopeId>,
    ) -> AtomicSubAgentBatchAdmission {
        AtomicSubAgentBatchAdmission {
            batch_id: batch_id.to_string(),
            parent_conversation_id: "parent".to_string(),
            parent_scope,
            parallel_work_qualified: false,
            children: vec![SubAgentChildAdmission {
                run: SubAgentRunAdmission {
                    child_conversation_id: "child".to_string(),
                    execution_authority: SubAgentExecutionAuthority::WriteCapable,
                },
                slug: "child".to_string(),
                environment:
                    phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                        working_dir: "/tmp".into(),
                    },
                model: "gpt-6-luna".to_string(),
                conv_mode: ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                llm_language: phoenix_core::llm_language::LlmLanguage::PhoenixNative,
                connection: "codex".to_string(),
                effort: None,
                persona: None,
                initial_message_id: "initial".to_string(),
                initial_task: "work".to_string(),
                max_turns: 10,
                timeout_millis: 1_000,
            }],
        }
    }

    async fn atomic_parent(db: &Database) -> Option<WorkScopeId> {
        db.create_conversation("parent", "parent", "/tmp", true, None, Some("gpt-6.2-sol"))
            .await
            .unwrap()
            .attached_work_scope_id
    }

    async fn continuation_fixture(
        db: &Database,
        input: ContinueSubagentInput,
    ) -> (SubAgentSpawnInvocation, Option<WorkScopeId>) {
        let scope = atomic_parent(db).await;
        let mut original = atomic_batch("initial-batch", scope.clone());
        original.children[0].run.execution_authority = SubAgentExecutionAuthority::ReadOnly;
        db.admit_sub_agent_batch_atomically(&original)
            .await
            .established()
            .unwrap()
            .unwrap();
        let now = phoenix_time::utc_now();
        db.update_child_state_and_record_sub_agent_terminal(
            "child",
            &ConvState::Failed {
                error: "Sub-agent exceeded turn limit with no terminal output".into(),
                error_kind: ErrorKind::TurnLimitExhausted,
            },
            now,
            SubAgentTerminalCause::TurnLimit,
            now,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        db.accept_sub_agent_terminal("child", now).await.unwrap();
        let invocation = SubAgentSpawnInvocation {
            parent_conversation_id: "parent".into(),
            assistant_message_id: "continue-assistant".into(),
            tool_use_id: "continue-call".into(),
            batch_id: "second-run".into(),
        };
        select_continuation_call(db, &invocation, input).await;
        (invocation, scope)
    }

    async fn direct_writer_continuation_fixture(
        db: &Database,
        input: ContinueSubagentInput,
    ) -> (SubAgentSpawnInvocation, WorkScopeId) {
        writer_continuation_fixture(db, input, &ConvMode::Direct).await
    }

    async fn writer_continuation_fixture(
        db: &Database,
        input: ContinueSubagentInput,
        mode: &ConvMode,
    ) -> (SubAgentSpawnInvocation, WorkScopeId) {
        let parent = db
            .create_conversation_with_project(
                "parent",
                "parent",
                "/tmp",
                true,
                None,
                Some("gpt-6.2-sol"),
                None,
                mode,
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .unwrap();
        let scope = parent.attached_work_scope_id.unwrap();
        let mut original = atomic_batch("initial-batch", Some(scope.clone()));
        original.children[0].conv_mode = if matches!(mode, ConvMode::Direct) {
            ConvMode::Direct
        } else {
            ConvMode::AttachedWorkChild
        };
        db.admit_sub_agent_batch_atomically(&original)
            .await
            .established()
            .unwrap()
            .unwrap();
        let now = phoenix_time::utc_now();
        db.update_child_state_and_record_sub_agent_terminal(
            "child",
            &ConvState::Failed {
                error: "budget exhausted".into(),
                error_kind: ErrorKind::TurnLimitExhausted,
            },
            now,
            SubAgentTerminalCause::BudgetExhausted,
            now,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        db.accept_sub_agent_terminal("child", now).await.unwrap();
        let invocation = SubAgentSpawnInvocation {
            parent_conversation_id: "parent".into(),
            assistant_message_id: "continue-assistant".into(),
            tool_use_id: "continue-call".into(),
            batch_id: "second-run".into(),
        };
        select_continuation_call(db, &invocation, input).await;
        (invocation, scope)
    }

    async fn select_continuation_call(
        db: &Database,
        invocation: &SubAgentSpawnInvocation,
        input: ContinueSubagentInput,
    ) {
        use phoenix_core::domain::llm_types::ContentBlock;
        use phoenix_core::domain::sm_state::{AssistantMessage, ToolCall};

        let assistant = AssistantMessage::new(
            invocation.assistant_message_id.clone(),
            vec![ContentBlock::ToolUse {
                id: invocation.tool_use_id.clone(),
                name: "continue_subagent".into(),
                input: serde_json::to_value(&input).unwrap(),
            }],
            None,
            None,
        );
        db.update_conversation_state(
            &invocation.parent_conversation_id,
            &ConvState::ToolExecuting {
                current_tool: ToolCall::new(
                    &invocation.tool_use_id,
                    ToolInput::ContinueSubagent(input),
                ),
                remaining_tools: vec![],
                completed_results: vec![],
                pending_sub_agents: vec![],
                assistant_message: assistant,
            },
        )
        .await
        .unwrap();
    }

    async fn handoff_continuation_parent(db: &Database, parent_id: &str) -> String {
        db.update_conversation_state(
            parent_id,
            &ConvState::ContextExhausted {
                summary: "prior parent transcript".into(),
            },
        )
        .await
        .unwrap();
        let ContinueOutcome::Created(successor) =
            db.continue_conversation(parent_id).await.unwrap()
        else {
            panic!("expected a new parent transcript");
        };
        successor.id
    }

    async fn settle_fixture_budget(db: &Database, run_id: &str) {
        let now = phoenix_time::utc_now();
        db.update_child_state_and_record_sub_agent_terminal(
            run_id,
            &ConvState::Failed {
                error: String::new(),
                error_kind: ErrorKind::TurnLimitExhausted,
            },
            now,
            SubAgentTerminalCause::BudgetExhausted,
            now,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        db.accept_sub_agent_terminal(run_id, now).await.unwrap();
    }

    async fn admit_fixture_continuation(
        db: &Database,
        invocation: &SubAgentSpawnInvocation,
        input: &ContinueSubagentInput,
        scope: Option<&WorkScopeId>,
        sequence: i64,
    ) -> DbResult<SubAgentContinuationAdmission> {
        db.admit_sub_agent_continuation(
            invocation,
            input,
            scope,
            false,
            1000,
            phoenix_time::utc_now(),
            sequence,
        )
        .await
        .established()
        .unwrap()
    }

    fn direct_writer_input() -> ContinueSubagentInput {
        ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 5,
            instruction: Some("follow up".into()),
        }
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines, reason = "one upgrade and reopen journey")]
    async fn direct_writer_continuation_survives_v238_upgrade_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("direct-upgrade.db");
        let path = path.to_str().unwrap();
        let old = Database::open_prefix_for_test(path, 238).await.unwrap();
        let input = direct_writer_input();
        let (invocation, scope) = direct_writer_continuation_fixture(&old, input.clone()).await;
        let trigger_before: String = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='sub_agent_runs_validate_insert'")
            .fetch_one(old.pool()).await.unwrap();
        let terminal_before: (String, Option<i64>, String) = sqlx::query_as("SELECT execution_authority, parent_accepted_at_unix_micros, terminal_cause FROM sub_agent_runs WHERE run_id='child'")
            .fetch_one(old.pool()).await.unwrap();
        assert_eq!(terminal_before.0, "write_capable");
        assert!(terminal_before.1.is_some());
        assert_eq!(terminal_before.2, "budget_exhausted");
        assert!(!old
            .is_sub_agent_continuation_parent("parent", "child")
            .await
            .unwrap());
        assert!(
            admit_fixture_continuation(&old, &invocation, &input, Some(&scope), 2)
                .await
                .is_err()
        );
        assert_eq!(old.get_messages("child").await.unwrap().len(), 1);
        drop(old);

        let db = Database::open(path).await.unwrap();
        assert_eq!(
            migrations::run_pending_migrations(db.pool()).await.unwrap() as usize,
            migrations::migration_identities()
                .filter(|(version, _)| *version > 238)
                .count()
        );
        let terminal_after: (String, Option<i64>, String) = sqlx::query_as("SELECT execution_authority, parent_accepted_at_unix_micros, terminal_cause FROM sub_agent_runs WHERE run_id='child'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(terminal_after, terminal_before);
        let trigger_after: String = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='sub_agent_runs_validate_insert'")
            .fetch_one(db.pool()).await.unwrap();
        assert_eq!(trigger_after, trigger_before);
        assert!(db
            .is_sub_agent_continuation_parent("parent", "child")
            .await
            .unwrap());
        let admitted = admit_fixture_continuation(&db, &invocation, &input, Some(&scope), 2)
            .await
            .unwrap();
        assert_eq!(admitted.run_id, "second-run");
        assert_eq!(admitted.mode, SubAgentMode::Work);
        assert!(!admitted.replayed);
        let replay = admit_fixture_continuation(&db, &invocation, &input, Some(&scope), 3)
            .await
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.run_id, admitted.run_id);
        let changed = ContinueSubagentInput {
            additional_turns: 6,
            ..input.clone()
        };
        assert!(db
            .sub_agent_continuation_replay(&invocation, &changed)
            .await
            .is_err());
        let stale = SubAgentSpawnInvocation {
            assistant_message_id: "stale-assistant".into(),
            tool_use_id: "stale-call".into(),
            batch_id: "stale-run".into(),
            ..invocation.clone()
        };
        select_continuation_call(&db, &stale, input.clone()).await;
        assert!(
            admit_fixture_continuation(&db, &stale, &input, Some(&scope), 3)
                .await
                .is_err()
        );
        assert_eq!(
            db.request_sub_agent_cancellation(
                "child",
                SubAgentTerminalCause::TimedOut,
                phoenix_time::utc_now()
            )
            .await
            .unwrap(),
            SubAgentCancellationOutcome::AlreadyTerminal,
        );
        assert_eq!(
            db.sub_agent_run_for_child("child").await.unwrap().0,
            "second-run"
        );
        assert_eq!(db.get_messages("child").await.unwrap().len(), 2);
        assert!(sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(db.pool())
            .await
            .unwrap()
            .is_empty());
        drop(db);
        let reopened = Database::open(path).await.unwrap();
        assert_eq!(
            migrations::run_pending_migrations(reopened.pool())
                .await
                .unwrap(),
            0
        );
        let replay = admit_fixture_continuation(&reopened, &invocation, &input, Some(&scope), 3)
            .await
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.run_id, "second-run");
        assert_eq!(reopened.get_messages("child").await.unwrap().len(), 2);
        assert!(sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(reopened.pool())
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn migrated_writer_continuation_retains_direct_and_allocated_work_authority() {
        use phoenix_core::domain::db_schema::NonEmptyString;
        let work = ConvMode::Branch {
            branch_name: NonEmptyString::new("feature").unwrap(),
            worktree_path: NonEmptyString::new("/tmp").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
        };
        for (mode, expected) in [(ConvMode::Direct, "direct"), (work, "work")] {
            let db = Database::open_in_memory().await.unwrap();
            let input = direct_writer_input();
            let (invocation, scope) = writer_continuation_fixture(&db, input.clone(), &mode).await;
            let actual: String =
                sqlx::query_scalar("SELECT authority_kind FROM work_scopes WHERE id=?1")
                    .bind(scope.as_str())
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            assert_eq!(actual, expected);
            let admitted = admit_fixture_continuation(&db, &invocation, &input, Some(&scope), 2)
                .await
                .unwrap();
            assert_eq!(admitted.mode, SubAgentMode::Work);
            assert_eq!(admitted.run_id, "second-run");
            assert_eq!(
                db.sub_agent_child_for_run(&admitted.run_id).await.unwrap(),
                "child"
            );
            assert_eq!(
                db.get_conversation("child")
                    .await
                    .unwrap()
                    .attached_work_scope_id,
                Some(scope.clone())
            );
            let replay = admit_fixture_continuation(&db, &invocation, &input, Some(&scope), 3)
                .await
                .unwrap();
            assert!(replay.replayed);
            assert_eq!(replay.run_id, admitted.run_id);
            let changed = ContinueSubagentInput {
                additional_turns: 6,
                ..input.clone()
            };
            assert!(db
                .sub_agent_continuation_replay(&invocation, &changed)
                .await
                .is_err());
            let stale = SubAgentSpawnInvocation {
                assistant_message_id: "stale-assistant".into(),
                tool_use_id: "stale-call".into(),
                batch_id: "stale-run".into(),
                ..invocation.clone()
            };
            select_continuation_call(&db, &stale, input.clone()).await;
            assert!(
                admit_fixture_continuation(&db, &stale, &input, Some(&scope), 3)
                    .await
                    .is_err()
            );
            let foreign = db
                .create_conversation("foreign", "foreign", "/tmp", true, None, None)
                .await
                .unwrap();
            let foreign_call = SubAgentSpawnInvocation {
                parent_conversation_id: foreign.id,
                ..stale
            };
            select_continuation_call(&db, &foreign_call, input.clone()).await;
            assert!(admit_fixture_continuation(
                &db,
                &foreign_call,
                &input,
                foreign.attached_work_scope_id.as_ref(),
                3
            )
            .await
            .is_err());
            let now = phoenix_time::utc_now();
            assert_eq!(
                db.request_sub_agent_cancellation("child", SubAgentTerminalCause::Cancelled, now)
                    .await
                    .unwrap(),
                SubAgentCancellationOutcome::AlreadyTerminal
            );
            assert_eq!(
                db.request_sub_agent_cancellation(
                    "second-run",
                    SubAgentTerminalCause::Cancelled,
                    now
                )
                .await
                .unwrap(),
                SubAgentCancellationOutcome::CancelledBeforeDispatch
            );
            assert_eq!(db.get_messages("child").await.unwrap().len(), 2);
        }
    }

    async fn continuation_effect_counts(db: &Database) -> (i64, i64, i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM sub_agent_runs),
                    (SELECT COUNT(*) FROM sub_agent_batches),
                    (SELECT COUNT(*) FROM messages),
                    (SELECT COUNT(*) FROM messages WHERE message_id LIKE 'sub-agent-continuation:%')",
        )
        .fetch_one(db.pool())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn fresh_writer_continuation_rejects_foreign_and_unowned_parents() {
        use phoenix_core::domain::db_schema::NonEmptyString;

        let work = ConvMode::Branch {
            branch_name: NonEmptyString::new("feature").unwrap(),
            worktree_path: NonEmptyString::new("/tmp").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
        };
        for mode in [ConvMode::Direct, work] {
            for remove_owner in [false, true] {
                let db = Database::open_in_memory().await.unwrap();
                let input = direct_writer_input();
                let (owner_call, scope) =
                    writer_continuation_fixture(&db, input.clone(), &mode).await;
                assert!(db
                    .is_sub_agent_continuation_parent("parent", "child")
                    .await
                    .unwrap());
                assert!(db.sub_agent_terminal_is_accepted("child").await.unwrap());
                let authority: String = sqlx::query_scalar(
                    "SELECT execution_authority FROM sub_agent_runs WHERE run_id='child'",
                )
                .fetch_one(db.pool())
                .await
                .unwrap();
                assert_eq!(authority, "write_capable");

                let (call, actual_scope) = if remove_owner {
                    let child = db.get_conversation("child").await.unwrap();
                    let parent = db.get_conversation("parent").await.unwrap();
                    assert_eq!(child.attached_work_scope_id.as_ref(), Some(&scope));
                    assert_eq!(parent.attached_work_scope_id.as_ref(), Some(&scope));
                    let deleted = sqlx::query("DELETE FROM product_conversation_work_scopes WHERE work_scope_id=?1 AND product_conversation_id=?2")
                        .bind(scope.as_str()).bind(parent.product_conversation_id.as_str())
                        .execute(db.pool()).await.unwrap();
                    assert_eq!(deleted.rows_affected(), 1);
                    (owner_call.clone(), scope.clone())
                } else {
                    let foreign = db
                        .create_conversation_with_project(
                            "foreign",
                            "foreign",
                            "/tmp",
                            true,
                            None,
                            Some("gpt-6.2-sol"),
                            None,
                            &mode,
                            None,
                            None,
                            None,
                            phoenix_core::llm_language::LlmLanguage::default(),
                            None,
                        )
                        .await
                        .unwrap();
                    let foreign_scope = foreign.attached_work_scope_id.unwrap();
                    assert_ne!(foreign_scope, scope);
                    let call = SubAgentSpawnInvocation {
                        parent_conversation_id: foreign.id,
                        assistant_message_id: "foreign-assistant".into(),
                        tool_use_id: "foreign-call".into(),
                        batch_id: "foreign-run".into(),
                    };
                    select_continuation_call(&db, &call, input.clone()).await;
                    (call, foreign_scope)
                };
                assert!(!db
                    .is_sub_agent_continuation_parent(&call.parent_conversation_id, "child")
                    .await
                    .unwrap());
                let before = continuation_effect_counts(&db).await;
                let error = admit_fixture_continuation(&db, &call, &input, Some(&actual_scope), 2)
                    .await
                    .unwrap_err();
                assert!(
                    matches!(error, DbError::SubAgentLifecycleConflict(ref text) if text == CONTINUATION_RUN_REFUSAL),
                    "{error:?}"
                );
                assert_eq!(continuation_effect_counts(&db).await, before);
                if !remove_owner {
                    let admitted =
                        admit_fixture_continuation(&db, &owner_call, &input, Some(&scope), 2)
                            .await
                            .unwrap();
                    assert!(!admitted.replayed);
                    assert_eq!(admitted.run_id, "second-run");
                }
            }
        }
    }

    #[tokio::test]
    async fn migrated_direct_writer_continues_from_current_successor_only() {
        let db = Database::open_in_memory().await.unwrap();
        let input = direct_writer_input();
        let (mut invocation, scope) = direct_writer_continuation_fixture(&db, input.clone()).await;
        let successor = handoff_continuation_parent(&db, "parent").await;
        assert!(!db
            .is_sub_agent_continuation_parent("parent", "child")
            .await
            .unwrap());
        assert!(db
            .is_sub_agent_continuation_parent(&successor, "child")
            .await
            .unwrap());
        invocation.parent_conversation_id = successor.clone();
        select_continuation_call(&db, &invocation, input.clone()).await;
        let admitted = admit_fixture_continuation(&db, &invocation, &input, Some(&scope), 2)
            .await
            .unwrap();
        assert_eq!(admitted.run_id, "second-run");
        assert_eq!(
            db.sub_agent_parent_conversation_id("second-run")
                .await
                .unwrap(),
            successor
        );
        assert_eq!(
            db.get_conversation("child")
                .await
                .unwrap()
                .parent_conversation_id
                .as_deref(),
            Some("parent")
        );
    }

    #[tokio::test]
    async fn migrated_direct_writer_cancellation_targets_the_exact_run() {
        let db = Database::open_in_memory().await.unwrap();
        let input = direct_writer_input();
        let (invocation, scope) = direct_writer_continuation_fixture(&db, input.clone()).await;
        admit_fixture_continuation(&db, &invocation, &input, Some(&scope), 2)
            .await
            .unwrap();
        let now = phoenix_time::utc_now();
        assert_eq!(
            db.request_sub_agent_cancellation("child", SubAgentTerminalCause::Cancelled, now)
                .await
                .unwrap(),
            SubAgentCancellationOutcome::AlreadyTerminal
        );
        assert_eq!(
            db.request_sub_agent_cancellation("second-run", SubAgentTerminalCause::Cancelled, now)
                .await
                .unwrap(),
            SubAgentCancellationOutcome::CancelledBeforeDispatch
        );
        assert_eq!(
            db.request_sub_agent_cancellation("second-run", SubAgentTerminalCause::Cancelled, now)
                .await
                .unwrap(),
            SubAgentCancellationOutcome::AlreadyTerminal
        );
        assert!(matches!(
            db.sub_agent_terminal_outcome_for_run("child")
                .await
                .unwrap(),
            Some(SubAgentOutcome::BudgetExhausted { .. })
        ));
        assert!(matches!(
            db.sub_agent_terminal_outcome_for_run("second-run")
                .await
                .unwrap(),
            Some(SubAgentOutcome::Failure {
                error_kind: ErrorKind::Cancelled,
                ..
            })
        ));
        assert_eq!(db.get_messages("child").await.unwrap().len(), 2);
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "the same API and trigger checks cover each ownership loss"
    )]
    async fn migrated_direct_writer_refuses_lost_ownership_at_api_and_trigger() {
        for case in [
            "foreign",
            "stale",
            "unowned",
            "parent-archived",
            "child-archived",
            "repair",
            "missing-owner",
            "mismatched",
            "restricted",
            "retired",
        ] {
            let db = Database::open_in_memory().await.unwrap();
            let input = direct_writer_input();
            let (mut invocation, scope) =
                direct_writer_continuation_fixture(&db, input.clone()).await;
            match case {
                "foreign" => {
                    db.create_conversation("foreign", "foreign", "/tmp", true, None, None)
                        .await
                        .unwrap();
                    invocation.parent_conversation_id = "foreign".into();
                    select_continuation_call(&db, &invocation, input.clone()).await;
                }
                "stale" => {
                    handoff_continuation_parent(&db, "parent").await;
                    select_continuation_call(&db, &invocation, input.clone()).await;
                }
                "unowned" => {
                    sqlx::query(
                        "DELETE FROM product_conversation_work_scopes WHERE work_scope_id=?1",
                    )
                    .bind(scope.as_str())
                    .execute(db.pool())
                    .await
                    .unwrap();
                }
                "parent-archived" => {
                    sqlx::query("UPDATE conversations SET archived=1 WHERE id='parent'")
                        .execute(db.pool())
                        .await
                        .unwrap();
                }
                "child-archived" => {
                    sqlx::query("UPDATE conversations SET archived=1 WHERE id='child'")
                        .execute(db.pool())
                        .await
                        .unwrap();
                }
                "repair" => {
                    sqlx::query("INSERT INTO product_conversation_work_scope_repairs VALUES (?1, 'a', 'b', 'needs_repair')").bind(scope.as_str()).execute(db.pool()).await.unwrap();
                }
                "missing-owner" => {
                    sqlx::query("INSERT INTO product_conversation_work_scope_missing_owners VALUES (?1, 'needs_repair')").bind(scope.as_str()).execute(db.pool()).await.unwrap();
                }
                "mismatched" => {
                    sqlx::query("UPDATE conversations SET work_scope_id=NULL WHERE id='child'")
                        .execute(db.pool())
                        .await
                        .unwrap();
                }
                "restricted" => {
                    sqlx::query(
                        "UPDATE work_scopes SET authority_kind='restricted_explore' WHERE id=?1",
                    )
                    .bind(scope.as_str())
                    .execute(db.pool())
                    .await
                    .unwrap();
                }
                "retired" => {
                    sqlx::query("UPDATE work_scopes SET lifecycle='retired', retired_at=?2, retired_reason='test' WHERE id=?1")
                        .bind(scope.as_str()).bind(phoenix_time::utc_now().to_rfc3339()).execute(db.pool()).await.unwrap();
                }
                _ => unreachable!(),
            }
            assert!(
                !db.is_sub_agent_continuation_parent(&invocation.parent_conversation_id, "child")
                    .await
                    .unwrap(),
                "{case}"
            );
            assert!(
                admit_fixture_continuation(&db, &invocation, &input, Some(&scope), 2)
                    .await
                    .is_err(),
                "{case}"
            );
            assert_eq!(db.get_messages("child").await.unwrap().len(), 1, "{case}");
            let mut tx = db.pool().begin().await.unwrap();
            sqlx::query("UPDATE sub_agent_runs SET superseded_terminal_state=(SELECT state FROM conversations WHERE id='child') WHERE run_id='child'").execute(&mut *tx).await.unwrap();
            sqlx::query("INSERT INTO sub_agent_batches(batch_id,parent_conversation_id,parallel_work_qualified,admitted_at_unix_micros,origin_assistant_message_id,origin_tool_use_id) VALUES('attempt',?1,0,1,'attempt-assistant','attempt-tool')")
                .bind(&invocation.parent_conversation_id).execute(&mut *tx).await.unwrap();
            let error = sqlx::query("INSERT INTO sub_agent_runs(child_conversation_id,batch_id,predecessor_run_id,instruction_supplied,ordinal,execution_authority,max_turns,timeout_millis) VALUES('child','attempt','child',1,0,'write_capable',5,1000)")
                .execute(&mut *tx).await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("sub-agent run is not admissible"),
                "{case}: {error}"
            );
            tx.rollback().await.unwrap();
        }
    }

    #[tokio::test]
    async fn repeated_parent_handoffs_keep_spawn_provenance_and_exact_delivery() {
        let db = Database::open_in_memory().await.unwrap();
        let mut input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let (_, scope) = continuation_fixture(&db, input.clone()).await;
        let mut prior_parent = "parent".to_string();
        let mut admitted = Vec::new();
        for (run_id, sequence) in [("second-run", 2), ("third-run", 3)] {
            let current_parent = handoff_continuation_parent(&db, &prior_parent).await;
            assert!(!db
                .is_sub_agent_continuation_parent(&prior_parent, "child")
                .await
                .unwrap());
            assert!(db
                .is_sub_agent_continuation_parent(&current_parent, "child")
                .await
                .unwrap());
            let invocation = SubAgentSpawnInvocation {
                parent_conversation_id: current_parent.clone(),
                assistant_message_id: format!("assistant-{run_id}"),
                tool_use_id: "continue-call".into(),
                batch_id: run_id.into(),
            };
            select_continuation_call(&db, &invocation, input.clone()).await;
            let admission =
                admit_fixture_continuation(&db, &invocation, &input, scope.as_ref(), sequence)
                    .await
                    .unwrap();
            assert_eq!(admission.run_id, run_id);
            assert!(!admission.replayed);
            let origin = db
                .sub_agent_continuation_origin(run_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(origin.parent_conversation_id, current_parent);
            assert_eq!(origin.assistant_message_id, invocation.assistant_message_id);
            assert_eq!(origin.tool_use_id, invocation.tool_use_id);
            assert_eq!(
                db.sub_agent_parent_conversation_id(run_id).await.unwrap(),
                current_parent
            );
            settle_fixture_budget(&db, run_id).await;
            admitted.push((invocation, input.clone()));
            prior_parent = current_parent;
            input.after_run_id = run_id.into();
        }
        let (old_call, old_input) = &admitted[0];
        let replay = admit_fixture_continuation(&db, old_call, old_input, scope.as_ref(), 4)
            .await
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.run_id, "second-run");
        let child = db.get_conversation("child").await.unwrap();
        assert_eq!(child.parent_conversation_id.as_deref(), Some("parent"));
        assert_eq!(
            db.sub_agent_parent_conversation_id("child").await.unwrap(),
            "parent"
        );
        assert_eq!(db.get_messages("child").await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn ordinary_successor_needs_the_exact_active_owned_scope() {
        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let (mut invocation, scope) = continuation_fixture(&db, input.clone()).await;
        let scope = scope.unwrap();
        invocation.parent_conversation_id = handoff_continuation_parent(&db, "parent").await;
        let parent_id = &invocation.parent_conversation_id;
        select_continuation_call(&db, &invocation, input.clone()).await;
        let foreign = db
            .create_conversation("foreign", "foreign", "/tmp", true, None, None)
            .await
            .unwrap();
        let foreign_call = SubAgentSpawnInvocation {
            parent_conversation_id: foreign.id,
            ..invocation.clone()
        };
        select_continuation_call(&db, &foreign_call, input.clone()).await;
        assert!(!db
            .is_sub_agent_continuation_parent("foreign", "child")
            .await
            .unwrap());
        assert!(admit_fixture_continuation(
            &db,
            &foreign_call,
            &input,
            foreign.attached_work_scope_id.as_ref(),
            2,
        )
        .await
        .is_err());

        for archived in [true, false] {
            sqlx::query("UPDATE conversations SET archived = ?1 WHERE id = 'child'")
                .bind(archived)
                .execute(db.pool())
                .await
                .unwrap();
            assert_eq!(
                db.is_sub_agent_continuation_parent(parent_id, "child")
                    .await
                    .unwrap(),
                !archived
            );
        }

        let now = phoenix_time::utc_now().to_rfc3339();
        sqlx::query("INSERT INTO work_scopes (id, authority_kind, lifecycle, environment_kind, cwd, created_at, updated_at) VALUES ('different-scope', 'work', 'active', 'unowned_cwd', '/tmp', ?1, ?1)")
            .bind(&now).execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE conversations SET work_scope_id = 'different-scope' WHERE id = ?1")
            .bind(parent_id)
            .execute(db.pool())
            .await
            .unwrap();
        let changed_scope = db
            .get_conversation(parent_id)
            .await
            .unwrap()
            .attached_work_scope_id;
        assert!(!db
            .is_sub_agent_continuation_parent(parent_id, "child")
            .await
            .unwrap());
        assert!(
            admit_fixture_continuation(&db, &invocation, &input, changed_scope.as_ref(), 2)
                .await
                .is_err()
        );
        sqlx::query("UPDATE conversations SET work_scope_id = ?2 WHERE id = ?1")
            .bind(parent_id)
            .bind(scope.as_str())
            .execute(db.pool())
            .await
            .unwrap();

        sqlx::query("UPDATE work_scopes SET lifecycle = 'retired', retired_at = ?2, retired_reason = 'test' WHERE id = ?1")
            .bind(scope.as_str()).bind(now).execute(db.pool()).await.unwrap();
        assert!(!db
            .is_sub_agent_continuation_parent(parent_id, "child")
            .await
            .unwrap());
        assert!(
            admit_fixture_continuation(&db, &invocation, &input, Some(&scope), 2)
                .await
                .is_err()
        );
        assert_eq!(db.get_messages("child").await.unwrap().len(), 1);
        assert_eq!(
            db.sub_agent_run_for_child("child").await.unwrap().0,
            "child"
        );
    }

    #[tokio::test]
    async fn coordinator_head_inherits_its_filesystem_free_research_child() {
        let db = Database::open_in_memory().await.unwrap();
        db.initialize_coordinator_work_scope("/owned/coordinator")
            .await
            .unwrap();
        let coordinator = db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let mut batch = atomic_batch("research", coordinator.attached_work_scope_id.clone());
        batch.parent_conversation_id.clone_from(&coordinator.id);
        batch.children[0].run.execution_authority = SubAgentExecutionAuthority::ReadOnly;
        batch.children[0].environment =
            phoenix_core::domain::sm_state::ConversationExecutionEnvironment::NoFilesystem;
        db.admit_sub_agent_batch_atomically(&batch)
            .await
            .established()
            .unwrap()
            .unwrap();
        settle_fixture_budget(&db, "child").await;
        let successor = handoff_continuation_parent(&db, &coordinator.id).await;
        assert!(!db
            .is_sub_agent_continuation_parent(&coordinator.id, "child")
            .await
            .unwrap());
        assert!(db
            .is_sub_agent_continuation_parent(&successor, "child")
            .await
            .unwrap());
        let invocation = SubAgentSpawnInvocation {
            parent_conversation_id: successor,
            assistant_message_id: "research-continued".into(),
            tool_use_id: "continue-call".into(),
            batch_id: "second-run".into(),
        };
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 5,
            instruction: None,
        };
        select_continuation_call(&db, &invocation, input.clone()).await;
        let admission = admit_fixture_continuation(
            &db,
            &invocation,
            &input,
            coordinator.attached_work_scope_id.as_ref(),
            2,
        )
        .await
        .unwrap();
        assert_eq!(admission.mode, SubAgentMode::Explore);
        let child = db.get_conversation("child").await.unwrap();
        assert!(child.cwd.is_empty());
        assert!(child.attached_work_scope_id.is_none());
        assert_eq!(
            child.parent_conversation_id.as_deref(),
            Some(coordinator.id.as_str())
        );
    }

    #[tokio::test]
    async fn continuation_dispatch_lookup_is_exact_and_propagates_database_errors() {
        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let (invocation, scope) = continuation_fixture(&db, input.clone()).await;
        assert_eq!(
            db.sub_agent_continuation_dispatch_config("child", "child")
                .await
                .unwrap(),
            Some((10, 1000))
        );
        for (child, run) in [("child", "missing"), ("other", "child")] {
            assert_eq!(
                db.sub_agent_continuation_dispatch_config(child, run)
                    .await
                    .unwrap(),
                None
            );
        }
        admit_fixture_continuation(&db, &invocation, &input, scope.as_ref(), 2)
            .await
            .unwrap();
        assert_eq!(
            db.sub_agent_continuation_dispatch_config("child", "child")
                .await
                .unwrap(),
            Some((10, 1000))
        );
        assert_eq!(
            db.sub_agent_continuation_dispatch_config("child", "second-run")
                .await
                .unwrap(),
            Some((15, 1000))
        );
        let fresh_call = SubAgentSpawnInvocation {
            assistant_message_id: "fresh-assistant".into(),
            tool_use_id: "fresh-call".into(),
            batch_id: "third-run".into(),
            ..invocation.clone()
        };
        let error = db
            .admit_sub_agent_continuation(
                &fresh_call,
                &input,
                scope.as_ref(),
                false,
                1000,
                phoenix_time::utc_now(),
                3,
            )
            .await
            .established()
            .unwrap()
            .unwrap_err();
        assert!(
            matches!(error, DbError::SubAgentLifecycleConflict(ref text) if text == CONTINUATION_RUN_REFUSAL)
        );
        let replay = db
            .admit_sub_agent_continuation(
                &invocation,
                &input,
                scope.as_ref(),
                false,
                1000,
                phoenix_time::utc_now(),
                3,
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.run_id, "second-run");
        assert_eq!(db.get_messages("child").await.unwrap().len(), 2);

        db.pool().close().await;
        assert!(matches!(
            db.sub_agent_continuation_dispatch_config("child", "child")
                .await,
            Err(DbError::Sqlx(_))
        ));
    }

    #[tokio::test]
    async fn continued_run_replay_and_predecessor_cancellation_are_exact() {
        use phoenix_core::domain::sm_state::SubAgentOutcome;

        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let (mut invocation, scope) = continuation_fixture(&db, input.clone()).await;
        let admitted = db
            .admit_sub_agent_continuation(
                &invocation,
                &input,
                scope.as_ref(),
                false,
                1000,
                phoenix_time::utc_now(),
                2,
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert_eq!(admitted.run_id, "second-run");
        assert_eq!(admitted.mode, SubAgentMode::Explore);
        assert_eq!(
            admitted.instruction.unwrap().content,
            MessageContent::user("Continue the prior assignment."),
        );
        assert_eq!(
            db.sub_agent_terminal_outcome_for_run("child")
                .await
                .unwrap(),
            Some(SubAgentOutcome::BudgetExhausted { report: None }),
        );
        assert_eq!(
            db.request_sub_agent_cancellation(
                "child",
                SubAgentTerminalCause::TimedOut,
                phoenix_time::utc_now()
            )
            .await
            .unwrap(),
            SubAgentCancellationOutcome::AlreadyTerminal,
        );
        assert_eq!(
            db.sub_agent_run_for_child("child").await.unwrap(),
            ("second-run".into(), 15, 1000)
        );
        assert!(matches!(
            db.get_conversation("child").await.unwrap().state,
            ConvState::Idle
        ));
        invocation.batch_id = "different-retry-batch".into();
        let replay = db
            .admit_sub_agent_continuation(
                &invocation,
                &input,
                scope.as_ref(),
                false,
                1000,
                phoenix_time::utc_now(),
                3,
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert_eq!(replay.run_id, admitted.run_id);
        assert!(replay.replayed && replay.instruction.is_none());
        let changed = ContinueSubagentInput {
            additional_turns: 16,
            ..input
        };
        assert!(db
            .sub_agent_continuation_replay(&invocation, &changed)
            .await
            .is_err());
        assert_eq!(db.get_messages("child").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn restart_answers_continuation_admitted_before_parent_adoption() {
        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: Some("Finish the test.".into()),
        };
        let (invocation, scope) = continuation_fixture(&db, input.clone()).await;
        db.admit_sub_agent_continuation(
            &invocation,
            &input,
            scope.as_ref(),
            false,
            1000,
            phoenix_time::utc_now(),
            2,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        db.reset_all_to_idle().await.unwrap();
        let receipt_id = phoenix_core::domain::tool_result_identity::tool_result_message_id(
            &invocation.assistant_message_id,
            &invocation.tool_use_id,
        );
        let messages = db.get_messages("parent").await.unwrap();
        let receipt = messages
            .iter()
            .find(|message| message.message_id == receipt_id)
            .unwrap();
        let MessageContent::Tool(tool) = &receipt.content else {
            panic!("missing tool result")
        };
        assert!(tool.content().contains("Run: second-run"));
        assert!(tool
            .content()
            .contains("Sub-agent interrupted by server restart"));
        assert!(db
            .sub_agent_terminal_is_accepted("second-run")
            .await
            .unwrap());
        assert_eq!(db.get_messages("child").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn restart_answers_inherited_run_at_the_successor_call_and_resumes_it() {
        use phoenix_core::domain::tool_result_identity::tool_result_message_id;

        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let (mut invocation, scope) = continuation_fixture(&db, input.clone()).await;
        invocation.parent_conversation_id = handoff_continuation_parent(&db, "parent").await;
        let parent_id = &invocation.parent_conversation_id;
        select_continuation_call(&db, &invocation, input.clone()).await;
        admit_fixture_continuation(&db, &invocation, &input, scope.as_ref(), 2)
            .await
            .unwrap();

        db.reset_all_to_idle().await.unwrap();

        let receipt_id =
            tool_result_message_id(&invocation.assistant_message_id, &invocation.tool_use_id);
        let receipt = db
            .get_messages(parent_id)
            .await
            .unwrap()
            .into_iter()
            .find(|message| message.message_id == receipt_id)
            .unwrap();
        let MessageContent::Tool(tool) = receipt.content else {
            panic!("missing successor tool result");
        };
        assert_eq!(tool.tool_use_id, invocation.tool_use_id);
        assert!(tool.content().contains("Run: second-run"));
        assert!(tool
            .content()
            .contains("Sub-agent interrupted by server restart"));
        assert!(!db
            .get_messages("parent")
            .await
            .unwrap()
            .iter()
            .any(|message| message.message_id == receipt_id));
        assert!(db
            .sub_agent_terminal_is_accepted("second-run")
            .await
            .unwrap());
        let actions = db.list_startup_parent_actions().await.unwrap();
        assert!(actions.iter().any(|action| {
            action.conversation_id == *parent_id && action.action == StartupParentAction::Resume
        }));
    }

    #[tokio::test]
    async fn malformed_parent_round_prevents_startup_continuation_settlement() {
        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let (invocation, scope) = continuation_fixture(&db, input.clone()).await;
        db.admit_sub_agent_continuation(
            &invocation,
            &input,
            scope.as_ref(),
            false,
            1000,
            phoenix_time::utc_now(),
            2,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        let mut parent_state = db.get_conversation("parent").await.unwrap().state;
        let ConvState::ToolExecuting {
            assistant_message, ..
        } = &mut parent_state
        else {
            panic!("parent should still own the selected continuation");
        };
        assistant_message
            .content
            .push(assistant_message.content[0].clone());
        db.update_conversation_state("parent", &parent_state)
            .await
            .unwrap();
        assert!(db.reset_all_to_idle().await.is_err());
        assert!(db
            .sub_agent_terminal_outcome_for_run("second-run")
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            db.get_conversation("parent").await.unwrap().state,
            parent_state
        );
        assert!(matches!(
            db.get_conversation("child").await.unwrap().state,
            ConvState::Idle
        ));
        assert!(db.get_messages("parent").await.unwrap().is_empty());
    }

    async fn completed_continuation_fixture(
        db: &Database,
        input: &ContinueSubagentInput,
        now: DateTime<Utc>,
        child_result: &str,
    ) -> SubAgentSpawnInvocation {
        let (invocation, scope) = continuation_fixture(db, input.clone()).await;
        db.admit_sub_agent_continuation(&invocation, input, scope.as_ref(), false, 1000, now, 2)
            .await
            .established()
            .unwrap()
            .unwrap();
        db.update_child_state_and_record_sub_agent_terminal(
            &invocation.batch_id,
            &ConvState::Completed {
                result: child_result.to_string(),
            },
            now,
            SubAgentTerminalCause::SubmitResult,
            now,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        invocation
    }

    #[tokio::test]
    async fn canonical_checkpoint_commits_continuation_result_and_acceptance_together() {
        use phoenix_core::domain::db_schema::FinalizedToolResult;
        use phoenix_core::domain::sm_state::SubAgentOutcome;
        use phoenix_core::domain::sub_agent_result::continued_child_result;

        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let now = phoenix_time::utc_now();
        let child_result = "Checked the edit.";
        let invocation = completed_continuation_fixture(&db, &input, now, child_result).await;
        let parent_id = &invocation.parent_conversation_id;
        let run_id = &invocation.batch_id;
        let ConvState::ToolExecuting {
            assistant_message, ..
        } = db.get_conversation(parent_id).await.unwrap().state
        else {
            panic!("selected continuation has no assistant round");
        };
        let assistant = Message {
            message_id: invocation.assistant_message_id.clone(),
            conversation_id: parent_id.clone(),
            sequence_id: 1,
            message_type: MessageType::Agent,
            content: MessageContent::agent(assistant_message.content),
            display_data: None,
            usage_data: None,
            origin: InputOrigin::SystemGenerated,
            created_at: now,
        };
        let result = FinalizedToolResult::new(
            &assistant.message_id,
            parent_id,
            2,
            now,
            &continued_child_result(
                invocation.tool_use_id,
                &input.child_id,
                run_id,
                &SubAgentOutcome::Success {
                    result: child_result.into(),
                },
            ),
        );
        let state = ConvState::LlmRequesting { attempt: 1 };
        let checkpoint = || {
            db.persist_tool_round_and_state(
                parent_id,
                &assistant,
                std::slice::from_ref(&result),
                &state,
                now,
            )
        };
        let refuse_acceptance = "CREATE TRIGGER refuse_continuation_acceptance
            BEFORE UPDATE OF parent_accepted_at_unix_micros ON sub_agent_runs
            WHEN OLD.batch_id = 'second-run'
            BEGIN SELECT RAISE(ABORT, 'refused continuation acceptance'); END";
        sqlx::query(refuse_acceptance)
            .execute(db.pool())
            .await
            .unwrap();

        let error = checkpoint().await.unwrap_err();
        assert!(error
            .to_string()
            .contains("refused continuation acceptance"));
        assert!(db.get_messages(parent_id).await.unwrap().is_empty());
        assert!(matches!(
            db.get_conversation(parent_id).await.unwrap().state,
            ConvState::ToolExecuting { .. }
        ));
        assert!(!db.sub_agent_terminal_is_accepted(run_id).await.unwrap());

        sqlx::query("DROP TRIGGER refuse_continuation_acceptance")
            .execute(db.pool())
            .await
            .unwrap();
        checkpoint().await.unwrap();
        assert!(db.sub_agent_terminal_is_accepted(run_id).await.unwrap());
        assert!(matches!(
            db.get_conversation(parent_id).await.unwrap().state,
            ConvState::LlmRequesting { attempt: 1 }
        ));

        sqlx::query(refuse_acceptance)
            .execute(db.pool())
            .await
            .unwrap();
        checkpoint().await.unwrap();
        let messages = db.get_messages(parent_id).await.unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].message_id, assistant.message_id);
        assert_eq!(messages[1].message_id, result.row().message_id);
        assert_eq!(messages[1].content, result.row().content);
        assert_eq!(messages[1].display_data, result.row().display_data);
    }

    #[tokio::test]
    async fn startup_accepts_checkpointed_final_continuation_without_rewriting_result() {
        use phoenix_core::domain::sm_state::SubAgentOutcome;
        use phoenix_core::domain::sub_agent_result::continued_child_result;
        use phoenix_core::domain::tool_result_identity::tool_result_message_id;

        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let child_result = "Checked the edit.";
        let invocation =
            completed_continuation_fixture(&db, &input, phoenix_time::utc_now(), child_result)
                .await;
        let ConvState::ToolExecuting {
            assistant_message, ..
        } = db.get_conversation("parent").await.unwrap().state
        else {
            panic!("selected continuation has no assistant round");
        };
        db.add_message(
            &invocation.assistant_message_id,
            "parent",
            &MessageContent::agent(assistant_message.content),
            None,
            None,
        )
        .await
        .unwrap();
        let result = continued_child_result(
            invocation.tool_use_id.clone(),
            "child",
            "second-run",
            &SubAgentOutcome::Success {
                result: child_result.into(),
            },
        );
        let canonical_id =
            tool_result_message_id(&invocation.assistant_message_id, &invocation.tool_use_id);
        let canonical = db
            .add_message(
                &canonical_id,
                "parent",
                &MessageContent::Tool(tool_result_transcript_content(&result)),
                result.display_data(),
                None,
            )
            .await
            .unwrap();
        db.update_conversation_state("parent", &ConvState::LlmRequesting { attempt: 1 })
            .await
            .unwrap();

        db.reset_all_to_idle().await.unwrap();
        let messages = db.get_messages("parent").await.unwrap();
        assert_eq!(messages.len(), 2);
        let received = messages
            .iter()
            .find(|message| message.message_id == canonical_id)
            .unwrap();
        assert_eq!(received.content, canonical.content);
        assert_eq!(received.display_data, canonical.display_data);
        assert_eq!(received.created_at, canonical.created_at);
        assert!(db
            .sub_agent_terminal_is_accepted("second-run")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn startup_uses_exact_parent_stop_for_run_without_cancel_acknowledgement() {
        use phoenix_core::domain::sm_event::CancelCause;
        use phoenix_core::domain::sm_state::SubAgentOutcome;

        let db = Database::open_in_memory().await.unwrap();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "child".into(),
            additional_turns: 15,
            instruction: None,
        };
        let (invocation, scope) = continuation_fixture(&db, input.clone()).await;
        db.admit_sub_agent_continuation(
            &invocation,
            &input,
            scope.as_ref(),
            false,
            1000,
            phoenix_time::utc_now(),
            2,
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        let ConvState::ToolExecuting {
            assistant_message, ..
        } = db.get_conversation("parent").await.unwrap().state
        else {
            panic!("selected continuation has no assistant round");
        };
        let parent = ConvState::CancellingTool {
            tool_use_id: invocation.tool_use_id.clone(),
            cause: CancelCause::UserRequested,
            skipped_tools: vec![],
            completed_results: vec![],
            assistant_message,
            pending_sub_agents: vec![],
        };
        db.update_conversation_state("parent", &parent)
            .await
            .unwrap();
        let cancelled = serde_json::to_string(&parent).unwrap();
        assert_eq!(
            exact_continuation_parent_cancel_cause(
                &cancelled,
                "second-run",
                "different-assistant",
                &invocation.tool_use_id,
            )
            .unwrap(),
            None,
        );
        assert_eq!(
            exact_continuation_parent_cancel_cause(
                &cancelled,
                "second-run",
                &invocation.assistant_message_id,
                "different-tool",
            )
            .unwrap(),
            None,
        );

        db.reset_all_to_idle().await.unwrap();
        assert_eq!(
            db.sub_agent_terminal_outcome_for_run("second-run")
                .await
                .unwrap(),
            Some(SubAgentOutcome::Failure {
                error_kind: ErrorKind::Cancelled,
                error: "Sub-agent cancelled".into(),
            }),
        );
        assert!(db
            .sub_agent_terminal_is_accepted("second-run")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn coordinator_research_admission_persists_no_filesystem_or_scope() {
        for with_home in [false, true] {
            let db = Database::open_in_memory().await.unwrap();
            if with_home {
                db.initialize_coordinator_work_scope("/owned/coordinator")
                    .await
                    .unwrap();
            }
            let parent = db
                .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
                .await
                .unwrap();
            assert_eq!(parent.attached_work_scope_id.is_some(), with_home);
            let mut batch = atomic_batch("research", parent.attached_work_scope_id);
            batch.parent_conversation_id = parent.id;
            batch.children[0].run.execution_authority = SubAgentExecutionAuthority::ReadOnly;
            batch.children[0].environment =
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::NoFilesystem;
            db.admit_sub_agent_batch_atomically(&batch)
                .await
                .established()
                .unwrap()
                .unwrap();
            let child = db.get_conversation("child").await.unwrap();
            assert!(child.cwd.is_empty());
            assert!(child.attached_work_scope_id.is_none());
            let cwd: Option<String> = sqlx::query_scalar(
                "SELECT sub_agent_cwd_override FROM conversations WHERE id = 'child'",
            )
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(cwd, None);
        }
    }

    #[tokio::test]
    async fn research_admission_rejects_ordinary_parent_or_coordinator_workspace_overrides() {
        use phoenix_core::domain::sm_state::ConversationExecutionEnvironment;
        for invalid in ["ordinary", "filesystem", "work", "direct"] {
            let db = Database::open_in_memory().await.unwrap();
            let mut batch = if invalid == "ordinary" {
                let scope = atomic_parent(&db).await;
                atomic_batch("invalid", scope)
            } else {
                let parent = db
                    .get_or_create_coordinator(
                        None,
                        phoenix_core::llm_language::LlmLanguage::default(),
                    )
                    .await
                    .unwrap();
                let mut batch = atomic_batch("invalid", None);
                batch.parent_conversation_id = parent.id;
                batch
            };
            batch.children[0].environment = if invalid == "filesystem" {
                ConversationExecutionEnvironment::Filesystem {
                    working_dir: "/tmp".into(),
                }
            } else {
                ConversationExecutionEnvironment::NoFilesystem
            };
            batch.children[0].run.execution_authority = if invalid == "work" {
                SubAgentExecutionAuthority::WriteCapable
            } else {
                SubAgentExecutionAuthority::ReadOnly
            };
            if invalid == "direct" {
                batch.children[0].conv_mode = ConvMode::Direct;
            }
            assert!(
                db.admit_sub_agent_batch_atomically(&batch)
                    .await
                    .established()
                    .unwrap()
                    .is_err(),
                "{invalid}"
            );
            assert!(
                db.get_conversation("child").await.is_err(),
                "no partial child: {invalid}"
            );
        }
    }

    #[tokio::test]
    async fn atomic_admission_classifies_commit_acknowledgement_failure() {
        for commit in [
            SubAgentAdmissionCommit::CommittedError,
            SubAgentAdmissionCommit::RolledBackError,
            SubAgentAdmissionCommit::CommittedLookupUnavailable,
        ] {
            let db = Database::open_in_memory().await.unwrap();
            let parent_scope = atomic_parent(&db).await;
            let admission = atomic_batch("batch", parent_scope);
            let result = db
                .admit_sub_agent_batch_atomically_with_commit(&admission, commit)
                .await;
            match commit {
                SubAgentAdmissionCommit::CommittedError => assert_eq!(
                    result.established().unwrap().unwrap(),
                    SubAgentBatchAdmissionOutcome::Admitted
                ),
                SubAgentAdmissionCommit::RolledBackError => {
                    assert!(result.established().unwrap().is_err());
                    assert!(!db.sub_agent_lifecycle_exists("child").await.unwrap());
                }
                SubAgentAdmissionCommit::CommittedLookupUnavailable => {
                    assert!(matches!(
                        result,
                        crate::workflow::LocalAuthorityResult::DurableFactUnclassified
                    ));
                    assert!(db.sub_agent_lifecycle_exists("child").await.unwrap());
                }
                SubAgentAdmissionCommit::Normal => unreachable!(),
            }
        }
    }

    #[tokio::test]
    async fn atomic_admission_persists_initial_message_origin() {
        let db = Database::open_in_memory().await.unwrap();
        let parent_scope = atomic_parent(&db).await;
        db.admit_sub_agent_batch_atomically(&atomic_batch("origin-batch", parent_scope))
            .await
            .established()
            .unwrap()
            .unwrap();
        let persisted: String =
            sqlx::query_scalar("SELECT origin_kind FROM messages WHERE message_id = 'initial'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(persisted, "sub_agent_task");
        let loaded = db.get_messages("child").await.unwrap();
        assert_eq!(
            loaded[0].origin,
            phoenix_core::domain::db_schema::InputOrigin::SubAgentTask
        );
    }

    #[tokio::test]
    async fn sub_agent_task_backfill_relabels_only_registered_child_openings() {
        let db = Database::open_in_memory().await.unwrap();
        let parent_scope = atomic_parent(&db).await;
        db.admit_sub_agent_batch_atomically(&atomic_batch("backfill-batch", parent_scope))
            .await
            .established()
            .unwrap()
            .unwrap();
        let (content, created_at): (String, String) =
            sqlx::query_as("SELECT content, created_at FROM messages WHERE message_id = 'initial'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        sqlx::query(
            "UPDATE messages SET origin_kind = 'system_generated' WHERE message_id = 'initial'",
        )
        .execute(db.pool())
        .await
        .unwrap();
        for (id, conversation, sequence) in
            [("child-later", "child", 2), ("parent-opening", "parent", 1)]
        {
            sqlx::query(
                "INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at, origin_kind)
                 VALUES (?1, ?2, ?3, 'user', ?4, ?5, 'system_generated')",
            )
            .bind(id)
            .bind(conversation)
            .bind(sequence)
            .bind(&content)
            .bind(&created_at)
            .execute(db.pool())
            .await
            .unwrap();
        }
        sqlx::query(crate::migrations::MIGRATION_193_BACKFILL)
            .execute(db.pool())
            .await
            .unwrap();
        let origins: Vec<(String, String)> = sqlx::query_as(
            "SELECT message_id, origin_kind FROM messages
             WHERE message_id IN ('initial', 'child-later', 'parent-opening') ORDER BY message_id",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert_eq!(
            origins,
            [
                ("child-later".to_string(), "system_generated".to_string()),
                ("initial".to_string(), "sub_agent_task".to_string()),
                ("parent-opening".to_string(), "system_generated".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn startup_abandonment_skips_terminal_sibling_and_is_idempotent() {
        let db = Database::open_in_memory().await.unwrap();
        let parent_scope = atomic_parent(&db).await;
        let mut admission = atomic_batch("mixed-batch", parent_scope);
        let mut second = admission.children[0].clone();
        admission.children[0].run.execution_authority = SubAgentExecutionAuthority::ReadOnly;
        second.run.execution_authority = SubAgentExecutionAuthority::ReadOnly;
        second.run.child_conversation_id = "child-live".to_string();
        second.slug = "child-live".to_string();
        second.initial_message_id = "initial-live".to_string();
        admission.children.push(second);
        db.admit_sub_agent_batch_atomically(&admission)
            .await
            .established()
            .unwrap()
            .unwrap();
        db.record_sub_agent_terminal(
            "child",
            SubAgentTerminalCause::SubmitResult,
            phoenix_time::utc_now(),
        )
        .await
        .unwrap();

        db.abandon_all_unactivated_sub_agent_batches(phoenix_time::utc_now())
            .await
            .unwrap();
        db.abandon_all_unactivated_sub_agent_batches(phoenix_time::utc_now())
            .await
            .unwrap();

        assert_eq!(
            db.owed_sub_agent_terminals("parent")
                .await
                .unwrap()
                .iter()
                .map(|terminal| (&terminal.child_conversation_id, terminal.cause))
                .collect::<Vec<_>>(),
            vec![(&"child".to_string(), SubAgentTerminalCause::SubmitResult)]
        );
        assert!(db
            .sub_agent_terminal_is_accepted("child-live")
            .await
            .unwrap());
        let cause: String = sqlx::query_scalar(
            "SELECT terminal_cause FROM sub_agent_runs WHERE child_conversation_id = 'child-live'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(cause, "cancelled");
    }

    #[tokio::test]
    async fn parent_acceptance_classifies_commit_acknowledgement_failure() {
        for commit in [
            SubAgentAcceptanceCommit::CommittedError,
            SubAgentAcceptanceCommit::RolledBackError,
            SubAgentAcceptanceCommit::CommittedLookupUnavailable,
        ] {
            let db = Database::open_in_memory().await.unwrap();
            let parent_scope = atomic_parent(&db).await;
            let admission = atomic_batch("batch", parent_scope);
            db.admit_sub_agent_batch_atomically(&admission)
                .await
                .established()
                .unwrap()
                .unwrap();
            let terminal_at = phoenix_time::utc_now();
            db.record_sub_agent_terminal(
                "child",
                SubAgentTerminalCause::RuntimeFailure,
                terminal_at,
            )
            .await
            .unwrap();
            let state = ConvState::Idle;
            let state_at = phoenix_time::utc_now();
            let accepted_at = phoenix_time::utc_now();
            let result = db
                .update_parent_state_and_accept_sub_agent_with_commit(
                    "parent",
                    &state,
                    state_at,
                    "child",
                    accepted_at,
                    commit,
                )
                .await;
            match commit {
                SubAgentAcceptanceCommit::CommittedError => assert!(
                    result.established().unwrap().is_ok(),
                    "lost acknowledgement is classified as committed"
                ),
                SubAgentAcceptanceCommit::RolledBackError => assert!(
                    result.established().unwrap().is_err(),
                    "rolled back acceptance remains uncommitted"
                ),
                SubAgentAcceptanceCommit::CommittedLookupUnavailable => assert!(matches!(
                    result,
                    crate::workflow::LocalAuthorityResult::DurableFactUnclassified
                )),
                SubAgentAcceptanceCommit::Normal => unreachable!(),
            }
        }
    }

    #[tokio::test]
    async fn live_unactivated_closure_keeps_children_owed_until_parent_fan_in() {
        let db = Database::open_in_memory().await.unwrap();
        let parent_scope = atomic_parent(&db).await;
        let admission = atomic_batch("batch", parent_scope);
        db.admit_sub_agent_batch_atomically(&admission)
            .await
            .established()
            .unwrap()
            .unwrap();
        let closure = batch(
            "batch",
            "parent",
            false,
            &[("child", SubAgentExecutionAuthority::WriteCapable)],
        );
        let terminals = db
            .close_live_unactivated_sub_agent_batch(&closure, phoenix_time::utc_now())
            .await
            .established()
            .unwrap()
            .unwrap();
        assert_eq!(terminals.len(), 1);
        assert!(matches!(
            terminals[0].outcome,
            phoenix_core::domain::sm_state::SubAgentOutcome::Failure {
                error_kind: ErrorKind::Cancelled,
                ..
            }
        ));
        assert!(!db.sub_agent_terminal_is_accepted("child").await.unwrap());
        assert_eq!(
            db.owed_sub_agent_terminals("parent").await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn live_unactivated_closure_classifies_commit_failure_without_acceptance() {
        for cut in [
            TerminalEvidenceTransactionCut::BeforeCommit,
            TerminalEvidenceTransactionCut::AfterCommit,
            TerminalEvidenceTransactionCut::AfterCommitLookupUnavailable,
        ] {
            let db = Database::open_in_memory().await.unwrap();
            let scope = atomic_parent(&db).await;
            db.admit_sub_agent_batch_atomically(&atomic_batch("batch", scope))
                .await
                .established()
                .unwrap()
                .unwrap();
            let closure = batch(
                "batch",
                "parent",
                false,
                &[("child", SubAgentExecutionAuthority::WriteCapable)],
            );
            let result = db
                .close_live_unactivated_sub_agent_batch_with_cut(
                    &closure,
                    phoenix_time::utc_now(),
                    cut,
                )
                .await;
            match cut {
                TerminalEvidenceTransactionCut::BeforeCommit => {
                    assert!(result.established().unwrap().is_err());
                    assert!(db
                        .owed_sub_agent_terminals("parent")
                        .await
                        .unwrap()
                        .is_empty());
                    assert!(matches!(
                        db.get_conversation("child").await.unwrap().state,
                        ConvState::Idle
                    ));
                }
                TerminalEvidenceTransactionCut::AfterCommit => {
                    assert_eq!(result.established().unwrap().unwrap().len(), 1);
                }
                TerminalEvidenceTransactionCut::AfterCommitLookupUnavailable => assert!(matches!(
                    result,
                    crate::workflow::LocalAuthorityResult::DurableFactUnclassified
                )),
                TerminalEvidenceTransactionCut::None => unreachable!(),
            }
            assert!(!db.sub_agent_terminal_is_accepted("child").await.unwrap());
        }
    }

    #[tokio::test]
    async fn live_unactivated_closure_preserves_authentic_terminal_and_rejects_wrong_batch() {
        let db = Database::open_in_memory().await.unwrap();
        let scope = atomic_parent(&db).await;
        db.admit_sub_agent_batch_atomically(&atomic_batch("batch", scope))
            .await
            .established()
            .unwrap()
            .unwrap();
        let outcome = ConvState::Completed {
            result: "authentic result".into(),
        };
        db.update_child_state_and_record_sub_agent_terminal(
            "child",
            &outcome,
            phoenix_time::utc_now(),
            SubAgentTerminalCause::SubmitResult,
            phoenix_time::utc_now(),
        )
        .await
        .established()
        .unwrap()
        .unwrap();
        let mut closure = batch(
            "batch",
            "parent",
            false,
            &[("child", SubAgentExecutionAuthority::WriteCapable)],
        );
        closure.parent_conversation_id = "other-parent".into();
        assert!(db
            .close_live_unactivated_sub_agent_batch(&closure, phoenix_time::utc_now())
            .await
            .established()
            .unwrap()
            .is_err());
        closure.parent_conversation_id = "parent".into();
        let terminals = db
            .close_live_unactivated_sub_agent_batch(&closure, phoenix_time::utc_now())
            .await
            .established()
            .unwrap()
            .unwrap();
        assert_eq!(
            terminals[0].outcome,
            phoenix_core::domain::sm_state::SubAgentOutcome::Success {
                result: "authentic result".into()
            }
        );
        assert_eq!(db.get_conversation("child").await.unwrap().state, outcome);
        assert!(!db.sub_agent_terminal_is_accepted("child").await.unwrap());
    }

    #[tokio::test]
    async fn abandoning_unactivated_batch_terminalizes_and_releases_write_reservation() {
        let db = Database::open_in_memory().await.unwrap();
        let parent_scope = atomic_parent(&db).await;
        let admission = atomic_batch("batch", parent_scope);
        db.admit_sub_agent_batch_atomically(&admission)
            .await
            .established()
            .unwrap()
            .unwrap();

        db.abandon_unactivated_sub_agent_batch("batch", phoenix_time::utc_now())
            .await
            .unwrap();

        assert!(db.sub_agent_terminal_is_accepted("child").await.unwrap());
        let child = db.get_conversation("child").await.unwrap();
        assert!(matches!(child.state, ConvState::Failed { .. }));
    }

    #[tokio::test]
    async fn native_child_admission_rejects_legacy_reserved_checkout() {
        let db = Database::open_in_memory().await.unwrap();
        let scope = atomic_parent(&db).await;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("checkout");
        std::fs::create_dir(&target).unwrap();
        sqlx::query("INSERT INTO conversation_creation_jobs (id, conversation_id, status, stage, intent_json, accepted_at, created_at, updated_at) VALUES ('legacy', 'parent', 'accepted', 'validate_intent', '{}', 't', 't', 't')")
            .execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO conversation_creation_resource_reservations (id, job_id, generation, repository_identity, resource_identity, status, created_at, updated_at) VALUES ('legacy-res', 'legacy', 1, '/tmp', ?1, 'cleanup_required', 't', 't')")
            .bind(target.to_str().unwrap()).execute(db.pool()).await.unwrap();
        let mut admission = atomic_batch("blocked", scope);
        admission.children[0].environment =
            phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                working_dir: target,
            };
        assert!(db
            .admit_sub_agent_batch_atomically(&admission)
            .await
            .established()
            .unwrap()
            .is_err());
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM conversations WHERE id = 'child'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(count, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_child_admission_allows_unrelated_damaged_legacy_reservation() {
        for dangling in [false, true] {
            let db = Database::open_in_memory().await.unwrap();
            let scope = atomic_parent(&db).await;
            let root = tempfile::tempdir().unwrap();
            let target = root.path().join("checkout");
            let unrelated = root.path().join("unrelated");
            std::fs::create_dir(&unrelated).unwrap();
            if dangling {
                std::os::unix::fs::symlink(root.path().join("missing"), &target).unwrap();
            } else {
                std::fs::write(&target, b"evidence").unwrap();
            }
            sqlx::query("INSERT INTO conversation_creation_jobs (id, conversation_id, status, stage, intent_json, accepted_at, created_at, updated_at) VALUES ('legacy', 'parent', 'accepted', 'validate_intent', '{}', 't', 't', 't')")
                .execute(db.pool()).await.unwrap();
            sqlx::query("INSERT INTO conversation_creation_resource_reservations (id, job_id, generation, repository_identity, resource_identity, status, created_at, updated_at) VALUES ('legacy-res', 'legacy', 1, '/tmp', ?1, 'cleanup_required', 't', 't')")
                .bind(target.to_str().unwrap()).execute(db.pool()).await.unwrap();
            let mut admission = atomic_batch("unrelated", scope);
            admission.children[0].environment =
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: unrelated,
                };
            db.admit_sub_agent_batch_atomically(&admission)
                .await
                .established()
                .unwrap()
                .unwrap();
            assert!(std::fs::symlink_metadata(&target).is_ok());
            let status: String = sqlx::query_scalar("SELECT status FROM conversation_creation_resource_reservations WHERE id = 'legacy-res'")
                .fetch_one(db.pool()).await.unwrap();
            assert_eq!(status, "cleanup_required");
        }
    }

    #[tokio::test]
    async fn native_child_admission_rejects_product_reserved_checkout() {
        use crate::product_creation::{
            ProductCreationIntent, ProductCreationOrigin, ProductCreationWorkspace,
        };
        let db = Database::open_in_memory().await.unwrap();
        let scope = atomic_parent(&db).await;
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("checkout");
        std::fs::create_dir(&target).unwrap();
        let intent = ProductCreationIntent {
            access_plan: None,
            origin: ProductCreationOrigin::UserApi,
            cwd: "/tmp".into(),
            objective: "owner".into(),
            model: Some("gpt-5".into()),
            effort: None,
            images: vec![],
            llm_language: phoenix_core::llm_language::LlmLanguage::PhoenixNative,
            workspace: ProductCreationWorkspace::default(),
        };
        db.accept_product_creation("owner", &intent).await.unwrap();
        let now = phoenix_time::utc_now();
        let claimed = db
            .claim_product_creation(
                "owner",
                "worker",
                "token",
                now,
                chrono::Duration::minutes(1),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(db
            .reserve_product_creation_resource(
                "reservation",
                "owner",
                &claimed.claim,
                "/tmp",
                target.to_str().unwrap(),
                now
            )
            .await
            .unwrap());
        let mut admission = atomic_batch("blocked", scope);
        admission.children[0].environment =
            phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                working_dir: target,
            };
        assert!(db
            .admit_sub_agent_batch_atomically(&admission)
            .await
            .established()
            .unwrap()
            .is_err());
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM conversations WHERE id = 'child'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn batch_admission_is_atomic_and_exactly_idempotent() {
        let db = Database::open_in_memory().await.unwrap();
        parent_with_children(&db, "parent", &["child-a", "child-b"]).await;
        let admission = batch(
            "batch",
            "parent",
            true,
            &[
                ("child-a", SubAgentExecutionAuthority::ReadOnly),
                ("child-b", SubAgentExecutionAuthority::WriteCapable),
            ],
        );
        assert_eq!(
            db.admit_sub_agent_batch(&admission).await.unwrap(),
            SubAgentBatchAdmissionOutcome::Admitted
        );
        assert_eq!(
            db.admit_sub_agent_batch(&admission).await.unwrap(),
            SubAgentBatchAdmissionOutcome::Replayed
        );
        let mut conflict = admission.clone();
        conflict.runs.reverse();
        assert!(matches!(
            db.admit_sub_agent_batch(&conflict).await,
            Err(DbError::SubAgentLifecycleConflict(_))
        ));

        let invalid = batch(
            "invalid",
            "parent",
            true,
            &[
                ("child-a", SubAgentExecutionAuthority::ReadOnly),
                ("missing", SubAgentExecutionAuthority::ReadOnly),
            ],
        );
        assert!(db.admit_sub_agent_batch(&invalid).await.is_err());
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs WHERE batch_id = 'invalid'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(rows, 0);
    }

    #[tokio::test]
    async fn concurrent_unqualified_work_admission_has_one_winner() {
        let (_dir, first, second) = open_pair("unqualified-work.sqlite").await;
        parent_with_children(&first, "parent", &["child-a", "child-b"]).await;
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let a = batch(
            "batch-a",
            "parent",
            false,
            &[("child-a", SubAgentExecutionAuthority::WriteCapable)],
        );
        let b = batch(
            "batch-b",
            "parent",
            false,
            &[("child-b", SubAgentExecutionAuthority::WriteCapable)],
        );
        let barrier_a = barrier.clone();
        let first_task = tokio::spawn(async move {
            barrier_a.wait().await;
            first.admit_sub_agent_batch(&a).await
        });
        let second_task = tokio::spawn(async move {
            barrier.wait().await;
            second.admit_sub_agent_batch(&b).await
        });
        let outcomes = [first_task.await.unwrap(), second_task.await.unwrap()];
        assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
    }

    #[tokio::test]
    async fn qualified_parent_admits_multiple_work_runs() {
        let db = Database::open_in_memory().await.unwrap();
        parent_with_children(&db, "parent", &["child-a", "child-b"]).await;
        let admission = batch(
            "batch",
            "parent",
            true,
            &[
                ("child-a", SubAgentExecutionAuthority::WriteCapable),
                ("child-b", SubAgentExecutionAuthority::WriteCapable),
            ],
        );
        assert_eq!(
            db.admit_sub_agent_batch(&admission).await.unwrap(),
            SubAgentBatchAdmissionOutcome::Admitted
        );
    }

    #[tokio::test]
    async fn claim_and_cancel_choose_one_atomic_winner() {
        let (_dir, first, second) = open_pair("claim-cancel.sqlite").await;
        parent_with_children(&first, "parent", &["child"]).await;
        first
            .admit_sub_agent_batch(&batch(
                "batch",
                "parent",
                false,
                &[("child", SubAgentExecutionAuthority::WriteCapable)],
            ))
            .await
            .unwrap();
        let at = phoenix_time::utc_now();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let claim_barrier = barrier.clone();
        let claim = tokio::spawn(async move {
            claim_barrier.wait().await;
            first.claim_sub_agent_initial_dispatch("child", at).await
        });
        let cancel = tokio::spawn(async move {
            barrier.wait().await;
            second
                .request_sub_agent_cancellation("child", SubAgentTerminalCause::Cancelled, at)
                .await
        });
        let SubAgentInitialDispatchAuthority::Established(claim) = claim.await.unwrap() else {
            panic!("claim must classify");
        };
        let cancel = cancel.await.unwrap().unwrap();
        assert!(matches!(
            (claim.outcome, cancel),
            (
                SubAgentInitialDispatchOutcome::Claimed,
                SubAgentCancellationOutcome::DeliverToRuntime(SubAgentTerminalCause::Cancelled)
            ) | (
                SubAgentInitialDispatchOutcome::AlreadyTerminal
                    | SubAgentInitialDispatchOutcome::CancelledBeforeDispatch,
                SubAgentCancellationOutcome::CancelledBeforeDispatch
            )
        ));
    }

    #[tokio::test]
    async fn backstop_terminal_projection_classifies_commit_acknowledgement_loss() {
        use crate::workflow::LocalAuthorityResult;
        for cut in [
            TerminalEvidenceTransactionCut::BeforeCommit,
            TerminalEvidenceTransactionCut::AfterCommit,
            TerminalEvidenceTransactionCut::AfterCommitLookupUnavailable,
        ] {
            let db = Database::open_in_memory().await.unwrap();
            parent_with_children(&db, "parent", &["child"]).await;
            db.admit_sub_agent_batch(&batch(
                "batch",
                "parent",
                false,
                &[("child", SubAgentExecutionAuthority::ReadOnly)],
            ))
            .await
            .unwrap();
            let at = phoenix_time::utc_now();
            let state = ConvState::Failed {
                error: "backstop cancelled".into(),
                error_kind: ErrorKind::Cancelled,
            };
            let result = db
                .establish_child_terminal_projection(
                    "child",
                    &state,
                    at,
                    SubAgentTerminalCause::Cancelled,
                    at,
                    ExistingChildTerminal::ReturnAuthenticOutcome,
                    None,
                    cut,
                )
                .await;
            match cut {
                TerminalEvidenceTransactionCut::BeforeCommit => {
                    assert!(result.established().unwrap().is_err());
                }
                TerminalEvidenceTransactionCut::AfterCommit => {
                    assert!(result.established().unwrap().is_ok());
                }
                TerminalEvidenceTransactionCut::AfterCommitLookupUnavailable => assert!(matches!(
                    result,
                    LocalAuthorityResult::DurableFactUnclassified
                )),
                TerminalEvidenceTransactionCut::None => unreachable!(),
            }
            let terminal = db.owed_sub_agent_terminals("parent").await.unwrap();
            assert_eq!(
                terminal.len(),
                usize::from(cut != TerminalEvidenceTransactionCut::BeforeCommit)
            );
        }
    }

    async fn submitted_child(tool: &str, input: serde_json::Value) -> Database {
        let db = Database::open_in_memory().await.unwrap();
        parent_with_children(&db, "parent", &["child"]).await;
        db.admit_sub_agent_batch(&batch(
            "batch",
            "parent",
            false,
            &[("child", SubAgentExecutionAuthority::ReadOnly)],
        ))
        .await
        .unwrap();
        db.add_message(
            "submission",
            "child",
            &MessageContent::agent(vec![
                phoenix_core::domain::llm_types::ContentBlock::tool_use("call", tool, input),
            ]),
            None,
            None,
        )
        .await
        .unwrap();
        db
    }

    #[tokio::test]
    async fn durable_budget_exhaustion_distinguishes_progress_from_the_legacy_sentinel() {
        use phoenix_core::domain::sm_state::SubAgentOutcome;

        let historical_message = "Sub-agent exceeded turn limit with no terminal output";
        for (cause, db_cause, submitted_report, restored_report) in [
            (
                SubAgentTerminalCause::TurnLimit,
                "turn_limit",
                Some(historical_message),
                None,
            ),
            (
                SubAgentTerminalCause::BudgetExhausted,
                "budget_exhausted",
                Some(historical_message),
                Some(historical_message),
            ),
            (
                SubAgentTerminalCause::BudgetExhausted,
                "budget_exhausted",
                None,
                None,
            ),
        ] {
            let db = if let Some(report) = submitted_report {
                submitted_child("submit_partial", serde_json::json!({"report": report})).await
            } else {
                submitted_child("think", serde_json::json!({})).await
            };
            let state = ConvState::Failed {
                error: submitted_report.unwrap_or_default().into(),
                error_kind: ErrorKind::TurnLimitExhausted,
            };
            let at = phoenix_time::utc_now();
            let receipt = db
                .record_sub_agent_terminal_with_receipt("child", &state, at, cause, at, &|| 9)
                .await
                .established()
                .unwrap()
                .unwrap();
            assert_eq!(
                receipt.map(|message| message.content),
                submitted_report.map(|_| {
                    MessageContent::tool("call", "Sub-agent progress report recorded.", false)
                })
            );
            let persisted_cause: String = sqlx::query_scalar(
                "SELECT terminal_cause FROM sub_agent_runs WHERE run_id = 'child'",
            )
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(persisted_cause, db_cause);
            assert_eq!(
                db.sub_agent_terminal_outcome_for_run("child")
                    .await
                    .unwrap(),
                Some(SubAgentOutcome::BudgetExhausted {
                    report: restored_report.map(str::to_string),
                })
            );
        }
    }

    fn submissions() -> [(
        &'static str,
        serde_json::Value,
        ConvState,
        SubAgentTerminalCause,
        &'static str,
    ); 2] {
        [
            (
                "submit_result",
                serde_json::json!({"result": "done"}),
                ConvState::Completed {
                    result: "done".into(),
                },
                SubAgentTerminalCause::SubmitResult,
                "Sub-agent result recorded.",
            ),
            (
                "submit_error",
                serde_json::json!({"error": "stuck"}),
                ConvState::Failed {
                    error: "stuck".into(),
                    error_kind: ErrorKind::SubAgentError,
                },
                SubAgentTerminalCause::SubmitError,
                "Sub-agent error report recorded.",
            ),
        ]
    }

    #[tokio::test]
    async fn accepting_a_submission_answers_its_call() {
        for (tool, input, state, cause, text) in submissions() {
            let db = submitted_child(tool, input).await;
            let at = phoenix_time::utc_now();
            let receipt = db
                .record_sub_agent_terminal_with_receipt("child", &state, at, cause, at, &|| 9)
                .await
                .established()
                .unwrap()
                .unwrap()
                .unwrap();
            let rows = db.get_messages("child").await.unwrap();
            assert_eq!(rows.len(), 2, "{tool}");
            assert_eq!(rows[1].message_id, receipt.message_id);
            assert_eq!(
                rows[1].message_id,
                phoenix_core::domain::tool_result_identity::tool_result_message_id(
                    "submission",
                    "call"
                )
            );
            assert_eq!(rows[1].sequence_id, 9);
            let MessageContent::Tool(result) = &rows[1].content else {
                panic!("{tool} has no receipt");
            };
            assert_eq!(
                (
                    result.tool_use_id.as_str(),
                    result.content(),
                    result.is_error
                ),
                ("call", text, false)
            );
            assert_eq!(db.get_conversation("child").await.unwrap().state, state);

            let replayed = db
                .record_sub_agent_terminal_with_receipt("child", &state, at, cause, at, &|| 10)
                .await
                .established()
                .unwrap()
                .unwrap();
            assert!(replayed.is_none(), "{tool}");
            db.reset_all_to_idle().await.unwrap();
            assert_eq!(db.get_messages("child").await.unwrap().len(), 2, "{tool}");
        }
    }

    #[tokio::test]
    async fn a_newest_round_repair_answers_an_accepted_submission_with_its_receipt() {
        use phoenix_core::domain::llm_types::ContentBlock;
        for (tool, input, state, cause, text) in submissions() {
            let db = submitted_child("bash", serde_json::json!({})).await;
            for (id, content) in [
                ("result", MessageContent::tool("call", "ran", false)),
                (
                    "final",
                    MessageContent::agent(vec![ContentBlock::tool_use("submit", tool, input)]),
                ),
            ] {
                db.add_message(id, "child", &content, None, None)
                    .await
                    .unwrap();
            }
            db.record_full_orphan_repair_pass(phoenix_time::utc_now())
                .await
                .unwrap();
            let at = phoenix_time::utc_now();
            db.establish_child_terminal_projection(
                "child",
                &state,
                at,
                cause,
                at,
                ExistingChildTerminal::RequireExactProjection,
                None,
                TerminalEvidenceTransactionCut::None,
            )
            .await
            .established()
            .unwrap()
            .unwrap();
            assert_eq!(db.get_messages("child").await.unwrap().len(), 3, "{tool}");

            for _ in 0..2 {
                db.reset_all_to_idle().await.unwrap();
                let rows = db.get_messages("child").await.unwrap();
                assert_eq!(rows.len(), 4, "{tool}");
                let MessageContent::Tool(result) = &rows[3].content else {
                    panic!("{tool} was not answered");
                };
                assert_eq!(
                    (
                        rows[3].message_id.as_str(),
                        result.tool_use_id.as_str(),
                        result.content(),
                        result.is_error
                    ),
                    (
                        phoenix_core::domain::tool_result_identity::tool_result_message_id(
                            "final", "submit"
                        )
                        .as_str(),
                        "submit",
                        text,
                        false
                    )
                );
                assert_eq!(db.get_conversation("child").await.unwrap().state, state);
            }
        }
    }

    #[tokio::test]
    async fn the_receipt_commits_with_the_terminal_or_not_at_all() {
        for (tool, input, state, cause, _) in submissions() {
            for cut in [
                TerminalEvidenceTransactionCut::BeforeCommit,
                TerminalEvidenceTransactionCut::AfterCommit,
                TerminalEvidenceTransactionCut::AfterCommitLookupUnavailable,
            ] {
                let db = submitted_child(tool, input.clone()).await;
                let at = phoenix_time::utc_now();
                let _ = db
                    .establish_child_terminal_projection(
                        "child",
                        &state,
                        at,
                        cause,
                        at,
                        ExistingChildTerminal::RequireExactProjection,
                        Some(&|| 9),
                        cut,
                    )
                    .await;
                let committed = cut != TerminalEvidenceTransactionCut::BeforeCommit;
                let rows = db.get_messages("child").await.unwrap();
                assert_eq!(rows.len(), 1 + usize::from(committed), "{tool} {cut:?}");
                assert_eq!(
                    db.get_conversation("child").await.unwrap().state == state,
                    committed,
                    "{tool} {cut:?}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_receipt_does_not_depend_on_the_clock_and_allocates_only_when_written() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let allocations = AtomicUsize::new(0);
        let allocate = || {
            allocations.fetch_add(1, Ordering::SeqCst);
            9
        };
        let [(tool, input, state, cause, _), _] = submissions();
        let db = submitted_child(tool, input.clone()).await;
        let before_submission = phoenix_time::utc_now() - chrono::Duration::hours(1);
        for expected in [1, 0] {
            let receipt = db
                .record_sub_agent_terminal_with_receipt(
                    "child",
                    &state,
                    before_submission,
                    cause,
                    before_submission,
                    &allocate,
                )
                .await
                .established()
                .unwrap()
                .unwrap();
            assert_eq!(usize::from(receipt.is_some()), expected);
            assert_eq!(allocations.load(Ordering::SeqCst), 1);
        }
        let db = submitted_child(tool, input).await;
        let receipt = db
            .record_sub_agent_terminal_with_receipt(
                "child",
                &state,
                before_submission,
                SubAgentTerminalCause::ImplicitCompletion,
                before_submission,
                &allocate,
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(receipt.is_none());
        assert_eq!(allocations.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn only_the_accepted_submission_is_answered() {
        let done = ConvState::Completed {
            result: "done".into(),
        };
        for (tool, input, state, cause) in [
            (
                "submit_result",
                serde_json::json!({"result": "other"}),
                done.clone(),
                SubAgentTerminalCause::SubmitResult,
            ),
            (
                "submit_result",
                serde_json::json!({"result": "done"}),
                done.clone(),
                SubAgentTerminalCause::ImplicitCompletion,
            ),
            (
                "bash",
                serde_json::json!({"command": "true"}),
                done.clone(),
                SubAgentTerminalCause::SubmitResult,
            ),
            (
                "submit_result",
                serde_json::json!({"result": "done"}),
                ConvState::Failed {
                    error: "cancelled".into(),
                    error_kind: ErrorKind::Cancelled,
                },
                SubAgentTerminalCause::Cancelled,
            ),
        ] {
            let db = submitted_child(tool, input).await;
            let at = phoenix_time::utc_now();
            let receipt = db
                .record_sub_agent_terminal_with_receipt("child", &state, at, cause, at, &|| 9)
                .await
                .established()
                .unwrap()
                .unwrap();
            assert!(receipt.is_none(), "{tool} {cause:?}");
            assert_eq!(db.get_messages("child").await.unwrap().len(), 1);
            assert_eq!(db.get_conversation("child").await.unwrap().state, state);
        }
        let db = submitted_child("submit_result", serde_json::json!({"result": "done"})).await;
        let at = phoenix_time::utc_now();
        db.add_message(
            "answer",
            "child",
            &MessageContent::tool("call", "earlier", false),
            None,
            None,
        )
        .await
        .unwrap();
        let receipt = db
            .record_sub_agent_terminal_with_receipt(
                "child",
                &done,
                at,
                SubAgentTerminalCause::SubmitResult,
                at,
                &|| 9,
            )
            .await
            .established()
            .unwrap()
            .unwrap();
        assert!(receipt.is_none());
        assert_eq!(db.get_messages("child").await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn cancellation_backstop_preserves_authentic_terminal_outcomes() {
        use phoenix_core::domain::sm_state::SubAgentOutcome;
        for (state, cause, expected) in [
            (
                ConvState::Completed {
                    result: "authentic success".into(),
                },
                SubAgentTerminalCause::SubmitResult,
                SubAgentOutcome::Success {
                    result: "authentic success".into(),
                },
            ),
            (
                ConvState::Completed {
                    result: "authentic implicit".into(),
                },
                SubAgentTerminalCause::ImplicitCompletion,
                SubAgentOutcome::ImplicitCompletion {
                    result: "authentic implicit".into(),
                },
            ),
            (
                ConvState::Failed {
                    error: "cooperative cancellation".into(),
                    error_kind: ErrorKind::Cancelled,
                },
                SubAgentTerminalCause::Cancelled,
                SubAgentOutcome::Failure {
                    error: "cooperative cancellation".into(),
                    error_kind: ErrorKind::Cancelled,
                },
            ),
            (
                ConvState::Failed {
                    error: "actual timeout".into(),
                    error_kind: ErrorKind::TimedOut,
                },
                SubAgentTerminalCause::TimedOut,
                SubAgentOutcome::TimedOut,
            ),
        ] {
            let db = Database::open_in_memory().await.unwrap();
            parent_with_children(&db, "parent", &["child"]).await;
            db.admit_sub_agent_batch(&batch(
                "batch",
                "parent",
                false,
                &[("child", SubAgentExecutionAuthority::ReadOnly)],
            ))
            .await
            .unwrap();
            let at = phoenix_time::utc_now();
            db.update_child_state_and_record_sub_agent_terminal("child", &state, at, cause, at)
                .await
                .established()
                .unwrap()
                .unwrap();
            let outcome = db
                .terminalize_sub_agent_cancellation_backstop(
                    "child",
                    SubAgentTerminalCause::Cancelled,
                    at + chrono::Duration::seconds(6),
                )
                .await
                .established()
                .unwrap()
                .unwrap();
            assert_eq!(outcome, expected);
            assert_eq!(db.get_conversation("child").await.unwrap().state, state);
            let stored: (String, i64, Option<i64>) = sqlx::query_as("SELECT terminal_cause, terminal_at_unix_micros, parent_accepted_at_unix_micros FROM sub_agent_runs WHERE child_conversation_id = 'child'")
                .fetch_one(db.pool()).await.unwrap();
            assert_eq!(
                stored,
                (cause.as_db_str().into(), at.timestamp_micros(), None)
            );
        }
    }

    #[tokio::test]
    async fn joint_terminal_writer_accepts_exact_replay_and_rejects_conflicting_projection() {
        for (suffix, cause, error_kind) in [
            (
                "timeout",
                SubAgentTerminalCause::TimedOut,
                ErrorKind::TimedOut,
            ),
            (
                "cancel",
                SubAgentTerminalCause::Cancelled,
                ErrorKind::Cancelled,
            ),
        ] {
            let db = Database::open_in_memory().await.unwrap();
            let child = format!("child-{suffix}");
            parent_with_children(&db, "parent", &[&child]).await;
            db.admit_sub_agent_batch(&batch(
                "batch",
                "parent",
                false,
                &[(&child, SubAgentExecutionAuthority::ReadOnly)],
            ))
            .await
            .unwrap();
            let terminal_at = phoenix_time::utc_now();
            let backstop = ConvState::Failed {
                error: "Sub-agent did not report within the cancellation deadline".to_string(),
                error_kind,
            };
            let first = db
                .update_child_state_and_record_sub_agent_terminal(
                    &child,
                    &backstop,
                    terminal_at,
                    cause,
                    terminal_at,
                )
                .await;
            assert!(
                matches!(
                    first,
                    crate::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(()))
                ),
                "first terminal write failed: {first:?}"
            );

            let replay = db
                .update_child_state_and_record_sub_agent_terminal(
                    &child,
                    &backstop,
                    terminal_at + chrono::Duration::seconds(1),
                    cause,
                    terminal_at + chrono::Duration::seconds(1),
                )
                .await;
            assert!(matches!(
                replay,
                crate::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(()))
            ));

            let conflicting = db
                .update_child_state_and_record_sub_agent_terminal(
                    &child,
                    &ConvState::Completed {
                        result: "late completion".to_string(),
                    },
                    terminal_at + chrono::Duration::seconds(2),
                    SubAgentTerminalCause::SubmitResult,
                    terminal_at + chrono::Duration::seconds(2),
                )
                .await;
            assert!(matches!(
                conflicting,
                crate::workflow::LocalAuthorityResult::DurableFactEstablished(Err(_))
            ));

            assert_eq!(db.get_conversation(&child).await.unwrap().state, backstop);
            let stored: (String, i64, Option<i64>) = sqlx::query_as(
                "SELECT terminal_cause, terminal_at_unix_micros, parent_accepted_at_unix_micros
                 FROM sub_agent_runs WHERE child_conversation_id = ?1",
            )
            .bind(&child)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(stored.0, cause.as_db_str());
            assert_eq!(stored.1, terminal_at.timestamp_micros());
            assert_eq!(stored.2, None);
        }
    }

    #[tokio::test]
    async fn terminal_acceptance_is_monotonic_and_owed_until_accepted() {
        let db = Database::open_in_memory().await.unwrap();
        parent_with_children(&db, "parent", &["child"]).await;
        db.admit_sub_agent_batch(&batch(
            "batch",
            "parent",
            false,
            &[("child", SubAgentExecutionAuthority::ReadOnly)],
        ))
        .await
        .unwrap();
        let terminal_at = phoenix_time::utc_now();
        assert!(db
            .accept_sub_agent_terminal("child", terminal_at)
            .await
            .is_err());
        assert_eq!(
            db.record_sub_agent_terminal(
                "child",
                SubAgentTerminalCause::SubmitResult,
                terminal_at,
            )
            .await
            .unwrap(),
            SubAgentTerminalOutcome::Recorded
        );
        assert_eq!(
            db.owed_sub_agent_terminals("parent").await.unwrap().len(),
            1
        );
        assert_eq!(
            db.record_sub_agent_terminal(
                "child",
                SubAgentTerminalCause::SubmitResult,
                terminal_at,
            )
            .await
            .unwrap(),
            SubAgentTerminalOutcome::Replayed
        );
        assert!(db
            .record_sub_agent_terminal("child", SubAgentTerminalCause::TimedOut, terminal_at)
            .await
            .is_err());
        let accepted_at = phoenix_time::utc_now();
        assert_eq!(
            db.accept_sub_agent_terminal("child", accepted_at)
                .await
                .unwrap(),
            SubAgentParentAcceptanceOutcome::Accepted
        );
        assert_eq!(
            db.accept_sub_agent_terminal("child", accepted_at + chrono::Duration::seconds(1))
                .await
                .unwrap(),
            SubAgentParentAcceptanceOutcome::Replayed
        );
        let stored: (i64, i64) = sqlx::query_as(
            "SELECT terminal_at_unix_micros, parent_accepted_at_unix_micros
             FROM sub_agent_runs WHERE child_conversation_id = 'child'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            stored,
            (
                terminal_at.timestamp_micros(),
                accepted_at.timestamp_micros()
            )
        );
        assert!(db
            .owed_sub_agent_terminals("parent")
            .await
            .unwrap()
            .is_empty());
    }
}
