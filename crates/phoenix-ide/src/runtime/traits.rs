//! Trait abstractions for runtime I/O
//!
//! These traits enable testing the executor with mock implementations.

use crate::db::{ConvMode, Message, MessageContent, UsageData};
use crate::state_machine::ConvState;
use crate::tools::ToolOutput;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use phoenix_core::domain::db_schema::FinalizedToolResult;
use phoenix_db::SubAgentTerminalCause;
use phoenix_llm::{LlmError, LlmRequest, LlmResponse};
use serde_json::Value;

mod named_observations;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveDirectTurn {
    pub turn_id: phoenix_workflow::TurnAuthorityId,
    pub generation: u64,
}

impl ActiveDirectTurn {
    pub(crate) fn stop_occurrence(&self) -> String {
        format!("{}:{}", self.turn_id.0, self.generation)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeStopOccurrence {
    Direct(ActiveDirectTurn),
    Resident(uuid::Uuid),
}

impl RuntimeStopOccurrence {
    pub(crate) fn wire_value(&self) -> String {
        match self {
            Self::Direct(turn) => turn.stop_occurrence(),
            Self::Resident(id) => format!("runtime:{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedActiveDirectTurn {
    Unmaterialized {
        active: ActiveDirectTurn,
    },
    Materialized {
        active: ActiveDirectTurn,
        canonical_message_id: String,
    },
}

impl LoadedActiveDirectTurn {
    pub const fn active(&self) -> &ActiveDirectTurn {
        match self {
            Self::Unmaterialized { active } | Self::Materialized { active, .. } => active,
        }
    }

    pub fn into_active(self) -> ActiveDirectTurn {
        match self {
            Self::Unmaterialized { active } | Self::Materialized { active, .. } => active,
        }
    }
}

#[derive(Debug, Clone)]
pub enum AuthoritativeUserMessageMaterialization {
    Materialized {
        message: Box<Message>,
        active: ActiveDirectTurn,
    },
    ClassifiedCommitted {
        message: Box<Message>,
        active: ActiveDirectTurn,
    },
    ExactReplay,
    NotCommitted,
    StaleAuthority,
    CommandRejected,
    DurableFactUnclassified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveDirectTurnTerminal {
    Completed,
    Cancelled,
    CancelledWithSource {
        source: phoenix_workflow::CancellationSource,
    },
    Failed {
        reason: String,
    },
}

impl ActiveDirectTurnTerminal {
    pub(crate) const fn variant_name(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Cancelled | Self::CancelledWithSource { .. } => "cancelled",
            Self::Failed { .. } => "failed",
        }
    }
}

pub(crate) enum SelfGoalRoundCommit {
    StateProjected(Box<phoenix_db::conversation_goals::round::CommittedGoalRound>),
    Terminal(phoenix_db::conversation_goals::round::CommittedGoalTerminalRound),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveDirectTurnSettlement {
    pub turn: ActiveDirectTurn,
    pub conversation_id: String,
    pub terminal: ActiveDirectTurnTerminal,
    pub state: ConvState,
    pub state_updated_at: DateTime<Utc>,
    pub execution_occurrence_message_id: Option<String>,
}

/// Everything one question settlement commits together.
#[derive(Clone, Debug)]
pub struct QuestionSettlementWrite {
    pub message: Message,
    pub ask: phoenix_core::domain::db_schema::AskReference,
    pub outcome: phoenix_core::domain::db_schema::QuestionOutcome,
    pub state: ConvState,
    pub state_updated_at: DateTime<Utc>,
    pub replay_update: Option<phoenix_core::domain::provider_replay::ProviderReplayUpdate>,
    /// The direct turn this settlement ends, if any.
    pub terminal: Option<(ActiveDirectTurn, ActiveDirectTurnTerminal)>,
}

#[derive(Clone, Debug)]
pub struct ContinuationDirectTurnSettlement {
    pub turn: ActiveDirectTurn,
    pub terminal: ActiveDirectTurnTerminal,
    pub operation_id: String,
    pub message: Message,
    pub state: ConvState,
    pub state_updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub struct ContinuationStartRecoverySettlement {
    pub turn: Option<ActiveDirectTurn>,
    pub terminal: Option<ActiveDirectTurnTerminal>,
    pub operation_id: String,
    pub message: Message,
    pub state: ConvState,
    pub state_updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct AuthoritativeUserMessageAdoptionInput {
    pub authority: phoenix_core::domain::sm_event::DirectTurnAttemptAuthority,
    pub payload: phoenix_core::domain::sm_event::PreparedDirectTurnPayload,
    pub sequence_id: i64,
    pub created_at: phoenix_workflow::Timestamp,
    pub accepted_state: ConvState,
    pub state_updated_at: DateTime<Utc>,
    pub now: phoenix_workflow::Timestamp,
}

/// Storage for conversation messages
#[async_trait]
pub trait MessageStore: Send + Sync {
    async fn append_coordinator_tracking_observation(
        &self,
        source: &str,
        sequence_id: i64,
        now_us: i64,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<Option<Message>, String>>;

    async fn coordinator_authority(
        &self,
    ) -> Result<phoenix_core::domain::coordinator_authority::CoordinatorAuthority, String>;

    /// Current Authority for an ordinary conversation under an active Coordinator watch.
    /// `None` means no delegated grants apply to that conversation.
    async fn delegated_coordinator_authority(
        &self,
        _conversation_id: &str,
    ) -> Result<Option<phoenix_core::domain::coordinator_authority::CoordinatorAuthority>, String>
    {
        Ok(None)
    }

    async fn save_continuation_handoff_candidate(
        &self,
        candidate: &crate::db::ContinuationHandoffCandidate,
    ) -> Result<(), String>;

    async fn read_message_continuation_opening(
        &self,
        message_id: &str,
    ) -> Result<Option<crate::db::ContinuationOpeningRead>, String>;

    async fn get_work_scope_legacy_conversation_id(
        &self,
        _work_scope_id: &phoenix_core::work_scope::WorkScopeId,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }

    async fn coordinator_home_scope(
        &self,
    ) -> Result<Option<crate::work_scope::WorkScopeEnvironmentRecord>, String> {
        Ok(None)
    }

    async fn has_pending_continuation_opening(&self, conv_id: &str) -> Result<bool, String>;

    async fn accepted_continuation_handoff_message_id(
        &self,
        conv_id: &str,
    ) -> Result<Option<String>, String>;

    /// Add a message to the conversation
    ///
    /// `message_id` is the canonical identifier for this message. For user messages,
    /// this is client-generated (enabling idempotent retries). For agent/tool messages,
    /// this is server-generated.
    #[allow(dead_code)]
    async fn add_message(
        &self,
        message_id: &str,
        conv_id: &str,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
    ) -> Result<Message, String>;

    /// Add a message with a pre-allocated `sequence_id`.
    ///
    /// Used by code paths that also broadcast the message over SSE: the
    /// seq is taken from `SseBroadcaster::next_seq()` before this call, so
    /// the message's own seq is strictly greater than any ephemeral event
    /// (token, `state_change`, error) broadcast earlier on the same
    /// conversation. This is what enforces `PersistBeforeBroadcast`
    /// (`specs/sse_wire/sse_wire.allium`) at the sequence-allocation level
    /// and prevents the "message seq < client `lastSequenceId` → dropped by
    /// `applyIfNewer`" failure from task 02679.
    ///
    /// Callers that do NOT broadcast (e.g. sub-agent bootstrap user
    /// message, crash-recovery system marker) may still use
    /// [`MessageStore::add_message`]; their seq allocation race is benign
    /// because no client ever sees a stale seq for them.
    async fn add_message_with_seq(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
    ) -> Result<Message, String>;

    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_and_origin(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        origin: &phoenix_core::domain::db_schema::InputOrigin,
    ) -> Result<Message, String>;

    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_and_terminal_obligation(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        settlement: &ActiveDirectTurnSettlement,
        hosted_discovered_tools: &[String],
    ) -> TerminalEvidenceEstablishment;

    /// Like `add_message_with_seq`, but writes a caller-supplied
    /// `created_at` instead of `phoenix_time::utc_now()`. Used by `persist_checkpoint`
    /// to align the durable DB row's timestamp with the eager-broadcast
    /// `AssistantMessage` timestamp atomically (single INSERT), so there
    /// is no window where a concurrent reconnect's init read could see
    /// a transient `phoenix_time::utc_now()` value before the alignment write lands.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_at(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Message, String>;

    async fn terminalize_sub_agent_cancellation_backstop(
        &self,
        child_conversation_id: &str,
        cause: phoenix_db::SubAgentTerminalCause,
        terminal_at: chrono::DateTime<chrono::Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<
        Result<crate::state_machine::state::SubAgentOutcome, String>,
    >;

    async fn persist_sub_agent_summary_and_accept(
        &self,
        message: &Message,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        child_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<(), String>>;

    async fn sub_agent_continuation_origin(
        &self,
        _run_id: &str,
    ) -> Result<Option<phoenix_db::SubAgentContinuationOrigin>, String> {
        Ok(None)
    }

    async fn accept_held_continued_child_result(
        &self,
        _parent_id: &str,
        _state: &ConvState,
        _state_updated_at: DateTime<Utc>,
        _run_id: &str,
        _accepted_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<(), String>> {
        phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(Err(
            "continuation receipts are unavailable in this message store".into(),
        ))
    }

    async fn sub_agent_terminal_is_accepted(
        &self,
        _child_conversation_id: &str,
    ) -> Result<bool, String> {
        Ok(false)
    }

    /// Get all messages for a conversation
    async fn get_messages(&self, conv_id: &str) -> Result<Vec<Message>, String>;

    /// Load one transactionally consistent, fully hydrated durable prompt
    /// snapshot for a runtime-owned projection.
    async fn load_hydrated_prompt_snapshot(
        &self,
        conv_id: &str,
    ) -> Result<crate::db::HydratedPromptSnapshot, String>;

    /// Load the fully hydrated durable tail after a generation-fenced prompt
    /// position.
    async fn load_hydrated_prompt_tail(
        &self,
        conv_id: &str,
        after: crate::db::GenerationFencedPromptPosition,
    ) -> Result<crate::db::HydratedPromptTail, String>;

    /// Get a single message by ID
    #[allow(dead_code)]
    async fn get_message_by_id(&self, message_id: &str) -> Result<Message, String>;

    /// Returns true if a message with the given `message_id` already exists.
    /// Used by `PersistMessage` to make persistence idempotent across crash
    /// recovery (re-drain after partial steering-queue drain).
    async fn message_exists(&self, message_id: &str) -> Result<bool, String>;

    /// Atomically persist the initial message, complete its creation job, and
    /// commit the dispatchable runtime state under one current claim.
    #[allow(clippy::too_many_arguments)]
    async fn materialize_creation_runtime(
        &self,
        _job_id: &str,
        _claim: &phoenix_core::domain::creation_protocol::CreationClaim,
        _conversation_id: &str,
        _allocate_sequence: &mut (dyn FnMut(i64) -> i64 + Send),
        _content: &MessageContent,
        _display_data: Option<&Value>,
        _usage_data: Option<&UsageData>,
        _message_id: &str,
        _state: &ConvState,
        _state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::CreationRuntimeMaterialization, String> {
        Ok(crate::db::CreationRuntimeMaterialization::ClaimLost)
    }

    /// Atomically complete an async creation job and commit its runtime state.
    async fn settle_creation_runtime(
        &self,
        _job_id: &str,
        _claim: &phoenix_core::domain::creation_protocol::CreationClaim,
        _conversation_id: &str,
        _state: &ConvState,
        _state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::CreationCasOutcome, String> {
        Ok(crate::db::CreationCasOutcome::ClaimLost)
    }

    async fn preflight_authoritative_user_message(
        &self,
        _authority: &phoenix_core::domain::sm_event::DirectTurnAttemptAuthority,
        _payload: &phoenix_core::domain::sm_event::PreparedDirectTurnPayload,
        _now: phoenix_workflow::Timestamp,
    ) -> Result<phoenix_db::workflow::DirectTurnMaterializationEligibility, String> {
        Ok(phoenix_db::workflow::DirectTurnMaterializationEligibility::StaleAuthority)
    }

    async fn materialize_authoritative_user_message(
        &self,
        _input: &AuthoritativeUserMessageAdoptionInput,
    ) -> Result<AuthoritativeUserMessageMaterialization, String> {
        Ok(AuthoritativeUserMessageMaterialization::StaleAuthority)
    }

    async fn load_active_direct_turn(
        &self,
        conversation_id: &str,
    ) -> Result<Option<LoadedActiveDirectTurn>, String>;

    async fn settle_active_direct_turn(
        &self,
        settlement: &ActiveDirectTurnSettlement,
    ) -> Result<(), String>;

    async fn settle_interrupted_direct_turn(
        &self,
        settlement: &ActiveDirectTurnSettlement,
    ) -> Result<(), String> {
        self.settle_active_direct_turn(settlement).await
    }

    async fn settle_question(
        &self,
        write: &QuestionSettlementWrite,
    ) -> phoenix_db::workflow::LocalAuthorityResult<phoenix_db::QuestionSettlementOutcome>;

    async fn persist_active_direct_turn_terminal_obligation(
        &self,
        settlement: &ActiveDirectTurnSettlement,
        response_message_id: Option<&str>,
    ) -> TerminalMutationEstablishment;

    async fn settle_continuation_direct_turn(
        &self,
        settlement: &ContinuationDirectTurnSettlement,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        let _ = settlement;
        Ok(crate::db::ContinuationCommitOutcome::Stale)
    }

    /// Update `display_data` for an existing message
    async fn update_message_display_data(
        &self,
        message_id: &str,
        display_data: &Value,
    ) -> Result<i64, String>;

    /// Update the `content` text inside a tool result message's JSON.
    /// Used to write sub-agent outcomes into the `spawn_agents` tool result before
    /// the LLM is called, so the results appear in the conversation history.
    async fn update_tool_message_content(
        &self,
        message_id: &str,
        content: &str,
    ) -> Result<i64, String>;

    async fn prepare_self_goal_tool(
        &self,
        transcript: &str,
        turn: &ActiveDirectTurn,
        message_id: &str,
        tool_use_id: &str,
        operation: phoenix_core::domain::conversation_goal::SelfGoalOperation,
    ) -> Result<phoenix_core::domain::conversation_goal::PendingSelfGoal, String> {
        let _ = (transcript, turn, message_id, tool_use_id, operation);
        Err("self-goal tools require durable runtime storage".into())
    }

    async fn persist_self_goal_round(
        &self,
        checkpoint: &phoenix_db::conversation_goals::round::GoalRoundCheckpoint<'_>,
        replay: Option<&phoenix_core::domain::provider_replay::ProviderReplayUpdate>,
        settlement: Option<&ActiveDirectTurnSettlement>,
    ) -> Result<SelfGoalRoundCommit, String> {
        let _ = (checkpoint, replay, settlement);
        Err("self-goal checkpoint requires durable runtime storage".into())
    }

    async fn persist_tool_round_and_state(
        &self,
        conv_id: &str,
        assistant: &crate::db::Message,
        tool_results: &[FinalizedToolResult],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<(), String>;

    async fn persist_tool_round_with_terminal_obligation(
        &self,
        conv_id: &str,
        assistant: &crate::db::Message,
        tool_results: &[FinalizedToolResult],
        settlement: &ActiveDirectTurnSettlement,
    ) -> TerminalMutationEstablishment;

    async fn persist_sub_agent_results_with_terminal_obligation(
        &self,
        evidence: &TerminalSubAgentEvidence,
        settlement: &ActiveDirectTurnSettlement,
    ) -> TerminalMutationEstablishment;
}

#[derive(Clone, Debug)]
pub enum TerminalEvidenceEstablishment {
    Established(Box<Message>),
    Retired,
    KnownNotCommitted(String),
    Unclassifiable(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalMutationEstablishment {
    Established { transcript_generation: Option<i64> },
    Retired,
    KnownNotCommitted(String),
    Unclassifiable(String),
}

#[derive(Clone, Debug)]
pub enum TerminalSubAgentEvidence {
    Update {
        conversation_id: String,
        message_id: String,
        content: MessageContent,
        display_data: Value,
    },
    Insert(Message),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PersistedStateSnapshot {
    pub state: ConvState,
    pub state_updated_at: DateTime<Utc>,
}

/// Storage for conversation state
#[async_trait]
pub trait StateStore: Send + Sync {
    async fn uses_supplied_project_checkouts(
        &self,
        _conversation_id: &str,
    ) -> Result<bool, String> {
        Ok(false)
    }

    async fn record_execution_cancel(&self, _conversation_id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn establish_unactivated_sub_agent_membership(
        &self,
        membership: &phoenix_db::UnactivatedSubAgentMembership,
        state_updated_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<ConvState, String>> {
        let result = async {
            let state = membership
                .reconciled_state()
                .map_err(|error| error.to_string())?;
            self.update_state(
                &membership.invocation.parent_conversation_id,
                &state,
                state_updated_at,
            )
            .await?;
            Ok(state)
        }
        .await;
        phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result)
    }

    /// Update the conversation state (full state as JSON). `state_updated_at`
    /// is the runtime's authoritative phase-entry timestamp; persisting it
    /// (rather than a fresh `now()` at the storage layer) keeps the DB row and
    /// the `StateChange` SSE on one value (REQ-WPV-001).
    async fn update_state(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<(), String>;

    async fn update_state_and_record_sub_agent_terminal(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        cause: SubAgentTerminalCause,
        terminal_at: DateTime<Utc>,
        allocate_sequence: phoenix_db::ReceiptSequence<'_>,
    ) -> Result<Option<crate::db::Message>, String>;

    async fn update_state_and_accept_sub_agent(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        child_conversation_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> Result<(), String>;

    /// Get the current conversation state
    #[allow(dead_code)] // API completeness
    async fn get_state(&self, conv_id: &str) -> Result<ConvState, String>;

    async fn get_state_snapshot(&self, conv_id: &str) -> Result<PersistedStateSnapshot, String>;

    async fn begin_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
        message: &crate::db::Message,
        awaiting_state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::ContinuationCommitOutcome, String>;

    async fn recover_continuation_start(
        &self,
        settlement: &ContinuationStartRecoverySettlement,
    ) -> Result<crate::db::ContinuationCommitOutcome, String>;

    async fn commit_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
        message: &crate::db::Message,
        completed_state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::ContinuationCommitOutcome, String>;

    #[allow(dead_code)]
    async fn persist_approved_task_authority(
        &self,
        conv_id: &str,
        approval: &phoenix_core::task_handoff::TaskApprovalHandoffData,
    ) -> Result<(), String>;

    async fn persist_approved_task_authority_and_state(
        &self,
        conv_id: &str,
        approval: &phoenix_core::task_handoff::TaskApprovalHandoffData,
        approval_message: &crate::db::Message,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::LocalAuthorityResult<()>, String>;

    /// The approved task, when `operation_id` is the compaction the user chose
    /// while approving it.
    async fn approved_task_for_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
    ) -> Result<Option<phoenix_core::task_handoff::ApprovedTaskSnapshot>, String>;

    async fn get_approved_task_objective(
        &self,
        conv_id: &str,
    ) -> Result<Option<phoenix_core::task_handoff::ApprovedTaskSnapshot>, String>;

    /// Get the current conversation mode (used by effect handlers that need
    /// worktree path / branch name, since `ConvContext.mode` only carries the
    /// `ModeKind` discriminant, not the concrete paths).
    #[allow(dead_code)]
    async fn get_conversation_mode(&self, conv_id: &str) -> Result<ConvMode, String>;

    /// Update the conversation working directory. Conversation cwd is
    /// immutable post-creation; the only legitimate callers are
    /// recovery/teardown fallbacks (task 13012). The `_recovery_only`
    /// suffix keeps this off the casual-mutation path.
    async fn update_conversation_cwd_recovery_only(
        &self,
        conv_id: &str,
        cwd: &str,
    ) -> Result<(), String>;

    /// Read the conversation's clear watermark for stale tool-result clearing
    /// (specs/stale-tool-results). Returns 0 when nothing has been cleared yet.
    async fn get_clear_watermark(&self, conv_id: &str) -> Result<i64, String>;

    /// Advance the conversation's clear watermark. The write is structurally
    /// monotonic — a value below the persisted watermark is ignored, never
    /// regressing it (specs/stale-tool-results, REQ-STR-007).
    async fn set_clear_watermark(&self, conv_id: &str, watermark: i64) -> Result<(), String>;

    /// The total prompt size of the most recent turn (input + cache-read +
    /// cache-creation tokens), or `None` if the conversation has no turns yet.
    /// The clearing pressure signal (specs/stale-tool-results, REQ-STR-001).
    async fn get_last_turn_prompt_tokens(&self, conv_id: &str) -> Result<Option<i64>, String>;

    #[allow(clippy::too_many_arguments)]
    async fn prepare_tool_availability(
        &self,
        conversation_id: &str,
        route_key: &str,
        anchor_message_id: Option<&str>,
        live_definitions: &[phoenix_llm::ToolDefinition],
        callable_names: &std::collections::BTreeSet<String>,
        visible_messages: &[phoenix_core::domain::tool_availability::ToolPolicyMessage],
        historical_tool_references: &[(String, String)],
        discovery_mode: phoenix_core::domain::tool_discovery::ToolDiscoveryMode,
    ) -> Result<phoenix_core::domain::tool_availability::ToolAvailability, String>;
    async fn load_tool_search_catalog(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<phoenix_llm::ToolDefinition>, String>;
    /// Admission a tool preparation holds while it reads this store. `None` when
    /// the store has no bounded connection pool to protect.
    fn tool_preparation_admission(&self) -> Option<Arc<tokio::sync::Semaphore>>;

    async fn load_tool_admission_policy(
        &self,
        conversation_id: &str,
    ) -> Result<phoenix_core::domain::tool_availability::ToolAvailability, String>;
    async fn load_output_replay_state(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<phoenix_core::domain::responses_replay::ProviderResponseSet>, String>;
    async fn load_provider_replay_state(
        &self,
        conversation_id: &str,
    ) -> Result<Option<phoenix_core::domain::provider_replay::AnthropicReplayPayload>, String>;
    async fn update_state_and_provider_replay(
        &self,
        conversation_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        update: &phoenix_core::domain::provider_replay::ProviderReplayUpdate,
    ) -> Result<(), String>;
    #[allow(clippy::too_many_arguments)]
    async fn persist_tool_round_state_and_provider_replay(
        &self,
        conversation_id: &str,
        assistant: &Message,
        tool_results: &[FinalizedToolResult],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        update: &phoenix_core::domain::provider_replay::ProviderReplayUpdate,
    ) -> Result<(), String>;

    #[allow(clippy::too_many_arguments)]
    async fn add_message_and_clear_provider_replay_with_origin(
        &self,
        message_id: &str,
        conversation_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        origin: &phoenix_core::domain::db_schema::InputOrigin,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        hosted_discovered_tools: &[String],
    ) -> Result<Message, String>;

    /// Record token usage for one LLM turn. Fire-and-forget; errors are logged
    /// by the caller and do not affect the conversation.
    #[allow(clippy::too_many_arguments)] // typed immutable turn facts cross the storage boundary together
    async fn insert_turn_usage(
        &self,
        conversation_id: &str,
        root_conversation_id: &str,
        model: &str,
        effective_effort: phoenix_core::domain::llm_types::EffectiveEffort,
        service_tier: phoenix_core::domain::llm_types::ServiceTier,
        usage: &phoenix_llm::Usage,
        first_byte_at: Option<chrono::DateTime<chrono::Utc>>,
        attempt: Option<&phoenix_core::domain::llm_types::UsageAttempt>,
        access_plan: Option<&str>,
    ) -> Result<(), String>;

    /// Record one content-free prepared plan, including plans never dispatched.
    async fn insert_request_capacity_plan(
        &self,
        plan: &phoenix_core::domain::request_capacity::RequestCapacityPlan,
    ) -> Result<(), String>;

    /// Record one content-free provider attempt for TTFT and stall analytics.
    async fn upsert_llm_request_metrics(
        &self,
        metrics: &phoenix_llm::LlmAttemptMetrics,
        access_plan: Option<&str>,
    ) -> Result<(), String>;

    /// Load the current durable steering queue in FIFO order.
    async fn load_steering_entries(
        &self,
        conv_id: &str,
    ) -> Result<Vec<phoenix_core::domain::sm_event::SteerEntry>, String>;

    /// Atomically insert the reducer-selected FIFO batch, persist its supplied
    /// next state, and remove exactly its queue identities.
    async fn commit_steering_drain(
        &self,
        conv_id: &str,
        messages: &[crate::db::Message],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<Vec<crate::db::SteeringDrainMessageStatus>, String>;
}

/// Client for making LLM requests
#[async_trait]
pub trait LlmClient: Send + Sync {
    fn has_exact_named_route(&self) -> bool {
        false
    }

    /// Only awaited by a cancellable outbound task; not part of actor preflight.
    async fn await_initial_named_listing(&self) -> Result<(), LlmError> {
        Ok(())
    }

    fn max_input_tokens(&self) -> Option<usize> {
        None
    }

    fn tool_discovery_mode(
        &self,
    ) -> Result<phoenix_core::domain::tool_discovery::ToolDiscoveryMode, LlmError> {
        Ok(phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager)
    }
    async fn count_input(
        &self,
        _request: &LlmRequest,
    ) -> Result<Option<phoenix_llm::ProviderInputCount>, LlmError> {
        Ok(None)
    }
    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError>;

    fn diagnostic_route(
        &self,
    ) -> (
        phoenix_core::domain::request_capacity::SafeRouteClass,
        Option<String>,
    ) {
        (
            phoenix_core::domain::request_capacity::SafeRouteClass::Unknown,
            None,
        )
    }

    fn continuation_route_key(&self) -> Result<String, LlmError> {
        Ok(self.model_id().to_owned())
    }

    /// Complete an LLM request (non-streaming)
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError>;

    /// Streaming completion — emits `TokenChunk::Text` events via `chunk_tx` as tokens
    /// arrive, then returns the fully assembled `LlmResponse`.
    /// Default implementation calls `complete()` with no streaming.
    async fn complete_streaming(
        &self,
        request: &LlmRequest,
        chunk_tx: &tokio::sync::mpsc::Sender<phoenix_llm::TokenChunk>,
    ) -> Result<LlmResponse, LlmError> {
        let _ = chunk_tx;
        self.complete(request).await
    }

    /// Get the model ID
    #[allow(dead_code)] // API completeness
    fn model_id(&self) -> &str;

    /// Typed provider/route limits for continuation-summary requests.
    fn continuation_request_limits(&self) -> phoenix_llm::ContinuationRequestLimits {
        phoenix_llm::ContinuationRequestLimits::TokenWindowOnly
    }
}

use crate::runtime::deny_gate::CheckedToolCall;
use crate::tools::ToolContext;

/// Executor for tools
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    fn has_conversation_skill(&self) -> bool {
        false
    }

    fn permits_self_goal_tools(&self) -> bool {
        true
    }

    fn foreground_execution(&self, _name: &str) -> crate::tools::ForegroundExecution {
        crate::tools::ForegroundExecution::Serial
    }

    /// Execute a gate-cleared tool call. Accepting only a [`CheckedToolCall`]
    /// — whose sole non-test mint is `DenyGate::check` — makes an ungated tool
    /// call unrepresentable (specs/permissions REQ-PERM-001).
    async fn execute(&self, call: CheckedToolCall, ctx: ToolContext) -> Option<ToolOutput>;

    /// Get tool definitions for LLM (phoenix-native).
    async fn definitions(&self) -> Vec<phoenix_llm::ToolDefinition>;

    /// Get tool definitions in the requested LLM language. Default impl
    /// delegates to `definitions()` (phoenix-native); production overrides
    /// translate tool descriptions per-language.
    async fn definitions_for_language(
        &self,
        _language: crate::llm_language::LlmLanguage,
    ) -> Vec<phoenix_llm::ToolDefinition> {
        self.definitions().await
    }

    /// Names of tools whose stale results may be cleared from the model-bound
    /// history (specs/stale-tool-results). Default empty so a test double opts
    /// out of clearing unless it overrides; the production registry executor
    /// derives the set from `Tool::clearable()`.
    fn clearable_tool_names(&self) -> std::collections::HashSet<String> {
        std::collections::HashSet::new()
    }

    fn coordinator_skill_catalog(
        &self,
    ) -> Option<phoenix_skills::AuthenticatedCoordinatorSkillCatalog> {
        None
    }

    /// Home directory used to discover user-level skills for Ember; `None`
    /// disables user-level skills (e.g. Named Coordinators and isolated tests).
    fn coordinator_user_skills_home(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// The prompt section describing operator-activated Coordinator
    /// extensions; `None` when none are active.
    fn coordinator_extension_prompt(&self) -> Option<String> {
        None
    }

    fn follows_user_mcp_catalog(&self) -> bool {
        false
    }

    /// Check the named prompt still belongs to the current transcript.
    async fn require_current_named_coordinator(&self) -> Result<(), String> {
        Err("Named Coordinator requires a named tool executor".into())
    }

    /// Replace the tool set (e.g., Explore -> Work mode transition).
    /// Default is a no-op for test doubles that don't need dynamic swapping.
    fn upgrade_to_work_mode(&self) {
        // No-op by default
    }
}

/// Combined storage trait for convenience
pub trait Storage: MessageStore + StateStore + SvgArtifactRepository {}
impl<T: MessageStore + StateStore + SvgArtifactRepository> Storage for T {}

#[async_trait]
pub trait SvgArtifactRepository: Send + Sync {
    async fn lookup(
        &self,
        conversation_id: &str,
        invocation: &phoenix_svg::SvgInvocationId,
    ) -> Result<Option<phoenix_svg::SvgArtifactReference>, String>;

    async fn publish(
        &self,
        conversation_id: &str,
        invocation: &phoenix_svg::SvgInvocationId,
        draft: crate::tools::present_svg::SvgArtifactDraft,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<phoenix_svg::SvgArtifactReference, String>>;
}

#[async_trait]
impl<T: SvgArtifactRepository + ?Sized> SvgArtifactRepository for Arc<T> {
    async fn lookup(
        &self,
        conversation_id: &str,
        invocation: &phoenix_svg::SvgInvocationId,
    ) -> Result<Option<phoenix_svg::SvgArtifactReference>, String> {
        (**self).lookup(conversation_id, invocation).await
    }

    async fn publish(
        &self,
        conversation_id: &str,
        invocation: &phoenix_svg::SvgInvocationId,
        draft: crate::tools::present_svg::SvgArtifactDraft,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<phoenix_svg::SvgArtifactReference, String>>
    {
        (**self).publish(conversation_id, invocation, draft).await
    }
}

// ============================================================================
// Arc implementations for trait objects
// ============================================================================

#[async_trait]
impl<T: MessageStore + ?Sized> MessageStore for Arc<T> {
    async fn get_work_scope_legacy_conversation_id(
        &self,
        scope_id: &phoenix_core::work_scope::WorkScopeId,
    ) -> Result<Option<String>, String> {
        (**self)
            .get_work_scope_legacy_conversation_id(scope_id)
            .await
    }

    async fn terminalize_sub_agent_cancellation_backstop(
        &self,
        child_conversation_id: &str,
        cause: phoenix_db::SubAgentTerminalCause,
        terminal_at: chrono::DateTime<chrono::Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<
        Result<crate::state_machine::state::SubAgentOutcome, String>,
    > {
        (**self)
            .terminalize_sub_agent_cancellation_backstop(child_conversation_id, cause, terminal_at)
            .await
    }

    async fn persist_sub_agent_summary_and_accept(
        &self,
        message: &Message,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        child_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<(), String>> {
        (**self)
            .persist_sub_agent_summary_and_accept(
                message,
                state,
                state_updated_at,
                child_id,
                accepted_at,
            )
            .await
    }

    async fn sub_agent_continuation_origin(
        &self,
        run_id: &str,
    ) -> Result<Option<phoenix_db::SubAgentContinuationOrigin>, String> {
        (**self).sub_agent_continuation_origin(run_id).await
    }

    async fn accept_held_continued_child_result(
        &self,
        parent_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        run_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<(), String>> {
        (**self)
            .accept_held_continued_child_result(
                parent_id,
                state,
                state_updated_at,
                run_id,
                accepted_at,
            )
            .await
    }

    async fn sub_agent_terminal_is_accepted(
        &self,
        child_conversation_id: &str,
    ) -> Result<bool, String> {
        (**self)
            .sub_agent_terminal_is_accepted(child_conversation_id)
            .await
    }

    async fn coordinator_authority(
        &self,
    ) -> Result<phoenix_core::domain::coordinator_authority::CoordinatorAuthority, String> {
        (**self).coordinator_authority().await
    }

    async fn coordinator_home_scope(
        &self,
    ) -> Result<Option<crate::work_scope::WorkScopeEnvironmentRecord>, String> {
        (**self).coordinator_home_scope().await
    }

    async fn delegated_coordinator_authority(
        &self,
        conversation_id: &str,
    ) -> Result<Option<phoenix_core::domain::coordinator_authority::CoordinatorAuthority>, String>
    {
        (**self)
            .delegated_coordinator_authority(conversation_id)
            .await
    }

    async fn append_coordinator_tracking_observation(
        &self,
        source: &str,
        sequence_id: i64,
        now_us: i64,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<Option<Message>, String>> {
        (**self)
            .append_coordinator_tracking_observation(source, sequence_id, now_us)
            .await
    }

    async fn save_continuation_handoff_candidate(
        &self,
        candidate: &crate::db::ContinuationHandoffCandidate,
    ) -> Result<(), String> {
        (**self)
            .save_continuation_handoff_candidate(candidate)
            .await
    }

    async fn read_message_continuation_opening(
        &self,
        message_id: &str,
    ) -> Result<Option<crate::db::ContinuationOpeningRead>, String> {
        (**self).read_message_continuation_opening(message_id).await
    }

    async fn has_pending_continuation_opening(&self, conv_id: &str) -> Result<bool, String> {
        (**self).has_pending_continuation_opening(conv_id).await
    }

    async fn accepted_continuation_handoff_message_id(
        &self,
        conv_id: &str,
    ) -> Result<Option<String>, String> {
        (**self)
            .accepted_continuation_handoff_message_id(conv_id)
            .await
    }

    async fn add_message(
        &self,
        message_id: &str,
        conv_id: &str,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
    ) -> Result<Message, String> {
        (**self)
            .add_message(message_id, conv_id, content, display_data, usage_data)
            .await
    }

    async fn add_message_with_seq(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
    ) -> Result<Message, String> {
        (**self)
            .add_message_with_seq(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_and_origin(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        origin: &phoenix_core::domain::db_schema::InputOrigin,
    ) -> Result<Message, String> {
        (**self)
            .add_message_with_seq_and_origin(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
                origin,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_and_terminal_obligation(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        settlement: &ActiveDirectTurnSettlement,
        hosted_discovered_tools: &[String],
    ) -> TerminalEvidenceEstablishment {
        (**self)
            .add_message_with_seq_and_terminal_obligation(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
                settlement,
                hosted_discovered_tools,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_at(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Message, String> {
        (**self)
            .add_message_with_seq_at(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
                created_at,
            )
            .await
    }

    async fn get_messages(&self, conv_id: &str) -> Result<Vec<Message>, String> {
        (**self).get_messages(conv_id).await
    }

    async fn load_hydrated_prompt_snapshot(
        &self,
        conv_id: &str,
    ) -> Result<crate::db::HydratedPromptSnapshot, String> {
        (**self).load_hydrated_prompt_snapshot(conv_id).await
    }

    async fn load_hydrated_prompt_tail(
        &self,
        conv_id: &str,
        after: crate::db::GenerationFencedPromptPosition,
    ) -> Result<crate::db::HydratedPromptTail, String> {
        (**self).load_hydrated_prompt_tail(conv_id, after).await
    }

    async fn get_message_by_id(&self, message_id: &str) -> Result<Message, String> {
        (**self).get_message_by_id(message_id).await
    }

    async fn message_exists(&self, message_id: &str) -> Result<bool, String> {
        (**self).message_exists(message_id).await
    }

    async fn materialize_creation_runtime(
        &self,
        job_id: &str,
        claim: &phoenix_core::domain::creation_protocol::CreationClaim,
        conversation_id: &str,
        allocate_sequence: &mut (dyn FnMut(i64) -> i64 + Send),
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        message_id: &str,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::CreationRuntimeMaterialization, String> {
        (**self)
            .materialize_creation_runtime(
                job_id,
                claim,
                conversation_id,
                allocate_sequence,
                content,
                display_data,
                usage_data,
                message_id,
                state,
                state_updated_at,
            )
            .await
    }

    async fn settle_creation_runtime(
        &self,
        job_id: &str,
        claim: &phoenix_core::domain::creation_protocol::CreationClaim,
        conversation_id: &str,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::CreationCasOutcome, String> {
        (**self)
            .settle_creation_runtime(job_id, claim, conversation_id, state, state_updated_at)
            .await
    }

    async fn preflight_authoritative_user_message(
        &self,
        authority: &phoenix_core::domain::sm_event::DirectTurnAttemptAuthority,
        payload: &phoenix_core::domain::sm_event::PreparedDirectTurnPayload,
        now: phoenix_workflow::Timestamp,
    ) -> Result<phoenix_db::workflow::DirectTurnMaterializationEligibility, String> {
        (**self)
            .preflight_authoritative_user_message(authority, payload, now)
            .await
    }

    async fn materialize_authoritative_user_message(
        &self,
        input: &AuthoritativeUserMessageAdoptionInput,
    ) -> Result<AuthoritativeUserMessageMaterialization, String> {
        (**self).materialize_authoritative_user_message(input).await
    }

    async fn load_active_direct_turn(
        &self,
        conversation_id: &str,
    ) -> Result<Option<LoadedActiveDirectTurn>, String> {
        (**self).load_active_direct_turn(conversation_id).await
    }

    async fn settle_question(
        &self,
        write: &QuestionSettlementWrite,
    ) -> phoenix_db::workflow::LocalAuthorityResult<phoenix_db::QuestionSettlementOutcome> {
        (**self).settle_question(write).await
    }

    async fn persist_active_direct_turn_terminal_obligation(
        &self,
        settlement: &ActiveDirectTurnSettlement,
        response_message_id: Option<&str>,
    ) -> TerminalMutationEstablishment {
        (**self)
            .persist_active_direct_turn_terminal_obligation(settlement, response_message_id)
            .await
    }

    async fn settle_active_direct_turn(
        &self,
        settlement: &ActiveDirectTurnSettlement,
    ) -> Result<(), String> {
        (**self).settle_active_direct_turn(settlement).await
    }

    async fn settle_interrupted_direct_turn(
        &self,
        settlement: &ActiveDirectTurnSettlement,
    ) -> Result<(), String> {
        (**self).settle_interrupted_direct_turn(settlement).await
    }

    async fn settle_continuation_direct_turn(
        &self,
        settlement: &ContinuationDirectTurnSettlement,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        (**self).settle_continuation_direct_turn(settlement).await
    }

    async fn update_message_display_data(
        &self,
        message_id: &str,
        display_data: &Value,
    ) -> Result<i64, String> {
        (**self)
            .update_message_display_data(message_id, display_data)
            .await
    }

    async fn update_tool_message_content(
        &self,
        message_id: &str,
        content: &str,
    ) -> Result<i64, String> {
        (**self)
            .update_tool_message_content(message_id, content)
            .await
    }

    async fn prepare_self_goal_tool(
        &self,
        transcript: &str,
        turn: &ActiveDirectTurn,
        message_id: &str,
        tool_use_id: &str,
        operation: phoenix_core::domain::conversation_goal::SelfGoalOperation,
    ) -> Result<phoenix_core::domain::conversation_goal::PendingSelfGoal, String> {
        (**self)
            .prepare_self_goal_tool(transcript, turn, message_id, tool_use_id, operation)
            .await
    }

    async fn persist_self_goal_round(
        &self,
        checkpoint: &phoenix_db::conversation_goals::round::GoalRoundCheckpoint<'_>,
        replay: Option<&phoenix_core::domain::provider_replay::ProviderReplayUpdate>,
        settlement: Option<&ActiveDirectTurnSettlement>,
    ) -> Result<SelfGoalRoundCommit, String> {
        (**self)
            .persist_self_goal_round(checkpoint, replay, settlement)
            .await
    }

    async fn persist_tool_round_and_state(
        &self,
        conv_id: &str,
        assistant: &crate::db::Message,
        tool_results: &[FinalizedToolResult],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<(), String> {
        (**self)
            .persist_tool_round_and_state(conv_id, assistant, tool_results, state, state_updated_at)
            .await
    }

    async fn persist_tool_round_with_terminal_obligation(
        &self,
        conv_id: &str,
        assistant: &crate::db::Message,
        tool_results: &[FinalizedToolResult],
        settlement: &ActiveDirectTurnSettlement,
    ) -> TerminalMutationEstablishment {
        (**self)
            .persist_tool_round_with_terminal_obligation(
                conv_id,
                assistant,
                tool_results,
                settlement,
            )
            .await
    }

    async fn persist_sub_agent_results_with_terminal_obligation(
        &self,
        evidence: &TerminalSubAgentEvidence,
        settlement: &ActiveDirectTurnSettlement,
    ) -> TerminalMutationEstablishment {
        (**self)
            .persist_sub_agent_results_with_terminal_obligation(evidence, settlement)
            .await
    }
}

#[async_trait]
impl<T: StateStore + ?Sized> StateStore for Arc<T> {
    async fn establish_unactivated_sub_agent_membership(
        &self,
        membership: &phoenix_db::UnactivatedSubAgentMembership,
        state_updated_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<ConvState, String>> {
        (**self)
            .establish_unactivated_sub_agent_membership(membership, state_updated_at)
            .await
    }
    async fn record_execution_cancel(&self, conversation_id: &str) -> Result<(), String> {
        (**self).record_execution_cancel(conversation_id).await
    }

    async fn update_state(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<(), String> {
        (**self)
            .update_state(conv_id, state, state_updated_at)
            .await
    }

    async fn update_state_and_record_sub_agent_terminal(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        cause: SubAgentTerminalCause,
        terminal_at: DateTime<Utc>,
        allocate_sequence: phoenix_db::ReceiptSequence<'_>,
    ) -> Result<Option<crate::db::Message>, String> {
        (**self)
            .update_state_and_record_sub_agent_terminal(
                conv_id,
                state,
                state_updated_at,
                cause,
                terminal_at,
                allocate_sequence,
            )
            .await
    }

    async fn update_state_and_accept_sub_agent(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        child_conversation_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> Result<(), String> {
        (**self)
            .update_state_and_accept_sub_agent(
                conv_id,
                state,
                state_updated_at,
                child_conversation_id,
                accepted_at,
            )
            .await
    }

    async fn get_state(&self, conv_id: &str) -> Result<ConvState, String> {
        (**self).get_state(conv_id).await
    }

    async fn get_state_snapshot(&self, conv_id: &str) -> Result<PersistedStateSnapshot, String> {
        (**self).get_state_snapshot(conv_id).await
    }

    async fn begin_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
        message: &crate::db::Message,
        awaiting_state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        (**self)
            .begin_continuation(
                conv_id,
                operation_id,
                message,
                awaiting_state,
                state_updated_at,
            )
            .await
    }

    async fn recover_continuation_start(
        &self,
        settlement: &ContinuationStartRecoverySettlement,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        (**self).recover_continuation_start(settlement).await
    }

    async fn commit_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
        message: &crate::db::Message,
        completed_state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        (**self)
            .commit_continuation(
                conv_id,
                operation_id,
                message,
                completed_state,
                state_updated_at,
            )
            .await
    }

    async fn persist_approved_task_authority(
        &self,
        conv_id: &str,
        approval: &phoenix_core::task_handoff::TaskApprovalHandoffData,
    ) -> Result<(), String> {
        (**self)
            .persist_approved_task_authority(conv_id, approval)
            .await
    }

    async fn persist_approved_task_authority_and_state(
        &self,
        conv_id: &str,
        approval: &phoenix_core::task_handoff::TaskApprovalHandoffData,
        approval_message: &crate::db::Message,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::LocalAuthorityResult<()>, String> {
        (**self)
            .persist_approved_task_authority_and_state(
                conv_id,
                approval,
                approval_message,
                state,
                state_updated_at,
            )
            .await
    }

    async fn approved_task_for_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
    ) -> Result<Option<phoenix_core::task_handoff::ApprovedTaskSnapshot>, String> {
        (**self)
            .approved_task_for_continuation(conv_id, operation_id)
            .await
    }

    async fn get_approved_task_objective(
        &self,
        conv_id: &str,
    ) -> Result<Option<phoenix_core::task_handoff::ApprovedTaskSnapshot>, String> {
        (**self).get_approved_task_objective(conv_id).await
    }

    async fn get_conversation_mode(&self, conv_id: &str) -> Result<ConvMode, String> {
        (**self).get_conversation_mode(conv_id).await
    }

    async fn update_conversation_cwd_recovery_only(
        &self,
        conv_id: &str,
        cwd: &str,
    ) -> Result<(), String> {
        (**self)
            .update_conversation_cwd_recovery_only(conv_id, cwd)
            .await
    }

    async fn get_clear_watermark(&self, conv_id: &str) -> Result<i64, String> {
        (**self).get_clear_watermark(conv_id).await
    }

    async fn set_clear_watermark(&self, conv_id: &str, watermark: i64) -> Result<(), String> {
        (**self).set_clear_watermark(conv_id, watermark).await
    }

    async fn get_last_turn_prompt_tokens(&self, conv_id: &str) -> Result<Option<i64>, String> {
        (**self).get_last_turn_prompt_tokens(conv_id).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_tool_availability(
        &self,
        conversation_id: &str,
        route_key: &str,
        anchor_message_id: Option<&str>,
        live_definitions: &[phoenix_llm::ToolDefinition],
        callable_names: &std::collections::BTreeSet<String>,
        visible_messages: &[phoenix_core::domain::tool_availability::ToolPolicyMessage],
        historical_tool_references: &[(String, String)],
        discovery_mode: phoenix_core::domain::tool_discovery::ToolDiscoveryMode,
    ) -> Result<phoenix_core::domain::tool_availability::ToolAvailability, String> {
        (**self)
            .prepare_tool_availability(
                conversation_id,
                route_key,
                anchor_message_id,
                live_definitions,
                callable_names,
                visible_messages,
                historical_tool_references,
                discovery_mode,
            )
            .await
    }
    async fn load_tool_search_catalog(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<phoenix_llm::ToolDefinition>, String> {
        (**self).load_tool_search_catalog(conversation_id).await
    }
    async fn load_tool_admission_policy(
        &self,
        conversation_id: &str,
    ) -> Result<phoenix_core::domain::tool_availability::ToolAvailability, String> {
        (**self).load_tool_admission_policy(conversation_id).await
    }

    fn tool_preparation_admission(&self) -> Option<Arc<tokio::sync::Semaphore>> {
        (**self).tool_preparation_admission()
    }
    async fn load_output_replay_state(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<phoenix_core::domain::responses_replay::ProviderResponseSet>, String> {
        (**self).load_output_replay_state(conversation_id).await
    }
    async fn load_provider_replay_state(
        &self,
        conversation_id: &str,
    ) -> Result<Option<phoenix_core::domain::provider_replay::AnthropicReplayPayload>, String> {
        (**self).load_provider_replay_state(conversation_id).await
    }
    async fn update_state_and_provider_replay(
        &self,
        conversation_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        update: &phoenix_core::domain::provider_replay::ProviderReplayUpdate,
    ) -> Result<(), String> {
        (**self)
            .update_state_and_provider_replay(conversation_id, state, state_updated_at, update)
            .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn persist_tool_round_state_and_provider_replay(
        &self,
        conversation_id: &str,
        assistant: &Message,
        tool_results: &[FinalizedToolResult],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        update: &phoenix_core::domain::provider_replay::ProviderReplayUpdate,
    ) -> Result<(), String> {
        (**self)
            .persist_tool_round_state_and_provider_replay(
                conversation_id,
                assistant,
                tool_results,
                state,
                state_updated_at,
                update,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_and_clear_provider_replay_with_origin(
        &self,
        message_id: &str,
        conversation_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        origin: &phoenix_core::domain::db_schema::InputOrigin,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        hosted_discovered_tools: &[String],
    ) -> Result<Message, String> {
        (**self)
            .add_message_and_clear_provider_replay_with_origin(
                message_id,
                conversation_id,
                sequence_id,
                content,
                display_data,
                usage_data,
                origin,
                state,
                state_updated_at,
                hosted_discovered_tools,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)] // typed immutable turn facts cross the storage boundary together
    async fn insert_turn_usage(
        &self,
        conversation_id: &str,
        root_conversation_id: &str,
        model: &str,
        effective_effort: phoenix_core::domain::llm_types::EffectiveEffort,
        service_tier: phoenix_core::domain::llm_types::ServiceTier,
        usage: &phoenix_llm::Usage,
        first_byte_at: Option<chrono::DateTime<chrono::Utc>>,
        attempt: Option<&phoenix_core::domain::llm_types::UsageAttempt>,
        access_plan: Option<&str>,
    ) -> Result<(), String> {
        (**self)
            .insert_turn_usage(
                conversation_id,
                root_conversation_id,
                model,
                effective_effort,
                service_tier,
                usage,
                first_byte_at,
                attempt,
                access_plan,
            )
            .await
    }

    async fn insert_request_capacity_plan(
        &self,
        plan: &phoenix_core::domain::request_capacity::RequestCapacityPlan,
    ) -> Result<(), String> {
        (**self).insert_request_capacity_plan(plan).await
    }

    async fn upsert_llm_request_metrics(
        &self,
        metrics: &phoenix_llm::LlmAttemptMetrics,
        access_plan: Option<&str>,
    ) -> Result<(), String> {
        (**self)
            .upsert_llm_request_metrics(metrics, access_plan)
            .await
    }

    async fn load_steering_entries(
        &self,
        conv_id: &str,
    ) -> Result<Vec<phoenix_core::domain::sm_event::SteerEntry>, String> {
        (**self).load_steering_entries(conv_id).await
    }

    async fn commit_steering_drain(
        &self,
        conv_id: &str,
        messages: &[crate::db::Message],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<Vec<crate::db::SteeringDrainMessageStatus>, String> {
        (**self)
            .commit_steering_drain(conv_id, messages, state, state_updated_at)
            .await
    }
}

#[async_trait]
impl<T: LlmClient + ?Sized> LlmClient for Arc<T> {
    fn has_exact_named_route(&self) -> bool {
        (**self).has_exact_named_route()
    }

    async fn await_initial_named_listing(&self) -> Result<(), LlmError> {
        (**self).await_initial_named_listing().await
    }

    fn max_input_tokens(&self) -> Option<usize> {
        (**self).max_input_tokens()
    }

    fn tool_discovery_mode(
        &self,
    ) -> Result<phoenix_core::domain::tool_discovery::ToolDiscoveryMode, LlmError> {
        (**self).tool_discovery_mode()
    }
    async fn count_input(
        &self,
        request: &LlmRequest,
    ) -> Result<Option<phoenix_llm::ProviderInputCount>, LlmError> {
        (**self).count_input(request).await
    }
    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError> {
        T::freeze_for_request(Arc::clone(self.as_ref()))
    }

    fn diagnostic_route(
        &self,
    ) -> (
        phoenix_core::domain::request_capacity::SafeRouteClass,
        Option<String>,
    ) {
        (**self).diagnostic_route()
    }

    fn continuation_route_key(&self) -> Result<String, LlmError> {
        (**self).continuation_route_key()
    }

    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        (**self).complete(request).await
    }

    async fn complete_streaming(
        &self,
        request: &LlmRequest,
        chunk_tx: &tokio::sync::mpsc::Sender<phoenix_llm::TokenChunk>,
    ) -> Result<LlmResponse, LlmError> {
        (**self).complete_streaming(request, chunk_tx).await
    }

    fn model_id(&self) -> &str {
        (**self).model_id()
    }

    fn continuation_request_limits(&self) -> phoenix_llm::ContinuationRequestLimits {
        (**self).continuation_request_limits()
    }
}

#[async_trait]
impl<T: ToolExecutor + ?Sized> ToolExecutor for Arc<T> {
    fn has_conversation_skill(&self) -> bool {
        (**self).has_conversation_skill()
    }

    fn permits_self_goal_tools(&self) -> bool {
        (**self).permits_self_goal_tools()
    }

    fn foreground_execution(&self, name: &str) -> crate::tools::ForegroundExecution {
        (**self).foreground_execution(name)
    }

    async fn execute(&self, call: CheckedToolCall, ctx: ToolContext) -> Option<ToolOutput> {
        (**self).execute(call, ctx).await
    }

    async fn definitions(&self) -> Vec<phoenix_llm::ToolDefinition> {
        (**self).definitions().await
    }

    async fn definitions_for_language(
        &self,
        language: crate::llm_language::LlmLanguage,
    ) -> Vec<phoenix_llm::ToolDefinition> {
        (**self).definitions_for_language(language).await
    }

    fn upgrade_to_work_mode(&self) {
        (**self).upgrade_to_work_mode();
    }

    fn clearable_tool_names(&self) -> std::collections::HashSet<String> {
        (**self).clearable_tool_names()
    }

    fn coordinator_skill_catalog(
        &self,
    ) -> Option<phoenix_skills::AuthenticatedCoordinatorSkillCatalog> {
        (**self).coordinator_skill_catalog()
    }

    fn coordinator_user_skills_home(&self) -> Option<std::path::PathBuf> {
        (**self).coordinator_user_skills_home()
    }

    fn follows_user_mcp_catalog(&self) -> bool {
        (**self).follows_user_mcp_catalog()
    }

    async fn require_current_named_coordinator(&self) -> Result<(), String> {
        (**self).require_current_named_coordinator().await
    }

    fn coordinator_extension_prompt(&self) -> Option<String> {
        (**self).coordinator_extension_prompt()
    }
}

// ============================================================================
// Production Adapters
// ============================================================================

use crate::db::Database;
use crate::tools::{Tool as _, ToolRegistry, WritingConversationTools};
use phoenix_core::domain::tool_discovery::{tool_search_definition, TOOL_SEARCH_NAME};
use phoenix_llm::ModelRegistry;
use std::sync::Arc;

/// Adapter to use Database as Storage
#[derive(Clone)]
pub struct DatabaseStorage {
    db: Database,
    #[cfg(test)]
    summary_lost_ack_once: Arc<std::sync::atomic::AtomicBool>,
}

impl DatabaseStorage {
    async fn commit_direct_turn_settlement(
        &self,
        settlement: &ActiveDirectTurnSettlement,
        provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement,
    ) -> Result<(), String> {
        let repo = self.db.workflow_repository();
        repo.terminalize_authoritative_turn_with_occurrence(
            &phoenix_db::workflow::TerminalizeAuthoritativeTurnInput {
                command: direct_turn_terminal_command(
                    &settlement.turn,
                    settlement.terminal.clone(),
                ),
                projection: Some(phoenix_db::workflow::PersistedConversationProjection {
                    state: settlement.state.clone(),
                    state_updated_at: settlement.state_updated_at,
                }),
                provider_replay_settlement,
            },
            settlement.execution_occurrence_message_id.as_deref(),
        )
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    pub fn new(db: Database) -> Self {
        Self {
            db,
            #[cfg(test)]
            summary_lost_ack_once: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    #[cfg(test)]
    pub fn lose_summary_ack_once(&self) {
        self.summary_lost_ack_once
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    #[allow(dead_code)] // Useful for tests
    pub fn inner(&self) -> &Database {
        &self.db
    }

    pub async fn settle_active_direct_turn_if_occurrence_unchanged(
        &self,
        settlement: &ActiveDirectTurnSettlement,
    ) -> Result<bool, String> {
        let expectation = settlement
            .execution_occurrence_message_id
            .as_deref()
            .map_or(
                phoenix_db::workflow::ExecutionOccurrenceExpectation::Absent,
                phoenix_db::workflow::ExecutionOccurrenceExpectation::Exact,
            );
        let repo = self.db.workflow_repository();
        repo.terminalize_authoritative_turn_if_occurrence_unchanged(
            &phoenix_db::workflow::TerminalizeAuthoritativeTurnInput {
                command: direct_turn_terminal_command(
                    &settlement.turn,
                    settlement.terminal.clone(),
                ),
                projection: Some(phoenix_db::workflow::PersistedConversationProjection {
                    state: settlement.state.clone(),
                    state_updated_at: settlement.state_updated_at,
                }),
                provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement::for_conversation_state(
                    &settlement.conversation_id,
                    &settlement.state,
                ),
            },
            expectation,
        )
        .await
        .map(|outcome| {
            matches!(
                outcome,
                phoenix_db::workflow::TerminalizeAuthoritativeTurnOutcome::Settled(_)
            )
        })
        .map_err(|error| error.to_string())
    }
}

fn direct_turn_terminal_command(
    turn: &ActiveDirectTurn,
    terminal: ActiveDirectTurnTerminal,
) -> phoenix_workflow::TurnCommand {
    match terminal {
        ActiveDirectTurnTerminal::Completed => phoenix_workflow::TurnCommand::Complete {
            turn_id: turn.turn_id,
            expected_generation: turn.generation,
        },
        ActiveDirectTurnTerminal::Cancelled => phoenix_workflow::TurnCommand::Cancel {
            turn_id: turn.turn_id,
            expected_generation: turn.generation,
        },
        ActiveDirectTurnTerminal::CancelledWithSource { source } => {
            phoenix_workflow::TurnCommand::CancelWithSource {
                turn_id: turn.turn_id,
                expected_generation: turn.generation,
                source,
            }
        }
        ActiveDirectTurnTerminal::Failed { reason } => phoenix_workflow::TurnCommand::Fail {
            turn_id: turn.turn_id,
            expected_generation: turn.generation,
            reason,
        },
    }
}

#[async_trait]
impl MessageStore for DatabaseStorage {
    async fn append_coordinator_tracking_observation(
        &self,
        source: &str,
        sequence_id: i64,
        now_us: i64,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<Option<Message>, String>> {
        match self
            .db
            .append_coordinator_tracking_observation(source, sequence_id, now_us)
            .await
        {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(
                    result.map_err(|error| error.to_string()),
                )
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified
            }
        }
    }

    async fn coordinator_authority(
        &self,
    ) -> Result<phoenix_core::domain::coordinator_authority::CoordinatorAuthority, String> {
        self.db
            .coordinator_authority()
            .await
            .map_err(|error| format!("Failed to read current Coordinator Authority: {error}"))
    }

    async fn delegated_coordinator_authority(
        &self,
        conversation_id: &str,
    ) -> Result<Option<phoenix_core::domain::coordinator_authority::CoordinatorAuthority>, String>
    {
        self.db
            .delegated_coordinator_authority(conversation_id)
            .await
            .map_err(|error| format!("Failed to read delegated Coordinator Authority: {error}"))
    }

    async fn save_continuation_handoff_candidate(
        &self,
        candidate: &crate::db::ContinuationHandoffCandidate,
    ) -> Result<(), String> {
        self.db
            .save_continuation_handoff_candidate(candidate)
            .await
            .map_err(|error| error.to_string())
    }

    async fn read_message_continuation_opening(
        &self,
        message_id: &str,
    ) -> Result<Option<crate::db::ContinuationOpeningRead>, String> {
        self.db
            .read_message_continuation_opening(message_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn get_work_scope_legacy_conversation_id(
        &self,
        work_scope_id: &phoenix_core::work_scope::WorkScopeId,
    ) -> Result<Option<String>, String> {
        self.db
            .get_work_scope_legacy_conversation_id(work_scope_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn coordinator_home_scope(
        &self,
    ) -> Result<Option<crate::work_scope::WorkScopeEnvironmentRecord>, String> {
        self.db
            .coordinator_work_scope()
            .await
            .map_err(|error| error.to_string())
    }

    async fn has_pending_continuation_opening(&self, conv_id: &str) -> Result<bool, String> {
        self.db
            .has_pending_continuation_opening(conv_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn accepted_continuation_handoff_message_id(
        &self,
        conv_id: &str,
    ) -> Result<Option<String>, String> {
        self.db
            .accepted_continuation_handoff_message_id(conv_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn add_message(
        &self,
        message_id: &str,
        conv_id: &str,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
    ) -> Result<Message, String> {
        self.db
            .add_message(message_id, conv_id, content, display_data, usage_data)
            .await
            .map_err(|e| e.to_string())
    }

    async fn add_message_with_seq(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
    ) -> Result<Message, String> {
        self.db
            .add_message_with_seq(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
            )
            .await
            .map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_and_origin(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        origin: &phoenix_core::domain::db_schema::InputOrigin,
    ) -> Result<Message, String> {
        self.db
            .add_message_with_seq_and_origin(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
                origin,
            )
            .await
            .map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_and_terminal_obligation(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        settlement: &ActiveDirectTurnSettlement,
        hosted_discovered_tools: &[String],
    ) -> TerminalEvidenceEstablishment {
        let terminal = match &settlement.terminal {
            ActiveDirectTurnTerminal::Completed => phoenix_workflow::TurnTerminal::Completed,
            ActiveDirectTurnTerminal::Cancelled => phoenix_workflow::TurnTerminal::Cancelled,
            ActiveDirectTurnTerminal::CancelledWithSource { source } => {
                phoenix_workflow::TurnTerminal::CancelledWithSource { source: *source }
            }
            ActiveDirectTurnTerminal::Failed { reason } => phoenix_workflow::TurnTerminal::Failed {
                reason: reason.clone(),
            },
        };
        let obligation = phoenix_db::workflow::DirectTurnTerminalObligationInput {
            turn_id: settlement.turn.turn_id,
            expected_generation: settlement.turn.generation,
            terminal,
            projection: phoenix_db::workflow::PersistedConversationProjection {
                state: settlement.state.clone(),
                state_updated_at: settlement.state_updated_at,
            },
            response_message_id: Some(message_id.to_string()),
        };
        match self
            .db
            .add_message_with_seq_and_terminal_obligation_with_hosted_discovery(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
                &obligation,
                hosted_discovered_tools,
            )
            .await
        {
            Ok(message) => TerminalEvidenceEstablishment::Established(Box::new(message)),
            Err(write_error) => {
                let repo = self.db.workflow_repository();
                match repo
                    .probe_terminal_evidence(conv_id, message_id, &obligation)
                    .await
                {
                    Ok(phoenix_db::workflow::TerminalEvidenceProbe::Established { .. }) => self
                        .db
                        .get_message_by_id_in_conversation(conv_id, message_id)
                        .await
                        .map_or_else(
                            |probe_error| TerminalEvidenceEstablishment::Unclassifiable(format!(
                                "{write_error}; established terminal response retrieval failed: {probe_error}"
                            )),
                            |message| TerminalEvidenceEstablishment::Established(Box::new(message)),
                        ),
                    Ok(phoenix_db::workflow::TerminalEvidenceProbe::Retired) => {
                        TerminalEvidenceEstablishment::Retired
                    }
                    Ok(phoenix_db::workflow::TerminalEvidenceProbe::KnownNotCommitted) => {
                        TerminalEvidenceEstablishment::KnownNotCommitted(write_error.to_string())
                    }
                    Ok(phoenix_db::workflow::TerminalEvidenceProbe::Incomplete) => {
                        TerminalEvidenceEstablishment::Unclassifiable(format!(
                            "{write_error}; terminal evidence is incomplete"
                        ))
                    }
                    Err(probe_error) => TerminalEvidenceEstablishment::Unclassifiable(format!(
                        "{write_error}; exact terminal evidence classification failed: {probe_error}"
                    )),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_with_seq_at(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        created_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Message, String> {
        self.db
            .add_message_with_seq_at(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
                created_at,
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn terminalize_sub_agent_cancellation_backstop(
        &self,
        child_conversation_id: &str,
        cause: phoenix_db::SubAgentTerminalCause,
        terminal_at: chrono::DateTime<chrono::Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<
        Result<crate::state_machine::state::SubAgentOutcome, String>,
    > {
        match self
            .db
            .terminalize_sub_agent_cancellation_backstop(child_conversation_id, cause, terminal_at)
            .await
        {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(
                    result.map_err(|error| error.to_string()),
                )
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified
            }
        }
    }

    async fn persist_sub_agent_summary_and_accept(
        &self,
        message: &Message,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        child_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<(), String>> {
        #[cfg(test)]
        let result = if self
            .summary_lost_ack_once
            .swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            self.db
                .persist_sub_agent_summary_and_accept_with_lost_ack_for_test(
                    message,
                    state,
                    state_updated_at,
                    child_id,
                    accepted_at,
                )
                .await
        } else {
            self.db
                .persist_sub_agent_summary_and_accept(
                    message,
                    state,
                    state_updated_at,
                    child_id,
                    accepted_at,
                )
                .await
        };
        #[cfg(not(test))]
        let result = self
            .db
            .persist_sub_agent_summary_and_accept(
                message,
                state,
                state_updated_at,
                child_id,
                accepted_at,
            )
            .await;
        match result {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(
                    result.map_err(|error| error.to_string()),
                )
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified
            }
        }
    }

    async fn sub_agent_continuation_origin(
        &self,
        run_id: &str,
    ) -> Result<Option<phoenix_db::SubAgentContinuationOrigin>, String> {
        self.db
            .sub_agent_continuation_origin(run_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn accept_held_continued_child_result(
        &self,
        parent_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        run_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<(), String>> {
        use phoenix_db::workflow::LocalAuthorityResult;
        match self
            .db
            .accept_held_continued_child_result(
                parent_id,
                state,
                state_updated_at,
                run_id,
                accepted_at,
            )
            .await
        {
            LocalAuthorityResult::DurableFactEstablished(result) => {
                LocalAuthorityResult::DurableFactEstablished(
                    result.map_err(|error| error.to_string()),
                )
            }
            LocalAuthorityResult::DurableFactUnclassified => {
                LocalAuthorityResult::DurableFactUnclassified
            }
        }
    }

    async fn sub_agent_terminal_is_accepted(
        &self,
        child_conversation_id: &str,
    ) -> Result<bool, String> {
        self.db
            .sub_agent_terminal_is_accepted(child_conversation_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn get_messages(&self, conv_id: &str) -> Result<Vec<Message>, String> {
        self.db
            .get_messages(conv_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn load_hydrated_prompt_snapshot(
        &self,
        conv_id: &str,
    ) -> Result<crate::db::HydratedPromptSnapshot, String> {
        self.db
            .load_hydrated_prompt_snapshot(conv_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn load_hydrated_prompt_tail(
        &self,
        conv_id: &str,
        after: crate::db::GenerationFencedPromptPosition,
    ) -> Result<crate::db::HydratedPromptTail, String> {
        self.db
            .load_hydrated_prompt_tail(conv_id, after)
            .await
            .map_err(|error| error.to_string())
    }

    async fn get_message_by_id(&self, message_id: &str) -> Result<Message, String> {
        self.db
            .get_message_by_id(message_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn message_exists(&self, message_id: &str) -> Result<bool, String> {
        self.db
            .message_exists(message_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn materialize_creation_runtime(
        &self,
        job_id: &str,
        claim: &phoenix_core::domain::creation_protocol::CreationClaim,
        conversation_id: &str,
        allocate_sequence: &mut (dyn FnMut(i64) -> i64 + Send),
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        message_id: &str,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::CreationRuntimeMaterialization, String> {
        self.db
            .materialize_conversation_creation_runtime(
                job_id,
                claim,
                conversation_id,
                message_id,
                allocate_sequence,
                content,
                display_data,
                usage_data,
                state,
                state_updated_at,
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn settle_creation_runtime(
        &self,
        job_id: &str,
        claim: &phoenix_core::domain::creation_protocol::CreationClaim,
        conversation_id: &str,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::CreationCasOutcome, String> {
        self.db
            .settle_conversation_creation_runtime(
                job_id,
                claim,
                conversation_id,
                state,
                state_updated_at,
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn preflight_authoritative_user_message(
        &self,
        authority: &phoenix_core::domain::sm_event::DirectTurnAttemptAuthority,
        payload: &phoenix_core::domain::sm_event::PreparedDirectTurnPayload,
        now: phoenix_workflow::Timestamp,
    ) -> Result<phoenix_db::workflow::DirectTurnMaterializationEligibility, String> {
        use phoenix_db::workflow::PreflightDirectTurnMaterializationInput;
        use phoenix_workflow::TurnAuthorityId;
        #[cfg(test)]
        crate::opening_qualifier::before_authoritative_message(
            &self.db,
            authority.turn_id.0,
            &payload.submitted.message_id,
        )
        .await?;
        let repo = self.db.workflow_repository();
        let local_authority = direct_turn_local_authority(authority);
        repo.preflight_direct_turn_materialization(&PreflightDirectTurnMaterializationInput {
            turn_id: TurnAuthorityId(authority.turn_id.0),
            authority: local_authority,
            prepared: payload.clone(),
            now,
        })
        .await
        .map_err(|error| error.to_string())
    }

    async fn materialize_authoritative_user_message(
        &self,
        input: &AuthoritativeUserMessageAdoptionInput,
    ) -> Result<AuthoritativeUserMessageMaterialization, String> {
        use phoenix_db::workflow::{
            LocalAuthorityResult, MaterializeAuthoritativeTurnInput,
            MaterializeAuthoritativeTurnOutcome,
        };
        use phoenix_workflow::TurnAuthorityId;
        let repo = self.db.workflow_repository();
        let local_authority = direct_turn_local_authority(&input.authority);
        #[cfg(test)]
        crate::opening_qualifier::before_authoritative_message(
            &self.db,
            input.authority.turn_id.0,
            &input.payload.submitted.message_id,
        )
        .await?;
        let materialized = repo
            .materialize_authoritative_turn(&MaterializeAuthoritativeTurnInput {
                turn_id: TurnAuthorityId(input.authority.turn_id.0),
                authority: local_authority,
                prepared: input.payload.clone(),
                sequence_id: input.sequence_id,
                created_at: input.created_at,
                accepted_state: input.accepted_state.clone(),
                state_updated_at: input.state_updated_at,
                now: input.now,
            })
            .await;
        Ok(match materialized {
            LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::Materialized(materialization),
            ) => AuthoritativeUserMessageMaterialization::Materialized {
                message: materialization.message,
                active: ActiveDirectTurn {
                    turn_id: materialization.turn_id,
                    generation: materialization.generation,
                },
            },
            LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::ExactReplay(_),
            ) => AuthoritativeUserMessageMaterialization::ExactReplay,
            LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::ClassifiedCommitted(materialization),
            ) => AuthoritativeUserMessageMaterialization::ClassifiedCommitted {
                message: materialization.message,
                active: ActiveDirectTurn {
                    turn_id: materialization.turn_id,
                    generation: materialization.generation,
                },
            },
            LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::NotCommitted,
            ) => AuthoritativeUserMessageMaterialization::NotCommitted,
            LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::StaleAuthority,
            ) => AuthoritativeUserMessageMaterialization::StaleAuthority,
            LocalAuthorityResult::DurableFactEstablished(
                MaterializeAuthoritativeTurnOutcome::CommandRejected(error),
            ) => {
                tracing::warn!(?error, "direct-turn materialization command rejected");
                AuthoritativeUserMessageMaterialization::CommandRejected
            }
            LocalAuthorityResult::DurableFactUnclassified => {
                AuthoritativeUserMessageMaterialization::DurableFactUnclassified
            }
        })
    }

    async fn load_active_direct_turn(
        &self,
        conversation_id: &str,
    ) -> Result<Option<LoadedActiveDirectTurn>, String> {
        let repo = self.db.workflow_repository();
        repo.load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
            conversation_id.to_string(),
        ))
        .await
        .map(|turn| {
            turn.map(|turn| {
                let active = ActiveDirectTurn {
                    turn_id: turn.id,
                    generation: turn.generation,
                };
                match turn.materialization {
                    phoenix_workflow::Materialization::Unmaterialized => {
                        LoadedActiveDirectTurn::Unmaterialized { active }
                    }
                    phoenix_workflow::Materialization::Materialized { message_id } => {
                        LoadedActiveDirectTurn::Materialized {
                            active,
                            canonical_message_id: message_id.0,
                        }
                    }
                }
            })
        })
        .map_err(|error| error.to_string())
    }

    async fn settle_question(
        &self,
        write: &QuestionSettlementWrite,
    ) -> phoenix_db::workflow::LocalAuthorityResult<phoenix_db::QuestionSettlementOutcome> {
        self.db
            .settle_question(&phoenix_db::QuestionSettlementInput {
                message: write.message.clone(),
                ask: write.ask.clone(),
                outcome: write.outcome,
                state: write.state.clone(),
                state_updated_at: write.state_updated_at,
                replay_update: write.replay_update.clone(),
                terminal: write
                    .terminal
                    .clone()
                    .map(|(turn, terminal)| direct_turn_terminal_command(&turn, terminal)),
            })
            .await
    }

    async fn persist_active_direct_turn_terminal_obligation(
        &self,
        settlement: &ActiveDirectTurnSettlement,
        response_message_id: Option<&str>,
    ) -> TerminalMutationEstablishment {
        let obligation =
            terminal_obligation(settlement, response_message_id.map(ToString::to_string));
        let repo = self.db.workflow_repository();
        match repo.persist_terminal_obligation(&obligation).await {
            Ok(()) => TerminalMutationEstablishment::Established {
                transcript_generation: None,
            },
            Err(error) => {
                classify_terminal_mutation(
                    &self.db,
                    &phoenix_db::workflow::TerminalEvidenceExpectation::ObligationOnly {
                        conversation_id: settlement.conversation_id.clone(),
                    },
                    &obligation,
                    error.to_string(),
                    None,
                )
                .await
            }
        }
    }

    async fn settle_active_direct_turn(
        &self,
        settlement: &ActiveDirectTurnSettlement,
    ) -> Result<(), String> {
        self.commit_direct_turn_settlement(
            settlement,
            phoenix_core::domain::provider_replay::ProviderReplaySettlement::for_conversation_state(
                &settlement.conversation_id,
                &settlement.state,
            ),
        )
        .await
    }

    async fn settle_interrupted_direct_turn(
        &self,
        settlement: &ActiveDirectTurnSettlement,
    ) -> Result<(), String> {
        self.commit_direct_turn_settlement(
            settlement,
            phoenix_core::domain::provider_replay::ProviderReplaySettlement::Clear {
                conversation_id: settlement.conversation_id.clone(),
            },
        )
        .await
    }

    async fn settle_continuation_direct_turn(
        &self,
        settlement: &ContinuationDirectTurnSettlement,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        let repo = self.db.workflow_repository();
        repo.settle_continuation_direct_turn_atomically(
            &phoenix_db::workflow::AtomicContinuationSettlementInput {
                conversation_id: settlement.message.conversation_id.clone(),
                operation_id: settlement.operation_id.clone(),
                message: settlement.message.clone(),
                completed_state: settlement.state.clone(),
                state_updated_at: settlement.state_updated_at,
                command: direct_turn_terminal_command(
                    &settlement.turn,
                    settlement.terminal.clone(),
                ),
            },
        )
        .await
        .map_err(|error| error.to_string())
    }

    async fn update_message_display_data(
        &self,
        message_id: &str,
        display_data: &Value,
    ) -> Result<i64, String> {
        self.db
            .update_message_display_data(message_id, display_data)
            .await
            .map_err(|e| e.to_string())
    }

    async fn update_tool_message_content(
        &self,
        message_id: &str,
        content: &str,
    ) -> Result<i64, String> {
        self.db
            .update_tool_message_content(message_id, content)
            .await
            .map_err(|e| e.to_string())
    }

    async fn prepare_self_goal_tool(
        &self,
        transcript: &str,
        turn: &ActiveDirectTurn,
        message_id: &str,
        tool_use_id: &str,
        operation: phoenix_core::domain::conversation_goal::SelfGoalOperation,
    ) -> Result<phoenix_core::domain::conversation_goal::PendingSelfGoal, String> {
        let turn_id = i64::try_from(turn.turn_id.0).map_err(|e| e.to_string())?;
        let generation = i64::try_from(turn.generation).map_err(|e| e.to_string())?;
        self.db
            .prepare_self_goal_tool(
                transcript,
                turn_id,
                generation,
                message_id,
                tool_use_id,
                operation,
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn persist_self_goal_round(
        &self,
        checkpoint: &phoenix_db::conversation_goals::round::GoalRoundCheckpoint<'_>,
        replay: Option<&phoenix_core::domain::provider_replay::ProviderReplayUpdate>,
        settlement: Option<&ActiveDirectTurnSettlement>,
    ) -> Result<SelfGoalRoundCommit, String> {
        if let Some(settlement) = settlement {
            let obligation = terminal_obligation(settlement, None);
            self.db
                .persist_goal_tool_round_state_with_terminal_obligation(
                    checkpoint,
                    &obligation,
                    replay,
                )
                .await
                .map(SelfGoalRoundCommit::Terminal)
                .map_err(|e| e.to_string())
        } else if let Some(replay) = replay {
            self.db
                .persist_goal_tool_round_state_and_replay(checkpoint, replay)
                .await
                .map(|committed| SelfGoalRoundCommit::StateProjected(Box::new(committed)))
                .map_err(|e| e.to_string())
        } else {
            self.db
                .persist_goal_tool_round_and_state(checkpoint)
                .await
                .map(|committed| SelfGoalRoundCommit::StateProjected(Box::new(committed)))
                .map_err(|e| e.to_string())
        }
    }

    async fn persist_tool_round_and_state(
        &self,
        conv_id: &str,
        assistant: &crate::db::Message,
        tool_results: &[FinalizedToolResult],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<(), String> {
        self.db
            .persist_tool_round_and_state(conv_id, assistant, tool_results, state, state_updated_at)
            .await
            .map_err(|e| e.to_string())
    }

    async fn persist_tool_round_with_terminal_obligation(
        &self,
        conv_id: &str,
        assistant: &crate::db::Message,
        tool_results: &[FinalizedToolResult],
        settlement: &ActiveDirectTurnSettlement,
    ) -> TerminalMutationEstablishment {
        let obligation = terminal_obligation(settlement, None);
        let mut messages = Vec::with_capacity(1 + tool_results.len());
        messages.push(assistant.clone());
        messages.extend(tool_results.iter().map(|result| result.row().clone()));
        let evidence = phoenix_db::workflow::TerminalEvidenceExpectation::Messages(messages);
        match self
            .db
            .persist_tool_round_with_terminal_obligation(
                conv_id,
                assistant,
                tool_results,
                &obligation,
            )
            .await
        {
            Ok(()) => TerminalMutationEstablishment::Established {
                transcript_generation: None,
            },
            Err(error) => {
                classify_terminal_mutation(
                    &self.db,
                    &evidence,
                    &obligation,
                    error.to_string(),
                    None,
                )
                .await
            }
        }
    }

    async fn persist_sub_agent_results_with_terminal_obligation(
        &self,
        evidence: &TerminalSubAgentEvidence,
        settlement: &ActiveDirectTurnSettlement,
    ) -> TerminalMutationEstablishment {
        let obligation = terminal_obligation(settlement, None);
        let evidence = match evidence {
            TerminalSubAgentEvidence::Update {
                conversation_id,
                message_id,
                content,
                display_data,
            } => phoenix_db::workflow::TerminalEvidenceExpectation::MessageMutation {
                conversation_id: conversation_id.clone(),
                message_id: message_id.clone(),
                content: content.clone(),
                display_data: display_data.clone(),
            },
            TerminalSubAgentEvidence::Insert(message) => {
                phoenix_db::workflow::TerminalEvidenceExpectation::Messages(vec![message.clone()])
            }
        };
        match self
            .db
            .persist_sub_agent_terminal_evidence(&evidence, &obligation)
            .await
        {
            Ok(transcript_generation) => TerminalMutationEstablishment::Established {
                transcript_generation,
            },
            Err(error) => {
                let transcript_generation = if evidence.is_message_mutation() {
                    sqlx::query_scalar(
                        "SELECT transcript_generation FROM conversations WHERE id = ?1",
                    )
                    .bind(evidence.conversation_id())
                    .fetch_optional(self.db.pool())
                    .await
                    .ok()
                    .flatten()
                } else {
                    None
                };
                classify_terminal_mutation(
                    &self.db,
                    &evidence,
                    &obligation,
                    error.to_string(),
                    transcript_generation,
                )
                .await
            }
        }
    }
}

pub(super) fn terminal_obligation(
    settlement: &ActiveDirectTurnSettlement,
    response_message_id: Option<String>,
) -> phoenix_db::workflow::DirectTurnTerminalObligationInput {
    let terminal = match &settlement.terminal {
        ActiveDirectTurnTerminal::Completed => phoenix_workflow::TurnTerminal::Completed,
        ActiveDirectTurnTerminal::Cancelled => phoenix_workflow::TurnTerminal::Cancelled,
        ActiveDirectTurnTerminal::CancelledWithSource { source } => {
            phoenix_workflow::TurnTerminal::CancelledWithSource { source: *source }
        }
        ActiveDirectTurnTerminal::Failed { reason } => phoenix_workflow::TurnTerminal::Failed {
            reason: reason.clone(),
        },
    };
    phoenix_db::workflow::DirectTurnTerminalObligationInput {
        turn_id: settlement.turn.turn_id,
        expected_generation: settlement.turn.generation,
        terminal,
        projection: phoenix_db::workflow::PersistedConversationProjection {
            state: settlement.state.clone(),
            state_updated_at: settlement.state_updated_at,
        },
        response_message_id,
    }
}

async fn classify_terminal_mutation(
    db: &crate::db::Database,
    evidence: &phoenix_db::workflow::TerminalEvidenceExpectation,
    obligation: &phoenix_db::workflow::DirectTurnTerminalObligationInput,
    command_error: String,
    _transcript_generation: Option<i64>,
) -> TerminalMutationEstablishment {
    let repo = db.workflow_repository();
    match repo
        .probe_exact_terminal_evidence(evidence, obligation)
        .await
    {
        Ok(phoenix_db::workflow::TerminalEvidenceProbe::Established {
            transcript_generation,
        }) => TerminalMutationEstablishment::Established {
            transcript_generation,
        },
        Ok(phoenix_db::workflow::TerminalEvidenceProbe::Retired) => {
            TerminalMutationEstablishment::Retired
        }
        Ok(phoenix_db::workflow::TerminalEvidenceProbe::KnownNotCommitted) => {
            TerminalMutationEstablishment::KnownNotCommitted(command_error)
        }
        Ok(phoenix_db::workflow::TerminalEvidenceProbe::Incomplete) => {
            TerminalMutationEstablishment::Unclassifiable(format!(
                "terminal evidence command failed: {command_error}; exact evidence is incomplete"
            ))
        }
        Err(probe_error) => TerminalMutationEstablishment::Unclassifiable(format!(
            "terminal evidence command failed: {command_error}; exact probe failed: {probe_error}"
        )),
    }
}

fn direct_turn_local_authority(
    authority: &phoenix_core::domain::sm_event::DirectTurnAttemptAuthority,
) -> phoenix_db::LocalAttemptAuthority {
    use phoenix_workflow::{
        AttemptId, EffectId, Generation, ProcessIncarnation, Version, WorkflowId,
    };

    phoenix_db::LocalAttemptAuthority {
        workflow_id: WorkflowId(authority.workflow_id.0),
        declared_workflow_version: Version(authority.declared_workflow_version.0),
        generation: Generation(authority.generation.0),
        effect_id: EffectId(authority.effect_id.0),
        attempt_id: AttemptId(authority.attempt_id.0),
        process_incarnation: ProcessIncarnation(authority.process_incarnation.0),
    }
}

#[async_trait]
impl StateStore for DatabaseStorage {
    async fn uses_supplied_project_checkouts(&self, conversation_id: &str) -> Result<bool, String> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversations c JOIN work_scopes s ON s.id=c.work_scope_id JOIN product_creation_projects p ON p.request_id=s.project_mapping_request_id JOIN managed_project_members m ON m.request_id=p.request_id WHERE c.id=?1 AND p.git_policy='direct')")
            .bind(conversation_id).fetch_one(self.db.pool()).await.map_err(|error| error.to_string())
    }

    async fn establish_unactivated_sub_agent_membership(
        &self,
        membership: &phoenix_db::UnactivatedSubAgentMembership,
        state_updated_at: DateTime<Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<ConvState, String>> {
        match self
            .db
            .establish_unactivated_sub_agent_membership(membership, state_updated_at)
            .await
        {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(
                    result.map_err(|error| error.to_string()),
                )
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified
            }
        }
    }
    async fn record_execution_cancel(&self, conversation_id: &str) -> Result<(), String> {
        sqlx::query("INSERT INTO execution_cancel_observations(conversation_id) VALUES (?1) ON CONFLICT DO NOTHING")
            .bind(conversation_id).execute(self.db.pool()).await.map_err(|error| error.to_string())?;
        Ok(())
    }

    async fn update_state(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<(), String> {
        self.db
            .update_conversation_state_at(conv_id, state, state_updated_at)
            .await
            .map_err(|e| e.to_string())
    }

    async fn update_state_and_record_sub_agent_terminal(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        cause: SubAgentTerminalCause,
        terminal_at: DateTime<Utc>,
        allocate_sequence: phoenix_db::ReceiptSequence<'_>,
    ) -> Result<Option<crate::db::Message>, String> {
        match self
            .db
            .record_sub_agent_terminal_with_receipt(
                conv_id,
                state,
                state_updated_at,
                cause,
                terminal_at,
                allocate_sequence,
            )
            .await
        {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                result.map_err(|error| error.to_string())
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => Err(
                "FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: child terminal state and lifecycle fact commit could not be classified".to_string(),
            ),
        }
    }

    async fn update_state_and_accept_sub_agent(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        child_conversation_id: &str,
        accepted_at: DateTime<Utc>,
    ) -> Result<(), String> {
        match self
            .db
            .update_parent_state_and_accept_sub_agent(
                conv_id,
                state,
                state_updated_at,
                child_conversation_id,
                accepted_at,
            )
            .await
        {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                result.map(|_| ()).map_err(|error| error.to_string())
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => Err(
                "FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: parent state and sub-agent acceptance commit could not be classified".to_string(),
            ),
        }
    }

    async fn get_state(&self, conv_id: &str) -> Result<ConvState, String> {
        let conv = self
            .db
            .get_conversation(conv_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok(conv.state)
    }

    async fn get_state_snapshot(&self, conv_id: &str) -> Result<PersistedStateSnapshot, String> {
        let conv = self
            .db
            .get_conversation(conv_id)
            .await
            .map_err(|error| error.to_string())?;
        Ok(PersistedStateSnapshot {
            state: conv.state,
            state_updated_at: conv.state_updated_at,
        })
    }

    async fn begin_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
        message: &crate::db::Message,
        awaiting_state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        self.db
            .begin_continuation(
                conv_id,
                operation_id,
                message,
                awaiting_state,
                state_updated_at,
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn recover_continuation_start(
        &self,
        settlement: &ContinuationStartRecoverySettlement,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        if let (Some(turn), Some(terminal)) = (&settlement.turn, &settlement.terminal) {
            let repo = self.db.workflow_repository();
            repo.settle_failed_continuation_start_atomically(
                &phoenix_db::workflow::AtomicContinuationSettlementInput {
                    conversation_id: settlement.message.conversation_id.clone(),
                    operation_id: settlement.operation_id.clone(),
                    message: settlement.message.clone(),
                    completed_state: settlement.state.clone(),
                    state_updated_at: settlement.state_updated_at,
                    command: direct_turn_terminal_command(turn, terminal.clone()),
                },
            )
            .await
            .map_err(|error| error.to_string())
        } else {
            self.db
                .recover_continuation_start(
                    &settlement.message.conversation_id,
                    &settlement.operation_id,
                    &settlement.message,
                    &settlement.state,
                    settlement.state_updated_at,
                )
                .await
                .map_err(|error| error.to_string())
        }
    }

    async fn commit_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
        message: &crate::db::Message,
        completed_state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        self.db
            .commit_continuation(
                conv_id,
                operation_id,
                message,
                completed_state,
                state_updated_at,
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn persist_approved_task_authority(
        &self,
        conv_id: &str,
        approval: &phoenix_core::task_handoff::TaskApprovalHandoffData,
    ) -> Result<(), String> {
        self.db
            .persist_approved_task_authority(conv_id, approval)
            .await
            .map_err(|e| e.to_string())
    }

    async fn persist_approved_task_authority_and_state(
        &self,
        conv_id: &str,
        approval: &phoenix_core::task_handoff::TaskApprovalHandoffData,
        approval_message: &crate::db::Message,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<crate::db::LocalAuthorityResult<()>, String> {
        self.db
            .persist_approved_task_authority_and_state(
                conv_id,
                approval,
                approval_message,
                state,
                state_updated_at,
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn approved_task_for_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
    ) -> Result<Option<phoenix_core::task_handoff::ApprovedTaskSnapshot>, String> {
        self.db
            .approved_task_for_continuation(conv_id, operation_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn get_approved_task_objective(
        &self,
        conv_id: &str,
    ) -> Result<Option<phoenix_core::task_handoff::ApprovedTaskSnapshot>, String> {
        self.db
            .get_approved_task_objective(conv_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn get_conversation_mode(&self, conv_id: &str) -> Result<ConvMode, String> {
        let conv = self
            .db
            .get_conversation(conv_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok(conv.conv_mode)
    }

    async fn update_conversation_cwd_recovery_only(
        &self,
        conv_id: &str,
        cwd: &str,
    ) -> Result<(), String> {
        self.db
            .update_conversation_cwd_recovery_only(conv_id, cwd)
            .await
            .map_err(|e| e.to_string())
    }

    async fn get_clear_watermark(&self, conv_id: &str) -> Result<i64, String> {
        self.db
            .get_clear_watermark(conv_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn set_clear_watermark(&self, conv_id: &str, watermark: i64) -> Result<(), String> {
        self.db
            .update_clear_watermark(conv_id, watermark)
            .await
            .map_err(|e| e.to_string())
    }

    async fn get_last_turn_prompt_tokens(&self, conv_id: &str) -> Result<Option<i64>, String> {
        self.db
            .get_last_turn_prompt_tokens(conv_id)
            .await
            .map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_tool_availability(
        &self,
        conversation_id: &str,
        route_key: &str,
        anchor_message_id: Option<&str>,
        live_definitions: &[phoenix_llm::ToolDefinition],
        callable_names: &std::collections::BTreeSet<String>,
        visible_messages: &[phoenix_core::domain::tool_availability::ToolPolicyMessage],
        historical_tool_references: &[(String, String)],
        discovery_mode: phoenix_core::domain::tool_discovery::ToolDiscoveryMode,
    ) -> Result<phoenix_core::domain::tool_availability::ToolAvailability, String> {
        self.db
            .prepare_tool_availability(
                conversation_id,
                route_key,
                anchor_message_id,
                live_definitions,
                callable_names,
                visible_messages,
                historical_tool_references,
                discovery_mode,
            )
            .await
            .map_err(|error| error.to_string())
    }
    async fn load_tool_search_catalog(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<phoenix_llm::ToolDefinition>, String> {
        self.db
            .load_tool_search_catalog(conversation_id)
            .await
            .map_err(|error| error.to_string())
    }
    async fn load_tool_admission_policy(
        &self,
        conversation_id: &str,
    ) -> Result<phoenix_core::domain::tool_availability::ToolAvailability, String> {
        self.db
            .load_tool_admission_policy(conversation_id)
            .await
            .map_err(|error| error.to_string())
    }

    fn tool_preparation_admission(&self) -> Option<Arc<tokio::sync::Semaphore>> {
        Some(self.db.tool_preparation_admission())
    }
    async fn load_output_replay_state(
        &self,
        conversation_id: &str,
    ) -> Result<Vec<phoenix_core::domain::responses_replay::ProviderResponseSet>, String> {
        self.db
            .load_output_replay_state(conversation_id)
            .await
            .map_err(|error| error.to_string())
    }
    async fn load_provider_replay_state(
        &self,
        conversation_id: &str,
    ) -> Result<Option<phoenix_core::domain::provider_replay::AnthropicReplayPayload>, String> {
        self.db
            .load_provider_replay_state(conversation_id)
            .await
            .map_err(|error| error.to_string())
    }
    async fn update_state_and_provider_replay(
        &self,
        conversation_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        update: &phoenix_core::domain::provider_replay::ProviderReplayUpdate,
    ) -> Result<(), String> {
        self.db
            .update_state_and_replay(conversation_id, state, state_updated_at, update)
            .await
            .map_err(|error| error.to_string())
    }
    #[allow(clippy::too_many_arguments)]
    async fn persist_tool_round_state_and_provider_replay(
        &self,
        conversation_id: &str,
        assistant: &Message,
        tool_results: &[FinalizedToolResult],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        update: &phoenix_core::domain::provider_replay::ProviderReplayUpdate,
    ) -> Result<(), String> {
        self.db
            .persist_tool_round_state_and_replay(
                conversation_id,
                assistant,
                tool_results,
                state,
                state_updated_at,
                update,
            )
            .await
            .map_err(|error| error.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_and_clear_provider_replay_with_origin(
        &self,
        message_id: &str,
        conversation_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        origin: &phoenix_core::domain::db_schema::InputOrigin,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
        hosted_discovered_tools: &[String],
    ) -> Result<Message, String> {
        self.db
            .add_message_and_clear_provider_replay_with_hosted_discovery(
                message_id,
                conversation_id,
                sequence_id,
                content,
                display_data,
                usage_data,
                origin,
                state,
                state_updated_at,
                hosted_discovered_tools,
            )
            .await
            .map_err(|error| error.to_string())
    }

    #[allow(clippy::too_many_arguments)] // typed immutable turn facts cross the storage boundary together
    async fn insert_turn_usage(
        &self,
        conversation_id: &str,
        root_conversation_id: &str,
        model: &str,
        effective_effort: phoenix_core::domain::llm_types::EffectiveEffort,
        service_tier: phoenix_core::domain::llm_types::ServiceTier,
        usage: &phoenix_llm::Usage,
        first_byte_at: Option<chrono::DateTime<chrono::Utc>>,
        attempt: Option<&phoenix_core::domain::llm_types::UsageAttempt>,
        access_plan: Option<&str>,
    ) -> Result<(), String> {
        self.db
            .insert_turn_usage(
                conversation_id,
                root_conversation_id,
                model,
                effective_effort,
                service_tier,
                usage,
                first_byte_at,
                attempt,
                access_plan,
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn insert_request_capacity_plan(
        &self,
        plan: &phoenix_core::domain::request_capacity::RequestCapacityPlan,
    ) -> Result<(), String> {
        self.db
            .insert_request_capacity_plan(plan)
            .await
            .map_err(|e| e.to_string())
    }

    async fn upsert_llm_request_metrics(
        &self,
        metrics: &phoenix_llm::LlmAttemptMetrics,
        access_plan: Option<&str>,
    ) -> Result<(), String> {
        self.db
            .upsert_llm_request_metrics(metrics, access_plan)
            .await
            .map_err(|e| e.to_string())
    }

    async fn load_steering_entries(
        &self,
        conv_id: &str,
    ) -> Result<Vec<phoenix_core::domain::sm_event::SteerEntry>, String> {
        self.db
            .get_steering_queue(conv_id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn commit_steering_drain(
        &self,
        conv_id: &str,
        messages: &[crate::db::Message],
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Result<Vec<crate::db::SteeringDrainMessageStatus>, String> {
        self.db
            .commit_steering_drain(conv_id, messages, state, state_updated_at)
            .await
            .map_err(|e| e.to_string())
    }
}

/// Adapter to use `ModelRegistry` as `LlmClient`
pub struct RegistryLlmClient {
    registry: Arc<ModelRegistry>,
    route: RegistryLlmRoute,
}

enum RegistryLlmRoute {
    Persisted {
        model_id: String,
        /// `None` when no plan served the model at runtime build: every request
        /// fails as unavailable instead of falling back to some other route.
        access_plan: Option<String>,
    },
    NamedExact(phoenix_llm::RouteId),
}

impl RegistryLlmRoute {
    fn model_id(&self) -> &str {
        match self {
            Self::Persisted { model_id, .. } => model_id,
            Self::NamedExact(route) => &route.model,
        }
    }

    fn access_plan(&self) -> Option<&str> {
        match self {
            Self::Persisted { access_plan, .. } => access_plan.as_deref(),
            Self::NamedExact(route) => Some(route.plan.as_str()),
        }
    }
}

impl RegistryLlmClient {
    pub fn new(
        registry: Arc<ModelRegistry>,
        model_id: String,
        access_plan: Option<String>,
    ) -> Self {
        Self {
            registry,
            route: RegistryLlmRoute::Persisted {
                model_id,
                access_plan,
            },
        }
    }

    pub(super) fn for_exact_named_route(
        registry: Arc<ModelRegistry>,
        route: phoenix_llm::RouteId,
    ) -> Self {
        Self {
            registry,
            route: RegistryLlmRoute::NamedExact(route),
        }
    }

    fn completion_service(&self) -> Result<Arc<dyn phoenix_llm::LlmService>, LlmError> {
        match &self.route {
            RegistryLlmRoute::NamedExact(route) => self
                .registry
                .get_exact_named_execution_service(route)
                .ok_or_else(|| pinned_route_unavailable(route)),
            RegistryLlmRoute::Persisted { .. } => self.service(),
        }
    }

    fn service(&self) -> Result<Arc<dyn phoenix_llm::LlmService>, LlmError> {
        if let RegistryLlmRoute::NamedExact(route) = &self.route {
            return match self.registry.exact_named_execution_route(route) {
                Some(
                    phoenix_llm::ExactNamedExecutionRoute::Ready(service)
                    | phoenix_llm::ExactNamedExecutionRoute::Pending(service),
                ) => Ok(service),
                None => Err(pinned_route_unavailable(route)),
            };
        }
        let model = self.route.model_id();
        let Some(plan) = self.route.access_plan() else {
            // Recoverable: a plan may start serving the model (e.g. after sign-in).
            return Err(LlmError::network(format!(
                "Model '{model}' is unavailable: no access plan serves it"
            )));
        };
        self.registry
            .get_execution_service(model, plan)
            .ok_or_else(|| {
                let available = self.registry.plans_for_model(model);
                let mut message =
                    format!("Model '{model}' is unavailable via access plan '{plan}'");
                if !available.is_empty() {
                    message.push_str("; available via: ");
                    message.push_str(
                        &available
                            .iter()
                            .map(phoenix_llm::AccessPlanName::as_str)
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
                LlmError::invalid_request(message)
            })
    }
}

#[async_trait]
impl LlmClient for RegistryLlmClient {
    fn has_exact_named_route(&self) -> bool {
        matches!(self.route, RegistryLlmRoute::NamedExact(_))
    }

    fn max_input_tokens(&self) -> Option<usize> {
        self.service()
            .ok()
            .and_then(|service| service.max_input_tokens())
    }

    fn tool_discovery_mode(
        &self,
    ) -> Result<phoenix_core::domain::tool_discovery::ToolDiscoveryMode, LlmError> {
        self.service().map(|service| service.tool_discovery_mode())
    }
    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError> {
        let exact_named_route = match &self.route {
            RegistryLlmRoute::NamedExact(route) => {
                Some((Arc::clone(&self.registry), route.clone()))
            }
            RegistryLlmRoute::Persisted { .. } => None,
        };
        Ok(Arc::new(FrozenServiceClient {
            service: self.service()?,
            exact_named_route,
            connection_id: self.route.access_plan().map(str::to_owned),
        }))
    }

    fn continuation_route_key(&self) -> Result<String, LlmError> {
        self.service()
            .map(|service| service.continuation_route_key())
    }

    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let llm = self.completion_service()?;
        llm.complete(request).await
    }

    async fn complete_streaming(
        &self,
        request: &LlmRequest,
        chunk_tx: &tokio::sync::mpsc::Sender<phoenix_llm::TokenChunk>,
    ) -> Result<LlmResponse, LlmError> {
        let llm = self.completion_service()?;
        llm.complete_streaming(request, chunk_tx).await
    }

    fn model_id(&self) -> &str {
        self.route.model_id()
    }

    fn continuation_request_limits(&self) -> phoenix_llm::ContinuationRequestLimits {
        self.service().map_or(
            phoenix_llm::ContinuationRequestLimits::TokenWindowOnly,
            |llm| llm.continuation_request_limits(),
        )
    }
}

fn pinned_route_unavailable(route: &phoenix_llm::RouteId) -> LlmError {
    LlmError::invalid_request(format!(
        "Named Coordinator pinned model '{}' is unavailable via access plan '{}'",
        route.model,
        route.plan.as_str()
    ))
}

struct FrozenServiceClient {
    connection_id: Option<String>,
    service: Arc<dyn phoenix_llm::LlmService>,
    exact_named_route: Option<(Arc<ModelRegistry>, phoenix_llm::RouteId)>,
}

impl FrozenServiceClient {
    fn dispatch_ready(&self) -> Result<bool, LlmError> {
        use phoenix_llm::ExactNamedExecutionRoute;

        let Some((registry, route)) = &self.exact_named_route else {
            return Ok(true);
        };
        match registry.exact_named_execution_route(route) {
            Some(ExactNamedExecutionRoute::Ready(service))
                if Arc::ptr_eq(&service, &self.service) =>
            {
                Ok(true)
            }
            Some(ExactNamedExecutionRoute::Pending(service))
                if Arc::ptr_eq(&service, &self.service) =>
            {
                Ok(false)
            }
            _ => Err(pinned_route_unavailable(route)),
        }
    }

    fn check_dispatch(&self) -> Result<(), LlmError> {
        if self.dispatch_ready()? {
            return Ok(());
        }
        let (_, route) = self
            .exact_named_route
            .as_ref()
            .expect("only exact named routes wait");
        Err(pinned_route_unavailable(route))
    }
}

#[async_trait]
impl LlmClient for FrozenServiceClient {
    fn has_exact_named_route(&self) -> bool {
        self.exact_named_route.is_some()
    }

    async fn await_initial_named_listing(&self) -> Result<(), LlmError> {
        if self.dispatch_ready()? {
            return Ok(());
        }
        let result = phoenix_time::timer::timeout(std::time::Duration::from_secs(15), async {
            loop {
                phoenix_time::timer::sleep(std::time::Duration::from_millis(100)).await;
                if self.dispatch_ready()? {
                    return Ok(());
                }
            }
        })
        .await;
        result.unwrap_or_else(|_| Err(LlmError::invalid_request("Initial listing did not confirm the pinned Named Coordinator route; retry after the catalog has loaded")))
    }

    fn max_input_tokens(&self) -> Option<usize> {
        self.service.max_input_tokens()
    }

    fn tool_discovery_mode(
        &self,
    ) -> Result<phoenix_core::domain::tool_discovery::ToolDiscoveryMode, LlmError> {
        Ok(self.service.tool_discovery_mode())
    }
    async fn count_input(
        &self,
        request: &LlmRequest,
    ) -> Result<Option<phoenix_llm::ProviderInputCount>, LlmError> {
        if !self.dispatch_ready()? {
            return Ok(None);
        }
        self.service.count_input(request).await
    }
    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError> {
        Ok(self)
    }

    fn diagnostic_route(
        &self,
    ) -> (
        phoenix_core::domain::request_capacity::SafeRouteClass,
        Option<String>,
    ) {
        (
            self.service.diagnostic_route_class(),
            self.connection_id.clone(),
        )
    }

    fn continuation_route_key(&self) -> Result<String, LlmError> {
        Ok(self.service.continuation_route_key())
    }

    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        self.check_dispatch()?;
        self.service.complete(request).await
    }

    async fn complete_streaming(
        &self,
        request: &LlmRequest,
        chunk_tx: &tokio::sync::mpsc::Sender<phoenix_llm::TokenChunk>,
    ) -> Result<LlmResponse, LlmError> {
        self.check_dispatch()?;
        self.service.complete_streaming(request, chunk_tx).await
    }

    fn model_id(&self) -> &str {
        self.service.model_id()
    }

    fn continuation_request_limits(&self) -> phoenix_llm::ContinuationRequestLimits {
        self.service.continuation_request_limits()
    }
}

pub struct ToolRegistryExecutor {
    policy: ToolExecutionPolicy,
}

enum ToolExecutionPolicy {
    NoTools,
    #[cfg(all(test, unix))]
    PrivateProject(Box<PrivateProjectToolExecutor>),
    #[cfg(unix)]
    ManagedProject(Box<PrivateProjectToolExecutor>),
    Registry(Box<RegistryToolExecutor>),
    Named(Box<NamedCoordinatorToolExecutor>),
}

#[cfg(unix)]
pub(super) struct PrivateProjectToolExecutor {
    manager: std::sync::Weak<super::RuntimeManager>,
    conversation_id: String,
    identity: Arc<()>,
    #[cfg(test)]
    patch: RegistryToolExecutor,
}

#[cfg(unix)]
impl PrivateProjectToolExecutor {
    #[allow(clippy::too_many_lines)]
    pub(super) async fn current(
        &self,
        turn_id: Option<u64>,
        cwd: Option<&std::path::Path>,
    ) -> Result<String, String> {
        let manager = self
            .manager
            .upgrade()
            .ok_or("private Project manager unavailable")?;
        let registration = manager
            .private_followup_dispatch
            .lock()
            .await
            .get(&self.conversation_id)
            .cloned()
            .ok_or("private Project binding missing")?;
        if registration.dispatched_authority.is_none()
            || !Arc::ptr_eq(&self.identity, &registration.identity)
            || turn_id.is_some_and(|id| id != registration.turn_id)
        {
            return Err("private Project binding mismatch".into());
        }
        let authority = registration
            .dispatched_authority
            .as_ref()
            .ok_or("private Project attempt missing")?;
        if !manager
            .db()
            .workflow_repository()
            .adopted_direct_turn_attempt_is_active(
                phoenix_workflow::TurnAuthorityId(registration.turn_id),
                authority,
            )
            .await
            .map_err(|error| error.to_string())?
        {
            return Err("private Project adopted attempt is no longer active".into());
        }
        manager
            .require_private_followup_turn(
                &self.conversation_id,
                registration.turn_id,
                &registration.message_id,
            )
            .await?;
        let marked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM private_project_followup_turns WHERE turn_id = ?1)",
        )
        .bind(i64::try_from(registration.turn_id).map_err(|e| e.to_string())?)
        .fetch_one(manager.db().pool())
        .await
        .map_err(|e| e.to_string())?;
        if !marked {
            return Err("private Project durable marker missing".into());
        }
        let is_latest: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM durable_turns t WHERE t.turn_id = ?1 AND t.conversation_id = ?2 AND t.canonical_message_id = (SELECT message_id FROM messages WHERE conversation_id = ?2 AND message_type IN ('user', 'skill') ORDER BY sequence_id DESC LIMIT 1))",
        ).bind(i64::try_from(registration.turn_id).map_err(|e| e.to_string())?).bind(&self.conversation_id).fetch_one(manager.db().pool()).await.map_err(|e| e.to_string())?;
        if !is_latest
            || manager
                .db()
                .has_steering_entries(&self.conversation_id)
                .await
                .map_err(|e| e.to_string())?
        {
            return Err("private Project execution was superseded by steering".into());
        }
        manager
            .verify_private_project(&self.conversation_id, &registration.request_id)
            .await?;
        #[cfg(test)]
        if let Some(fixture) = &registration.fixture_authority {
            let verified_workspace = manager
                .db()
                .verify_published_project_workspace_for_qualification(&registration.request_id)
                .await
                .map_err(|error| error.to_string())?;
            fixture
                .resolve(manager.db(), &registration.request_id, &verified_workspace)
                .await?;
        }
        if let Some(cwd) = cwd {
            let conversation = manager
                .db()
                .get_conversation(&self.conversation_id)
                .await
                .map_err(|e| e.to_string())?;
            if cwd != std::path::Path::new(&conversation.cwd) {
                return Err("private Project execution workspace changed".into());
            }
        }
        let runtimes = manager.runtimes.read().await;
        let handle = runtimes
            .get(&self.conversation_id)
            .ok_or("private Project runtime unavailable")?;
        if !Arc::ptr_eq(&handle.identity, &self.identity)
            || handle.private_project_request.as_deref() != Some(registration.request_id.as_str())
            || handle.event_tx.is_closed()
            || handle.private_project_gate.is_none()
        {
            return Err("private Project runtime changed".into());
        }
        super::require_reusable_project_gate(handle.private_project_gate.as_ref())?;
        Ok(registration.request_id)
    }
}

#[cfg(unix)]
type ManagedRecoveryRow = (i64, String, String, String, String, String, String, String);

#[cfg(unix)]
fn resolve_managed_checkout<'a>(
    roots: &'a [phoenix_db::ManagedProjectRoot],
    name: &str,
) -> Result<&'a phoenix_db::ManagedProjectRoot, String> {
    let mut matching = roots.iter().filter(|root| {
        let source = match root {
            phoenix_db::ManagedProjectRoot::Checkout { source, .. }
            | phoenix_db::ManagedProjectRoot::Shared { source, .. } => source,
        };
        source.file_name().and_then(std::ffi::OsStr::to_str) == Some(name)
    });
    let root = matching.next().ok_or("unknown checkout name")?;
    if matching.next().is_some() {
        return Err("ambiguous checkout name".into());
    }
    if !matches!(root, phoenix_db::ManagedProjectRoot::Checkout { .. }) {
        return Err("shared folder is not a managed checkout".into());
    }
    Ok(root)
}

#[cfg(all(test, unix))]
#[test]
fn managed_checkout_selection_rejects_shared_and_colliding_basenames() {
    use phoenix_db::ManagedProjectRoot;
    let checkout = |ordinal, source: &str| ManagedProjectRoot::Checkout {
        ordinal,
        source: source.into(),
        identity: phoenix_db::project_root_observation::CheckoutIdentity {
            checkout: "checkout".into(),
            git_dir: "git".into(),
            common_dir: "common".into(),
        },
    };
    let shared = |source: &str| ManagedProjectRoot::Shared {
        ordinal: 2,
        source: source.into(),
        identity: "shared".into(),
    };
    let roots = [
        checkout(0, "/sources/first"),
        checkout(1, "/sources/second"),
        shared("/sources/shared"),
    ];
    assert_eq!(
        resolve_managed_checkout(&roots, "first").unwrap().ordinal(),
        0
    );
    assert_eq!(
        resolve_managed_checkout(&roots, "second")
            .unwrap()
            .ordinal(),
        1
    );
    assert!(resolve_managed_checkout(&roots, "").is_err());
    assert!(resolve_managed_checkout(&roots, "unknown").is_err());
    assert!(resolve_managed_checkout(&roots, "shared").is_err());
    let roots = [
        checkout(0, "/a/same"),
        checkout(1, "/b/same"),
        shared("/sources/shared"),
    ];
    assert!(resolve_managed_checkout(&roots, "same").is_err());
    let roots = [
        checkout(0, "/a/same"),
        checkout(1, "/sources/second"),
        shared("/b/same"),
    ];
    assert!(resolve_managed_checkout(&roots, "same").is_err());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod project_inspection;

#[cfg(unix)]
fn project_inspection_available() -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        crate::tools::managed_project_files::inspect::available()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

#[cfg(unix)]
fn managed_definitions() -> Vec<phoenix_llm::ToolDefinition> {
    managed_definitions_for(project_inspection_available())
}

#[cfg(unix)]
fn managed_definitions_for(inspection: bool) -> Vec<phoenix_llm::ToolDefinition> {
    [
        ("managed_list", "List visible entries in one directory of the explicitly selected Project checkout. Use an empty directory for the checkout root.", serde_json::json!({"type":"object","properties":{"checkout":{"type":"string"},"directory":{"type":"string"}},"required":["checkout","directory"],"additionalProperties":false})),
        ("managed_read", if inspection { "Read bounded UTF-8 text at a checkout-relative path from the explicitly selected Project checkout." } else { "Read a UTF-8 root-level file from the explicitly selected managed checkout." }, serde_json::json!({"type":"object","properties":{"checkout":{"type":"string"},"name":{"type":"string"}},"required":["checkout","name"],"additionalProperties":false})),
        ("managed_create", "Create a new UTF-8 root-level file in the explicitly selected managed checkout; existing paths are never overwritten.", serde_json::json!({"type":"object","properties":{"checkout":{"type":"string"},"name":{"type":"string"},"content":{"type":"string"}},"required":["checkout","name","content"],"additionalProperties":false})),
        ("managed_edit", "Edit an existing UTF-8 root-level file in the explicitly selected managed checkout using its exact previously read content; displaced content is retained privately. The replacement is owner-only (original owner permission bits retained; e.g. 0644 becomes 0600 and 0755 becomes 0700); unsupported ownership, permissions or extended metadata are refused; Darwin OS-managed provenance is allowed, not copied.", serde_json::json!({"type":"object","properties":{"checkout":{"type":"string"},"name":{"type":"string"},"expected":{"type":"string"},"content":{"type":"string"}},"required":["checkout","name","expected","content"],"additionalProperties":false})),
        ("managed_recovery", "List retained or uncertain managed edits, including server-side identity verification guidance. Pass the last sequence to continue.", serde_json::json!({"type":"object","properties":{"after":{"type":"integer","minimum":0}},"additionalProperties":false})),
    ].into_iter().filter(|(name, ..)| inspection || *name != "managed_list").map(|(name, description, input_schema)| phoenix_llm::ToolDefinition { name: name.into(), description: description.into(), input_schema, defer_loading: false }).collect()
}

#[cfg(unix)]
fn requests_checkout_inspection(name: &str, input: &serde_json::Value) -> bool {
    name == "managed_list"
        || name == "managed_read"
            && input
                .get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|path| path.contains('/'))
}

#[cfg(all(test, unix))]
#[test]
fn unavailable_inspection_advertises_only_legacy_project_file_reads() {
    let unavailable = managed_definitions_for(false);
    let available = managed_definitions_for(true);
    let legacy = unavailable
        .iter()
        .find(|d| d.name == "managed_read")
        .unwrap();
    let nested = available.iter().find(|d| d.name == "managed_read").unwrap();
    assert!(legacy.description.contains("root-level"));
    assert!(nested.description.contains("checkout-relative"));
    assert_eq!(legacy.input_schema, nested.input_schema);
    assert!(!unavailable.iter().any(|d| d.name == "managed_list"));
    assert!(available.iter().any(|d| d.name == "managed_list"));
    assert!(!requests_checkout_inspection(
        "managed_read",
        &serde_json::json!({"name":"lib.rs"})
    ));
    assert!(requests_checkout_inspection(
        "managed_read",
        &serde_json::json!({"name":"src/lib.rs"})
    ));
    assert!(requests_checkout_inspection(
        "managed_list",
        &serde_json::json!({"directory":""})
    ));
    assert!(!requests_checkout_inspection(
        "managed_edit",
        &serde_json::json!({"name":"src/lib.rs"})
    ));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedListInput {
    checkout: String,
    directory: String,
}

#[cfg(unix)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedReadInput {
    checkout: String,
    name: String,
}

#[cfg(unix)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedCreateInput {
    checkout: String,
    name: String,
    content: String,
}

#[cfg(unix)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedEditInput {
    checkout: String,
    name: String,
    expected: String,
    content: String,
}

#[cfg(unix)]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedRecoveryInput {
    after: Option<i64>,
}

#[cfg(unix)]
fn managed_read_authorized(
    expected: &phoenix_db::LocalAttemptAuthority,
    observed: Option<&phoenix_db::LocalAttemptAuthority>,
    live: bool,
) -> bool {
    observed == Some(expected) && live
}

#[cfg(all(test, unix))]
#[test]
fn managed_read_discards_stale_or_reclaimed_attempt() {
    let old = phoenix_db::LocalAttemptAuthority {
        workflow_id: phoenix_workflow::WorkflowId(1),
        declared_workflow_version: phoenix_workflow::Version(2),
        generation: phoenix_workflow::Generation(3),
        effect_id: phoenix_workflow::EffectId(4),
        attempt_id: phoenix_workflow::AttemptId(5),
        process_incarnation: phoenix_workflow::ProcessIncarnation(6),
    };
    let mut reclaimed = old.clone();
    reclaimed.attempt_id = phoenix_workflow::AttemptId(7);
    assert!(managed_read_authorized(&old, Some(&old), true));
    assert!(!managed_read_authorized(&old, Some(&old), false));
    assert!(!managed_read_authorized(&old, Some(&reclaimed), true));
    assert!(!managed_read_authorized(&old, None, true));
}

#[cfg(unix)]
struct ManagedEffectAuthority {
    fence: Arc<crate::runtime::FatalLocalAuthorityFence>,
    owner: Arc<crate::runtime::AdmittedOperation>,
    resolved: bool,
}

#[cfg(unix)]
#[derive(Debug)]
enum ManagedEffectError {
    Ordinary(String),
    Fatal,
}

#[cfg(unix)]
impl From<String> for ManagedEffectError {
    fn from(message: String) -> Self {
        Self::Ordinary(message)
    }
}

#[cfg(unix)]
impl From<&str> for ManagedEffectError {
    fn from(message: &str) -> Self {
        Self::Ordinary(message.to_owned())
    }
}

#[cfg(unix)]
impl ManagedEffectAuthority {
    fn finish<T>(mut self, result: Result<T, ManagedEffectError>) -> Result<T, ManagedEffectError> {
        self.resolved = true;
        result
    }

    fn established<T>(
        &self,
        result: phoenix_db::workflow::LocalAuthorityResult<T>,
    ) -> Result<T, ManagedEffectError> {
        match result {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(value) => Ok(value),
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                self.fence.close("managed_file_effect_unclassified");
                Err(ManagedEffectError::Fatal)
            }
        }
    }
}

#[cfg(unix)]
impl Drop for ManagedEffectAuthority {
    fn drop(&mut self) {
        if !self.resolved {
            self.fence.close("managed_file_effect_owner_lost");
        }
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn managed_effect_unclassified_detached_owner_drains_without_waiter() {
    let fence = crate::runtime::FatalLocalAuthorityFence::new();
    let custody = ManagedEffectAuthority {
        owner: Arc::new(fence.try_acquire().unwrap()),
        fence: Arc::clone(&fence),
        resolved: false,
    };
    let conversation = Arc::new(tokio::sync::Mutex::new(()));
    let guard = Arc::clone(&conversation).lock_owned().await;
    let (dispatch_tx, dispatch_rx) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        let _guard = guard;
        dispatch_rx.await.unwrap();
        let result = custody
            .established::<()>(phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified);
        custody.finish(result)
    });
    let waiter = tokio::spawn(async move {
        let _ = worker.await;
    });
    waiter.abort();
    let _ = waiter.await;
    dispatch_tx.send(()).unwrap();
    fence.wait_for_owners().await;
    assert!(fence.is_closed());
    assert_eq!(fence.owners_at_first_close(), Some(1));
    assert_eq!(fence.owner_count(), 0);
    assert!(fence.try_acquire().is_err());
    let _released_guard = conversation.lock().await;
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn managed_effect_lost_owner_closes_fence_even_if_waiter_is_dropped() {
    let fence = crate::runtime::FatalLocalAuthorityFence::new();
    let custody = ManagedEffectAuthority {
        owner: Arc::new(fence.try_acquire().unwrap()),
        fence: Arc::clone(&fence),
        resolved: false,
    };
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let worker = tokio::spawn(async move {
        let _custody = custody;
        started_tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    let abort = worker.abort_handle();
    let waiter = tokio::spawn(async move {
        let _ = worker.await;
    });
    started_rx.await.unwrap();
    waiter.abort();
    let _ = waiter.await;
    assert!(!fence.is_closed());
    assert_eq!(fence.owner_count(), 1);
    abort.abort();
    fence.wait_for_owners().await;
    assert!(fence.is_closed());
    assert_eq!(fence.owner_count(), 0);
    assert!(fence.try_acquire().is_err());
}

#[cfg(unix)]
fn managed_create_under_guard<T>(
    guard: tokio::sync::OwnedMutexGuard<()>,
    cancel: &tokio_util::sync::CancellationToken,
    create: impl FnOnce() -> T,
) -> Option<T> {
    let _guard = guard;
    if cancel.is_cancelled() {
        return None;
    }
    Some(create())
}

#[cfg(unix)]
async fn managed_create_with_custody<T: Send + 'static>(
    owner: Arc<crate::runtime::AdmittedOperation>,
    guard: tokio::sync::OwnedMutexGuard<()>,
    cancel: tokio_util::sync::CancellationToken,
    create: impl FnOnce() -> T + Send + 'static,
) -> Result<Option<T>, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        let _owner = owner;
        managed_create_under_guard(guard, &cancel, create)
    })
    .await
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn managed_create_cancellation_before_dispatch_skips_effect() {
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    let guard = lock.lock_owned().await;
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let outcome: Option<()> =
        managed_create_under_guard(guard, &cancel, || panic!("cancelled effect ran"));
    assert!(outcome.is_none());
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn managed_create_retains_guard_when_waiter_is_dropped() {
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    let guard = Arc::clone(&lock).lock_owned().await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let stop = cancel.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let worker = tokio::task::spawn_blocking(move || {
        managed_create_under_guard(guard, &cancel, || {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        done_tx.send(()).unwrap();
    });
    started_rx.await.unwrap();
    stop.cancel();
    drop(worker);
    assert!(lock.try_lock().is_err());
    release_tx.send(()).unwrap();
    done_rx.await.unwrap();
    assert!(lock.try_lock().is_ok());
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn managed_create_dropped_waiter_keeps_shutdown_drain_until_settlement() {
    let fence = crate::runtime::FatalLocalAuthorityFence::new();
    let owner = Arc::new(fence.try_acquire().unwrap());
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    let guard = Arc::clone(&lock).lock_owned().await;
    let cancel = tokio_util::sync::CancellationToken::new();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (written_tx, written_rx) = tokio::sync::oneshot::channel();
    let (settle_tx, settle_rx) = tokio::sync::oneshot::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let waiter = tokio::spawn(async move {
        let worker = tokio::spawn(async move {
            let result =
                managed_create_with_custody(Arc::clone(&owner), guard, cancel, move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                })
                .await
                .unwrap();
            assert!(result.is_some());
            written_tx.send(()).unwrap();
            settle_rx.await.unwrap();
            drop(owner);
            finished_tx.send(()).unwrap();
        });
        let _ = worker.await;
    });
    started_rx.await.unwrap();
    waiter.abort();
    fence.close_for_process_shutdown();
    let drain = fence.wait_for_owners();
    tokio::pin!(drain);
    assert!(matches!(
        futures::poll!(drain.as_mut()),
        std::task::Poll::Pending
    ));
    assert!(lock.try_lock().is_err());
    release_tx.send(()).unwrap();
    written_rx.await.unwrap();
    assert!(matches!(
        futures::poll!(drain.as_mut()),
        std::task::Poll::Pending
    ));
    settle_tx.send(()).unwrap();
    finished_rx.await.unwrap();
    drain.await;
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn managed_create_worker_panic_keeps_drain_until_settlement() {
    let fence = crate::runtime::FatalLocalAuthorityFence::new();
    let owner = Arc::new(fence.try_acquire().unwrap());
    let guard = Arc::new(tokio::sync::Mutex::new(())).lock_owned().await;
    let result = managed_create_with_custody(
        Arc::clone(&owner),
        guard,
        tokio_util::sync::CancellationToken::new(),
        || panic!("simulated filesystem worker panic"),
    )
    .await;
    assert!(result.is_err());
    fence.close_for_process_shutdown();
    let drain = fence.wait_for_owners();
    tokio::pin!(drain);
    assert!(matches!(
        futures::poll!(drain.as_mut()),
        std::task::Poll::Pending
    ));
    drop(owner);
    drain.await;
}

#[cfg(all(test, unix))]
type EditResolutionProbe = Box<dyn FnOnce() -> Box<dyn FnOnce() + Send> + Send>;

#[cfg(all(test, unix))]
static EDIT_RESOLUTION_PROBES: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<String, EditResolutionProbe>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(all(test, unix))]
pub(crate) struct EditResolutionProbeRegistration(String);

#[cfg(all(test, unix))]
impl Drop for EditResolutionProbeRegistration {
    fn drop(&mut self) {
        EDIT_RESOLUTION_PROBES.lock().unwrap().remove(&self.0);
    }
}

#[cfg(all(test, unix))]
pub(crate) fn probe_managed_edit_resolution(
    conversation_id: String,
    probe: EditResolutionProbe,
) -> EditResolutionProbeRegistration {
    assert!(EDIT_RESOLUTION_PROBES
        .lock()
        .unwrap()
        .insert(conversation_id.clone(), probe)
        .is_none());
    EditResolutionProbeRegistration(conversation_id)
}

#[cfg(unix)]
impl PrivateProjectToolExecutor {
    #[allow(clippy::too_many_lines)]
    async fn execute_managed(&self, call: CheckedToolCall, ctx: ToolContext) -> Option<ToolOutput> {
        let (name, input, schema) = call.into_bound_parts();
        let inspection_available = project_inspection_available();
        let definition = managed_definitions_for(inspection_available)
            .into_iter()
            .find(|definition| definition.name == name)?;
        if schema
            .as_ref()
            .is_some_and(|expected| expected != &definition.input_schema)
        {
            return None;
        }
        let turn = ctx.direct_turn_id()?;
        if ctx.conversation_id != self.conversation_id {
            return None;
        }
        let manager = self.manager.upgrade()?;
        let guard = manager.lock_message_acceptance(&self.conversation_id).await;
        let result: Result<ToolOutput, String> = async {
            let authority = manager.private_followup_dispatch.lock().await
                .get(&self.conversation_id)
                .and_then(|registration| registration.dispatched_authority.clone())
                .ok_or("private Project attempt missing")?;
            let request = self.current(Some(turn.0), Some(ctx.working_dir())).await?;
            if manager.managed_member_request(&self.conversation_id).await?.as_deref() != Some(request.as_str()) {
                return Err("managed member is no longer available".into());
            }
            if name == "managed_recovery" {
                let args: ManagedRecoveryInput = serde_json::from_value(input).map_err(|error| error.to_string())?;
                let after = args.after.unwrap_or(0);
                if after < 0 { return Err("recovery cursor must be nonnegative".into()); }
                let rows: Vec<ManagedRecoveryRow> = sqlx::query_as("SELECT rowid, effect_token, custody_workspace, custody_workspace_identity, leaf_name, outcome, checkout_path, checkout_identity FROM managed_direct_turn_edits WHERE request_id=?1 AND conversation_id=?2 AND rowid>?3 AND outcome != 'refused' ORDER BY rowid LIMIT 100")
                    .bind(&request).bind(&self.conversation_id).bind(after)
                    .fetch_all(manager.db().pool()).await.map_err(|error| error.to_string())?;
                let dispatch = manager.private_followup_dispatch.lock().await;
                let registration = dispatch.get(&self.conversation_id).ok_or("private Project binding missing")?;
                if registration.turn_id != turn.0 || !Arc::ptr_eq(&self.identity, &registration.identity)
                    || !managed_read_authorized(&authority, registration.dispatched_authority.as_ref(), manager.db().workflow_repository().adopted_direct_turn_attempt_is_active(phoenix_workflow::TurnAuthorityId(registration.turn_id), &authority).await.map_err(|error| error.to_string())?) {
                    return Err("private Project attempt was stopped or reclaimed; recovery result discarded".into());
                }
                let mut result = String::from("Recovery candidates are server-side, not verified paths. Verify each workspace device:inode without following links before inspecting. If moved or mismatched, preserve both objects and locate the recorded identity; do not replay or roll back. Also inspect possible .phoenix-observe-<token>-target and .phoenix-observe-<token>-displaced entries in that workspace; never unlink blindly. Admitted or uncertain effects fence the checkout.\n");
                for (sequence, token, workspace, identity, leaf, outcome, checkout_path, checkout_identity) in &rows {
                    use std::fmt::Write as _;
                    writeln!(result, "sequence {sequence}: {outcome}, checkout {checkout_path:?} identity {checkout_identity}, leaf {leaf:?}, workspace identity {identity}, candidate {workspace}/.phoenix-edit-{token}").map_err(|error| error.to_string())?;
                }
                if rows.len() == 100 { use std::fmt::Write as _; write!(result, "Continue with after={}", rows.last().unwrap().0).map_err(|error| error.to_string())?; }
                return Ok(ToolOutput::success(result));
            }
            let policy: String = sqlx::query_scalar("SELECT p.git_policy FROM product_creation_projects p JOIN managed_project_members m ON m.request_id=p.request_id WHERE p.request_id=?1")
                .bind(&request).fetch_one(manager.db().pool()).await.map_err(|error| error.to_string())?;
            let checkout = input.get("checkout").and_then(serde_json::Value::as_str).ok_or("explicit checkout name required")?.to_owned();
            let resolve = || async {
                Ok::<_, String>(match policy.as_str() {
                    "managed" => {
                        let workspace = manager.db().verify_published_managed_project_workspace(&request).await.map_err(|error| error.to_string())?;
                        let plan = manager.db().managed_project_plan(&request).await.map_err(|error| error.to_string())?;
                        let root = resolve_managed_checkout(plan.roots(), &checkout)?;
                        let ordinal = root.ordinal();
                        let expected = if manager.db().parent_first_checkout_is_root(&request).await.map_err(|error| error.to_string())? {
                            std::path::PathBuf::from(&workspace)
                        } else {
                            std::path::Path::new(&workspace).join(root.exposure())
                        };
                        let (path, identity): (String, String) = sqlx::query_as("SELECT r.resource_identity, e.checkout_identity FROM product_creation_project_root_starts s JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.request_id=s.request_id AND r.status='present' JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id WHERE s.request_id=?1 AND s.ordinal=?2")
                            .bind(&request).bind(ordinal).fetch_one(manager.db().pool()).await.map_err(|error| error.to_string())?;
                        if std::path::Path::new(&path) != expected { return Err("managed checkout mapping changed".into()); }
                        (ordinal, path, identity, expected, Some(std::path::PathBuf::from(workspace)))
                    },
                    "direct" => {
                        let roots = manager.db().supplied_project_tool_roots(&request).await.map_err(|error| error.to_string())?;
                        let mut matching = roots.into_iter().filter(|(_, path, _)| std::path::Path::new(path).file_name().and_then(std::ffi::OsStr::to_str) == Some(checkout.as_str()));
                        let (ordinal, path, identity) = matching.next().ok_or("unknown supplied checkout")?;
                        if matching.next().is_some() { return Err("ambiguous supplied checkout name".into()); }
                        let expected = std::path::PathBuf::from(&path);
                        (ordinal, path, identity, expected, None)
                    },
                    _ => return Err("unknown Project workspace policy".into()),
                })
            };
            let inspect = requests_checkout_inspection(&name, &input);
            if inspect && !inspection_available {
                return Err("nested Project checkout inspection is unavailable".into());
            }
            #[cfg(test)]
            let finish_probe = if name == "managed_edit" {
                let probe = EDIT_RESOLUTION_PROBES.lock().unwrap().remove(&self.conversation_id);
                probe.map(|start| start())
            } else {
                None
            };
            let resolved = resolve().await;
            #[cfg(test)]
            if let Some(finish) = finish_probe {
                finish();
            }
            let (ordinal, path, identity, expected, managed_workspace) = resolved.map_err(|error| {
                if inspect {
                    "Project checkout is unknown, ambiguous, or no longer verified".to_owned()
                } else {
                    error
                }
            })?;
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let _ = managed_workspace;
            match name.as_str() {
                "managed_create" => {
                    use sha2::{Digest, Sha256};
                    use std::fmt::Write as _;
                    let args: ManagedCreateInput = serde_json::from_value(input).map_err(|error| error.to_string())?;
                    debug_assert_eq!(args.checkout, checkout);
                    crate::tools::managed_project_files::validate_leaf(&args.name).map_err(|error| format!("creation refused: {error}"))?;
                    let owner = Arc::new(manager.acquire_local_authority_pass().map_err(|()| "creation refused: local authority is shutting down")?);
                    let tool_use_id = ctx.tool_use_id().ok_or("managed create requires a tool-use identity")?.to_owned();
                    let cancel = ctx.cancel.clone();
                    let conversation_id = self.conversation_id.clone();
                    let repository = manager.db().workflow_repository();
                    let token = uuid::Uuid::new_v4().to_string();
                    let mut content_sha256 = String::with_capacity(64);
                    for byte in Sha256::digest(args.content.as_bytes()) {
                        write!(content_sha256, "{byte:02x}").expect("writing to a string cannot fail");
                    }
                    let custody = ManagedEffectAuthority { fence: Arc::clone(&manager.fatal_local_authority_fence), owner, resolved: false };
                    let worker = tokio::spawn(async move {
                      let result = async {
                        if cancel.is_cancelled() {
                            return Err("creation cancelled before admission; no file was created".into());
                        }
                        let admitted = custody.established(repository.admit_managed_file_effect_authoritative(&phoenix_db::workflow::ManagedFileEffectAdmission {
                            token: &token, request_id: &request, conversation_id: &conversation_id,
                            turn_id: phoenix_workflow::TurnAuthorityId(turn.0), authority: &authority,
                            tool_use_id: &tool_use_id, checkout_ordinal: ordinal, checkout_path: &path, checkout_identity: &identity,
                            leaf_name: &args.name, content_sha256: &content_sha256,
                            content_length: args.content.len() as u64,
                        }).await)?;
                        if !admitted {
                            let blocker = repository.managed_file_effect_blocker(
                                &identity, &conversation_id, phoenix_workflow::TurnAuthorityId(turn.0), &tool_use_id, &args.name,
                            ).await.map_err(|error| format!("creation not admitted; unable to inspect prior effect: {error}"))?;
                            if let Some((prior_token, prior_path, prior_name, prior_outcome)) = blocker {
                                return Err(format!("creation not admitted: prior effect {prior_token} is {prior_outcome}; inspect checkout {prior_path} and file {prior_name}. Admitted or uncertain effects fence the entire checkout; inspection alone does not permit retry.").into());
                            }
                            let edit = repository.managed_edit_blocker(&identity).await.map_err(|error| format!("creation not admitted; unable to inspect edit custody: {error}"))?;
                            return Err(match edit {
                                Some((prior_token, prior_workspace, prior_identity, prior_outcome)) => format!("creation not admitted: prior edit {prior_token} is {prior_outcome}. Recovery candidates on the server: {prior_workspace}/.phoenix-edit-{prior_token} and possible .phoenix-observe-{prior_token}-target and .phoenix-observe-{prior_token}-displaced in that workspace; do not unlink blindly; verify workspace device:inode {prior_identity} without following links before inspecting. If moved or mismatched, preserve evidence and locate that identity; do not retry or roll back."),
                                None => "creation not admitted: authority changed or another managed effect blocks this checkout; inspection alone does not permit retry".into(),
                            }.into());
                        }
                        let inspect = format!("inspect checkout {path} and file {} (effect {token}); uncertain effects fence the checkout and inspection alone does not permit retry", args.name);
                        if cancel.is_cancelled() {
                            custody.established(repository.settle_managed_file_effect_authoritative(&token, phoenix_db::workflow::ManagedFileEffectOutcome::Refused("cancelled before file dispatch")).await)?;
                            return Err("creation cancelled before file dispatch; no file was created".into());
                        }
                        let write = managed_create_with_custody(Arc::clone(&custody.owner), guard, cancel, move || {
                            crate::tools::managed_project_files::create(&expected, &identity, &args.name, args.content.as_bytes())
                        }).await;
                        let (outcome, message) = match &write {
                            Ok(Some(Ok(()))) => (phoenix_db::workflow::ManagedFileEffectOutcome::Created, None),
                            Ok(None) => (phoenix_db::workflow::ManagedFileEffectOutcome::Refused("cancelled before file dispatch"), Some("creation cancelled before file dispatch; no file was created".into())),
                            Ok(Some(Err(crate::tools::managed_project_files::CreateError::Refused(error)))) => {
                                let message = if error.kind() == std::io::ErrorKind::AlreadyExists {
                                    "creation refused: target already exists; no file was created".to_owned()
                                } else {
                                    format!("creation refused: {error}; no file was created")
                                };
                                (phoenix_db::workflow::ManagedFileEffectOutcome::Refused("filesystem refused creation"), Some(message))
                            },
                            Ok(Some(Err(crate::tools::managed_project_files::CreateError::Partial(error)))) => (phoenix_db::workflow::ManagedFileEffectOutcome::Uncertain("filesystem write or synchronization failed"), Some(format!("creation outcome uncertain: {error}; {inspect}"))),
                            Err(error) => (phoenix_db::workflow::ManagedFileEffectOutcome::Uncertain("creation worker failed"), Some(format!("creation outcome uncertain: {error}; {inspect}"))),
                        };
                        custody.established(repository.settle_managed_file_effect_authoritative(&token, outcome).await)?;
                        if let Some(message) = message { return Err(message.into()); }
                        Ok(ToolOutput::success("Created the new file in the selected checkout."))
                      }.await;
                      custody.finish(result)
                    });
                    match worker.await {
                        Ok(Ok(result)) => Ok(result),
                        Ok(Err(ManagedEffectError::Ordinary(message))) => Err(message),
                        Ok(Err(ManagedEffectError::Fatal)) => std::future::pending().await,
                        Err(error) => {
                            tracing::error!(%error, "managed file effect owner lost");
                            manager.signal_fatal_local_authority("managed_file_effect_owner_lost");
                            std::future::pending().await
                        }
                    }
                }
                "managed_edit" => {
                    use sha2::{Digest, Sha256};
                    use std::fmt::Write as _;
                    use crate::tools::managed_project_files::edit::EditOutcome;
                    let args: ManagedEditInput = serde_json::from_value(input).map_err(|error| format!("invalid managed edit arguments: {error}"))?;
                    debug_assert_eq!(args.checkout, checkout);
                    crate::tools::managed_project_files::validate_leaf(&args.name).map_err(|error| format!("edit refused: {error}"))?;
                    if args.expected.len() > crate::tools::managed_project_files::MAX_FILE_BYTES || args.content.len() > crate::tools::managed_project_files::MAX_FILE_BYTES {
                        return Err("edit refused: content exceeds managed file size limit".to_owned());
                    }
                    let repository = manager.db().workflow_repository();
                    let checkout_custody = if policy == "managed" {
                        manager.db().parent_first_checkout_custody(&request).await.map_err(|error| format!("edit refused: managed checkout custody: {error}"))?
                    } else { None };
                    let (workspace, workspace_identity) = if policy == "direct" {
                        manager.db().supplied_project_effect_custody(&request).await.map_err(|error| format!("edit refused: supplied custody: {error}"))?
                    } else if let Some(custody) = &checkout_custody {
                        custody.clone()
                    } else {
                        repository.managed_edit_workspace(&request).await.map_err(|error| format!("edit refused: workspace unavailable: {error}"))?.ok_or("edit refused: workspace custody unavailable")?
                    };
                    let checkout_custody_db = checkout_custody.as_ref().map(|_| manager.db().clone());
                    let digest = |bytes: &[u8]| -> String {
                        let mut output = String::with_capacity(64);
                        for byte in Sha256::digest(bytes) { write!(output, "{byte:02x}").expect("writing to a string cannot fail"); }
                        output
                    };
                    let expected_digest = digest(args.expected.as_bytes());
                    let content_digest = digest(args.content.as_bytes());
                    let token = uuid::Uuid::new_v4().simple().to_string();
                    let owner = Arc::new(manager.acquire_local_authority_pass().map_err(|()| "edit refused: local authority is shutting down")?);
                    let request_id = request;
                    let conversation_id = self.conversation_id.clone();
                    let path = path.clone();
                    let identity = identity.clone();
                    let tool_use_id = ctx.tool_use_id().ok_or("managed edit requires a tool-use identity")?.to_owned();
                    let cancel = ctx.cancel.clone();
                    let custody = ManagedEffectAuthority { fence: Arc::clone(&manager.fatal_local_authority_fence), owner, resolved: false };
                    let worker = tokio::spawn(async move {
                      let result = async {
                        if cancel.is_cancelled() { return Err("edit cancelled before admission".into()); }
                        let effect = phoenix_db::workflow::ManagedFileEffectAdmission {
                            token: &token, request_id: &request_id, conversation_id: &conversation_id,
                            turn_id: phoenix_workflow::TurnAuthorityId(turn.0), authority: &authority, tool_use_id: &tool_use_id,
                            checkout_ordinal: ordinal, checkout_path: &path, checkout_identity: &identity, leaf_name: &args.name,
                            content_sha256: &content_digest, content_length: args.content.len() as u64,
                        };
                        let admitted = custody.established(repository.admit_managed_edit_authoritative(&phoenix_db::workflow::ManagedEditAdmission {
                            effect, custody_workspace: &workspace, custody_workspace_identity: &workspace_identity,
                            expected_sha256: &expected_digest, expected_length: args.expected.len() as u64,
                        }).await)?;
                        if !admitted {
                            let blocker = repository.managed_edit_blocker(&identity).await.map_err(|error| format!("edit not admitted; cannot inspect custody: {error}"))?;
                            if let Some((prior_token, prior_workspace, prior_identity, prior_outcome)) = blocker {
                                return Err(format!("edit not admitted: prior effect {prior_token} is {prior_outcome}. Recovery candidates on the server: {prior_workspace}/.phoenix-edit-{prior_token} and possible .phoenix-observe-{prior_token}-target and .phoenix-observe-{prior_token}-displaced in that workspace; do not unlink blindly; verify workspace device:inode {prior_identity} without following links before inspecting. If moved or mismatched, preserve evidence and locate that identity; do not retry or roll back.").into());
                            }
                            let create = repository.managed_file_effect_blocker(&identity, &conversation_id, phoenix_workflow::TurnAuthorityId(turn.0), &tool_use_id, &args.name).await.map_err(|error| format!("edit not admitted; unable to inspect creation custody: {error}"))?;
                            return Err(match create {
                                Some((prior_token, prior_path, prior_name, prior_outcome)) => format!("edit not admitted: prior creation {prior_token} is {prior_outcome}; inspect checkout {prior_path} and file {prior_name}. Admitted or uncertain effects fence the entire checkout; inspection alone does not permit retry."),
                                None => "edit refused: stale authority or another managed effect blocks this checkout".into(),
                            }.into());
                        }
                        if cancel.is_cancelled() {
                            custody.established(repository.settle_managed_edit_authoritative(&token, phoenix_db::workflow::ManagedEditOutcome::Refused("cancelled before dispatch")).await)?;
                            return Err("edit cancelled before dispatch; no edit occurred".into());
                        }
                        let recovery = format!("{workspace}/.phoenix-edit-{token}, and possible observation links {workspace}/.phoenix-observe-{token}-target and {workspace}/.phoenix-observe-{token}-displaced (workspace device:inode {workspace_identity}; verify identity without following links before inspection; never unlink blindly)");
                        let work_workspace = workspace.clone();
                        let work_path = path.clone();
                        let work_token = token.clone();
                        let runtime = tokio::runtime::Handle::current();
                        let recheck_cancel = cancel.clone();
                        let write = managed_create_with_custody(Arc::clone(&custody.owner), guard, cancel, move || {
                            if let Some(db) = checkout_custody_db {
                                match runtime.block_on(db.parent_first_checkout_custody(&request_id)) {
                                    Ok(current) if current == checkout_custody => {},
                                    Ok(_) => return EditOutcome::Refused(std::io::Error::other("managed checkout custody binding changed")),
                                    Err(error) => return EditOutcome::Refused(std::io::Error::other(format!("managed checkout custody: {error}"))),
                                }
                                if recheck_cancel.is_cancelled() {
                                    return EditOutcome::Refused(std::io::Error::new(std::io::ErrorKind::Interrupted, "edit cancelled during custody verification"));
                                }
                            }
                            crate::tools::managed_project_files::edit::exchange_retaining_displaced(
                                std::path::Path::new(&work_workspace), std::path::Path::new(&work_path), &identity,
                                &workspace_identity,
                                if checkout_custody.is_some() {
                                    crate::tools::managed_project_files::edit::CustodyLayout::CheckoutSibling
                                } else {
                                    crate::tools::managed_project_files::edit::CustodyLayout::Workspace
                                },
                                &work_token, &args.name, args.expected.as_bytes(), args.content.as_bytes())
                        }).await;
                        let (outcome, message) = match write {
                            Ok(None) => (phoenix_db::workflow::ManagedEditOutcome::Refused("cancelled before filesystem dispatch"), Some("edit cancelled before dispatch; no edit occurred".to_owned())),
                            Ok(Some(EditOutcome::Refused(error))) => (phoenix_db::workflow::ManagedEditOutcome::Refused("filesystem refused before exchange"), Some(format!("edit refused before exchange: {error}"))),
                            Ok(Some(EditOutcome::Exchanged { conflict: false })) => (phoenix_db::workflow::ManagedEditOutcome::Exchanged, None),
                            Ok(Some(EditOutcome::Exchanged { conflict: true })) => (phoenix_db::workflow::ManagedEditOutcome::Conflict("displaced object content or owner mode differed from expected"), Some(format!("edit conflict: proposed file is installed with owner-only permissions (original owner permission bits retained); displaced object retained on the server at {recovery}. Do not overwrite either version; inspect safely without following links and reconcile manually."))),
                            Ok(Some(EditOutcome::Uncertain(error))) => (phoenix_db::workflow::ManagedEditOutcome::Uncertain("filesystem outcome uncertain"), Some(format!("edit outcome uncertain: {error}; recovery candidate: {recovery}. If identity mismatches or the workspace moved, preserve both objects and locate the recorded identity; do not retry or roll back."))),
                            Err(error) => (phoenix_db::workflow::ManagedEditOutcome::Uncertain("filesystem worker failed"), Some(format!("edit outcome uncertain: {error}; recovery candidate: {recovery}. If identity mismatches or the workspace moved, preserve both objects and locate the recorded identity; do not retry or roll back."))),
                        };
                        custody.established(repository.settle_managed_edit_authoritative(&token, outcome).await)?;
                        if let Some(message) = message { return Err(message.into()); }
                        Ok(ToolOutput::success(format!("Edited the selected checkout. Replacement permissions are owner-only (original owner permission bits retained; e.g. 0644 becomes 0600 and 0755 becomes 0700). Prior object retained on the server at {recovery}; success describes the commit observation, not later editor saves.")))
                      }.await;
                      custody.finish(result)
                    });
                    match worker.await {
                        Ok(Ok(result)) => Ok(result),
                        Ok(Err(ManagedEffectError::Ordinary(message))) => Err(message),
                        Ok(Err(ManagedEffectError::Fatal)) => std::future::pending().await,
                        Err(error) => {
                            tracing::error!(%error, "managed edit owner lost");
                            manager.signal_fatal_local_authority("managed_edit_owner_lost");
                            std::future::pending().await
                        }
                    }
                }
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                "managed_read" | "managed_list" if inspect => {
                    let read = name == "managed_read";
                    let relative = if read {
                        let args: ManagedReadInput = serde_json::from_value(input).map_err(|error| error.to_string())?;
                        debug_assert_eq!(args.checkout, checkout);
                        args.name
                    } else {
                        let args: ManagedListInput = serde_json::from_value(input).map_err(|error| error.to_string())?;
                        debug_assert_eq!(args.checkout, checkout);
                        args.directory
                    };
                    if ctx.cancel.is_cancelled() || manager.local_authority_is_closed() {
                        return Err("Project inspection stopped".into());
                    }
                    let excluded = project_inspection::check(&manager, &request, &expected, managed_workspace.as_deref()).await?;
                    let root = expected.clone();
                    let pinned = identity.clone();
                    let denied_objects = excluded.clone();
                    let cancelled = ctx.cancel.clone();
                    let content = tokio::task::spawn_blocking(move || {
                        if cancelled.is_cancelled() {
                            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
                        }
                        crate::tools::managed_project_files::inspect::contents(&root, &pinned, &relative, read, &denied_objects)
                    }).await.map_err(|_| "checkout inspection interrupted")?
                        .map_err(|error| format!("checkout inspection refused: {error}"))?;
                    if project_inspection::check(&manager, &request, &expected, managed_workspace.as_deref()).await? != excluded {
                        return Err("Project inspection exclusions changed; result discarded".into());
                    }
                    if resolve().await.ok() != Some((ordinal, path, identity, expected, managed_workspace))
                        || self.current(Some(turn.0), Some(ctx.working_dir())).await.ok().as_deref() != Some(request.as_str())
                        || manager.managed_member_request(&self.conversation_id).await.ok().flatten().as_deref() != Some(request.as_str())
                    {
                        return Err("Project checkout mapping changed; inspection result discarded".into());
                    }
                    let dispatch = manager.private_followup_dispatch.lock().await;
                    let registration = dispatch.get(&self.conversation_id).ok_or("private Project binding missing")?;
                    if ctx.cancel.is_cancelled() || manager.local_authority_is_closed()
                        || registration.turn_id != turn.0
                        || !Arc::ptr_eq(&self.identity, &registration.identity)
                        || !managed_read_authorized(
                            &authority,
                            registration.dispatched_authority.as_ref(),
                            manager.db().workflow_repository().adopted_direct_turn_attempt_is_active(phoenix_workflow::TurnAuthorityId(registration.turn_id), &authority).await.map_err(|error| error.to_string())?,
                        )
                    {
                        return Err("private Project attempt was stopped or reclaimed; read result discarded".into());
                    }
                    if ctx.cancel.is_cancelled() || manager.local_authority_is_closed() {
                        return Err("Project inspection stopped; result discarded".into());
                    }
                    Ok(ToolOutput::success(content))
                }
                "managed_read" => {
                    let args: ManagedReadInput = serde_json::from_value(input).map_err(|error| error.to_string())?;
                    debug_assert_eq!(args.checkout, checkout);
                    let bytes = crate::tools::managed_project_files::read(&expected, &identity, &args.name).map_err(|error| format!("read refused: {error}"))?;
                    let content = String::from_utf8(bytes).map_err(|_| "file is not UTF-8")?;
                    let dispatch = manager.private_followup_dispatch.lock().await;
                    let registration = dispatch.get(&self.conversation_id).ok_or("private Project binding missing")?;
                    if registration.turn_id != turn.0
                        || !Arc::ptr_eq(&self.identity, &registration.identity)
                        || !managed_read_authorized(
                            &authority,
                            registration.dispatched_authority.as_ref(),
                            manager.db().workflow_repository().adopted_direct_turn_attempt_is_active(phoenix_workflow::TurnAuthorityId(registration.turn_id), &authority).await.map_err(|error| error.to_string())?,
                        )
                    {
                        return Err("private Project attempt was stopped or reclaimed; read result discarded".into());
                    }
                    Ok(ToolOutput::success(content))
                }
                _ => Err("unavailable managed tool".into()),
            }
        }.await;
        Some(result.unwrap_or_else(ToolOutput::error))
    }
}

pub(super) fn is_experimental_memory_tool(name: &str) -> bool {
    named_observations::MemoryTool::for_name(name).is_some()
}

struct NamedCoordinatorToolExecutor {
    db: crate::db::Database,
    activation: Arc<crate::coordinator_extensions::ExtensionRuntime>,
    product_id: phoenix_core::domain::product_conversation::ProductConversationId,
    transcript_id: String,
    name: String,
    user_mcp_catalog: Option<Arc<crate::tools::mcp::McpClientManager>>,
    extensions: Option<crate::coordinator_extensions::CoordinatorExtensions>,
    predecessor_history: Option<Arc<dyn crate::tools::Tool>>,
}

impl NamedCoordinatorToolExecutor {
    fn owns_extension_tool(&self, name: &str) -> bool {
        self.predecessor_history
            .as_ref()
            .is_some_and(|tool| tool.name() == name)
            || self
                .extensions
                .as_ref()
                .is_some_and(|extensions| extensions.owns_extension_tool(name))
    }

    async fn require_current(&self) -> Result<(), String> {
        if self.activation.named_instructions(&self.name).is_none() {
            return Err("Named Coordinator is disabled or not configured".into());
        }
        if self.activation.follows_user_mcp_catalog(&self.name) != self.user_mcp_catalog.is_some() {
            return Err(
                "Named Coordinator MCP catalog mode does not match startup configuration".into(),
            );
        }
        if !self
            .db
            .is_current_named_coordinator_transcript(&self.product_id, &self.transcript_id)
            .await
            .map_err(|error| error.to_string())?
        {
            return Err("Named Coordinator transcript is no longer current".into());
        }
        Ok(())
    }

    async fn definitions(&self) -> Vec<phoenix_llm::ToolDefinition> {
        if let Err(error) = self.require_current().await {
            tracing::debug!(conv_id = %self.transcript_id, %error, "Named Coordinator tool discovery blocked");
            return Vec::new();
        }
        let mut definitions = if let Some(extensions) = &self.extensions {
            extensions
                .definitions(&std::collections::HashSet::new())
                .await
        } else {
            Vec::new()
        };
        for definition in &mut definitions {
            definition.defer_loading = self.user_mcp_catalog.is_some();
        }
        if self
            .activation
            .experimental_memory(&self.product_id)
            .is_some()
        {
            use named_observations::MemoryTool;
            definitions.extend(MemoryTool::ALL.map(MemoryTool::definition));
        }
        if let Some(tool) = &self.predecessor_history {
            definitions.retain(|definition| definition.name != tool.name());
            definitions.push(phoenix_llm::ToolDefinition {
                name: tool.name().into(),
                description: tool.description(),
                input_schema: tool.input_schema(),
                defer_loading: false,
            });
        }
        if let Some(manager) = &self.user_mcp_catalog {
            definitions.push(tool_search_definition());
            append_live_mcp_definitions(
                &mut definitions,
                manager.user_catalog_tool_definitions().await,
                |name| self.owns_extension_tool(name),
            );
        }
        if definitions.is_empty() {
            return definitions;
        }
        if let Err(error) = self.require_current().await {
            tracing::debug!(conv_id = %self.transcript_id, %error, "Named Coordinator tool discovery blocked before publication");
            return Vec::new();
        }
        definitions
    }

    async fn execute(&self, call: CheckedToolCall, ctx: ToolContext) -> Option<ToolOutput> {
        let trial_generation = call.trial_dispatch_generation();
        let (name, input, expected_schema) = call.into_bound_parts();
        let unavailable = || {
            Some(ToolOutput::error(
                "EUNAVAIL: tool is unavailable under the current Named Coordinator policy",
            ))
        };
        if ctx.conversation_id != self.transcript_id || self.require_current().await.is_err() {
            return unavailable();
        }
        if let Some(tool) = self
            .predecessor_history
            .as_ref()
            .filter(|tool| tool.name() == name)
        {
            if expected_schema.as_ref() != Some(&tool.input_schema()) {
                return unavailable();
            }
            let result = tool.run(input, ctx).await;
            return if self.require_current().await.is_ok() {
                Some(result)
            } else {
                unavailable()
            };
        }
        if name == TOOL_SEARCH_NAME {
            if self.user_mcp_catalog.is_none()
                || expected_schema.as_ref() != Some(&tool_search_definition().input_schema)
            {
                return unavailable();
            }
            return Some(crate::tools::ToolSearch.run(input, ctx).await);
        }
        if let Some(tool) = named_observations::MemoryTool::for_name(&name) {
            return Some(
                tool.execute(
                    self,
                    &input,
                    expected_schema.as_ref(),
                    &ctx,
                    trial_generation,
                )
                .await,
            );
        }
        let Some(expected_schema) = expected_schema.as_ref() else {
            return unavailable();
        };
        let resolved = match &self.user_mcp_catalog {
            Some(manager) if !self.owns_extension_tool(&name) => {
                crate::tools::mcp::create_user_catalog_mcp_tool_by_name_with_schema(
                    manager,
                    &name,
                    Some(expected_schema),
                )
                .await
            }
            _ => match &self.extensions {
                Some(extensions) => extensions.resolve(&name, Some(expected_schema)).await,
                None => None,
            },
        };
        let Some(tool) = resolved else {
            return unavailable();
        };
        // Live discovery can wait on MCP state; recheck the head at dispatch.
        if self.require_current().await.is_err() {
            return unavailable();
        }
        Some(tool.run(input, ctx).await)
    }
}

impl ToolRegistryExecutor {
    #[allow(dead_code, reason = "private Project admission is not enabled")]
    pub(super) fn no_tools() -> Self {
        Self {
            policy: ToolExecutionPolicy::NoTools,
        }
    }

    #[cfg(all(test, unix))]
    pub(super) async fn private_project_probe(
        &self,
        turn_id: Option<u64>,
        cwd: Option<&std::path::Path>,
    ) -> bool {
        match &self.policy {
            ToolExecutionPolicy::PrivateProject(executor) => {
                match executor.current(turn_id, cwd).await {
                    Ok(_) => true,
                    Err(error) => {
                        let reason = match error.as_str() {
                            "private Project binding mismatch" => "binding mismatch",
                            "private Project attempt is no longer live" => {
                                "attempt is no longer live"
                            }
                            "private Project active turn changed" => "active turn changed",
                            "private Project durable marker missing" => "durable marker missing",
                            "private Project execution was superseded by steering" => {
                                "superseded by steering"
                            }
                            "private Project runtime changed" => "runtime changed",
                            _ => "other authorization failure",
                        };
                        eprintln!("private Project fixture probe refused: {reason}");
                        false
                    }
                }
            }
            _ => false,
        }
    }

    #[cfg(all(test, unix))]
    pub(super) fn private_project(
        manager: &Arc<super::RuntimeManager>,
        conversation_id: String,
        identity: Arc<()>,
        agent_catalog: Arc<[phoenix_agents::AgentDefinition]>,
    ) -> Self {
        Self {
            policy: ToolExecutionPolicy::PrivateProject(Box::new(PrivateProjectToolExecutor {
                manager: Arc::downgrade(manager),
                conversation_id,
                identity,
                patch: RegistryToolExecutor::builtin_only(
                    ToolRegistry::private_project_patch(
                        std::path::PathBuf::new(),
                        String::new(),
                        String::new(),
                    ),
                    agent_catalog,
                ),
            })),
        }
    }

    #[cfg(unix)]
    pub(super) fn managed_project(
        manager: &Arc<super::RuntimeManager>,
        conversation_id: String,
        identity: Arc<()>,
        #[cfg(test)] agent_catalog: Arc<[phoenix_agents::AgentDefinition]>,
    ) -> Self {
        Self {
            policy: ToolExecutionPolicy::ManagedProject(Box::new(PrivateProjectToolExecutor {
                manager: Arc::downgrade(manager),
                conversation_id,
                identity,
                #[cfg(test)]
                patch: RegistryToolExecutor::builtin_only(
                    ToolRegistry::private_project_patch(
                        std::path::PathBuf::new(),
                        String::new(),
                        String::new(),
                    ),
                    agent_catalog,
                ),
            })),
        }
    }

    pub fn builtin_only(
        registry: ToolRegistry,
        agent_catalog: Arc<[phoenix_agents::AgentDefinition]>,
    ) -> Self {
        Self::registry(RegistryToolExecutor::builtin_only(registry, agent_catalog))
    }

    pub fn with_mcp(
        registry: ToolRegistry,
        manager: Arc<crate::tools::mcp::McpClientManager>,
        agent_catalog: Arc<[phoenix_agents::AgentDefinition]>,
    ) -> Self {
        Self::registry(RegistryToolExecutor::with_mcp(
            registry,
            manager,
            agent_catalog,
        ))
    }

    fn registry(executor: RegistryToolExecutor) -> Self {
        Self {
            policy: ToolExecutionPolicy::Registry(Box::new(executor)),
        }
    }

    pub(super) fn named_coordinator(
        db: crate::db::Database,
        activation: Arc<crate::coordinator_extensions::ExtensionRuntime>,
        product_id: phoenix_core::domain::product_conversation::ProductConversationId,
        transcript_id: String,
        name: String,
        user_mcp_catalog: Option<Arc<crate::tools::mcp::McpClientManager>>,
    ) -> Self {
        let extensions = activation.bind_named(&product_id, &name);
        Self {
            policy: ToolExecutionPolicy::Named(Box::new(NamedCoordinatorToolExecutor {
                db,
                activation,
                product_id,
                transcript_id,
                name,
                user_mcp_catalog,
                extensions,
                predecessor_history: None,
            })),
        }
    }

    pub(super) fn with_named_predecessor_history(
        mut self,
        service: crate::api::global_read::GlobalReadService,
    ) -> Self {
        if let ToolExecutionPolicy::Named(executor) = &mut self.policy {
            if executor.activation.predecessor_history(&executor.name) {
                executor.predecessor_history =
                    Some(crate::coordinator_tools::named_previous_transcripts_tool(
                        service,
                        crate::api::global_read::PreviousTranscriptsBinding::new(
                            executor.product_id.clone(),
                            executor.transcript_id.clone(),
                        ),
                    ));
            }
        }
        self
    }

    fn map_registry(self, f: impl FnOnce(RegistryToolExecutor) -> RegistryToolExecutor) -> Self {
        match self.policy {
            ToolExecutionPolicy::Registry(executor) => Self::registry(f(*executor)),
            ToolExecutionPolicy::NoTools | ToolExecutionPolicy::Named(_) => self,
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(_) => self,
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(_) => self,
        }
    }

    #[must_use]
    pub fn with_coordinator_skill_catalog(
        self,
        catalog: Option<phoenix_skills::AuthenticatedCoordinatorSkillCatalog>,
    ) -> Self {
        self.map_registry(|registry| registry.with_coordinator_skill_catalog(catalog))
    }

    #[must_use]
    pub fn with_coordinator_user_skills_home(self, home: std::path::PathBuf) -> Self {
        self.map_registry(|registry| registry.with_coordinator_user_skills_home(home))
    }

    #[must_use]
    pub fn with_coordinator_extensions(
        self,
        extensions: Option<crate::coordinator_extensions::CoordinatorExtensions>,
    ) -> Self {
        self.map_registry(|registry| registry.with_coordinator_extensions(extensions))
    }

    #[must_use]
    pub fn with_writing_tools(self, tools: Option<WritingConversationTools>) -> Self {
        self.map_registry(|registry| registry.with_writing_tools(tools))
    }

    #[must_use]
    pub fn with_predecessor_tool(self, tool: Arc<dyn crate::tools::Tool>) -> Self {
        self.with_host_bound_tool(tool)
    }

    #[must_use]
    pub fn with_host_bound_tool(self, tool: Arc<dyn crate::tools::Tool>) -> Self {
        self.map_registry(|registry| registry.with_host_bound_tool(tool))
    }
}

#[async_trait]
impl ToolExecutor for ToolRegistryExecutor {
    fn has_conversation_skill(&self) -> bool {
        match &self.policy {
            ToolExecutionPolicy::Registry(executor) => executor.has_conversation_skill(),
            _ => false,
        }
    }

    fn permits_self_goal_tools(&self) -> bool {
        #[cfg(unix)]
        if matches!(&self.policy, ToolExecutionPolicy::ManagedProject(_)) {
            return false;
        }
        #[cfg(all(test, unix))]
        if matches!(&self.policy, ToolExecutionPolicy::PrivateProject(_)) {
            return false;
        }
        true
    }

    fn foreground_execution(&self, name: &str) -> crate::tools::ForegroundExecution {
        match &self.policy {
            ToolExecutionPolicy::Registry(executor) => executor.foreground_execution(name),
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(_) => crate::tools::ForegroundExecution::Serial,
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(_) => crate::tools::ForegroundExecution::Serial,
            // Named tools may have external side effects. Preserve call order.
            ToolExecutionPolicy::NoTools | ToolExecutionPolicy::Named(_) => {
                crate::tools::ForegroundExecution::Serial
            }
        }
    }

    async fn execute(&self, call: CheckedToolCall, ctx: ToolContext) -> Option<ToolOutput> {
        match &self.policy {
            ToolExecutionPolicy::NoTools => None,
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(executor) => {
                let Some(turn) = ctx.direct_turn_id() else {
                    return None;
                };
                if ctx.conversation_id != executor.conversation_id {
                    return None;
                }
                let manager = executor.manager.upgrade()?;
                let _acceptance_guard = manager
                    .lock_message_acceptance(&executor.conversation_id)
                    .await;
                let request_id = executor
                    .current(Some(turn.0), Some(ctx.working_dir()))
                    .await
                    .ok()?;
                let registration = manager
                    .private_followup_dispatch
                    .lock()
                    .await
                    .get(&executor.conversation_id)
                    .cloned()?;
                let (ordinal, permitted_path) = registration
                    .fixture_authority
                    .as_ref()?
                    .resolve(manager.db(), &request_id, ctx.working_dir().to_str()?)
                    .await
                    .ok()?;
                let (root, identity): (String, String) = sqlx::query_as(
                    "SELECT r.resource_identity, e.checkout_identity FROM product_creation_project_root_starts s JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.status='present' JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id WHERE s.request_id=?1 AND s.ordinal=?2"
                ).bind(&request_id).bind(ordinal).fetch_one(manager.db().pool()).await.ok()?;
                let root = std::path::PathBuf::from(root);
                if root != ctx.working_dir().join(permitted_path.split('/').next()?) {
                    return None;
                }
                let patch = RegistryToolExecutor::builtin_only(
                    ToolRegistry::private_project_patch(root, identity, permitted_path),
                    executor.patch.agent_catalog.clone(),
                );
                patch.execute(call, ctx).await
            }
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(executor) => {
                executor.execute_managed(call, ctx).await
            }
            ToolExecutionPolicy::Registry(executor) => executor.execute(call, ctx).await,
            ToolExecutionPolicy::Named(executor) => executor.execute(call, ctx).await,
        }
    }

    async fn definitions(&self) -> Vec<phoenix_llm::ToolDefinition> {
        self.definitions_for_language(crate::llm_language::LlmLanguage::default())
            .await
    }

    async fn definitions_for_language(
        &self,
        language: crate::llm_language::LlmLanguage,
    ) -> Vec<phoenix_llm::ToolDefinition> {
        match &self.policy {
            ToolExecutionPolicy::NoTools => Vec::new(),
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(executor) => {
                if executor.current(None, None).await.is_err() {
                    Vec::new()
                } else {
                    executor.patch.definitions_for_language(language).await
                }
            }
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(executor) => {
                if let (Ok(request), Some(manager)) = (
                    executor.current(None, None).await,
                    executor.manager.upgrade(),
                ) {
                    let policy: Result<String, _> = sqlx::query_scalar("SELECT p.git_policy FROM product_creation_projects p JOIN managed_project_members m ON m.request_id=p.request_id WHERE p.request_id=?1").bind(&request).fetch_one(manager.db().pool()).await;
                    let names = match policy.as_deref() {
                        Ok("managed") => manager
                            .db()
                            .managed_project_plan(&request)
                            .await
                            .ok()
                            .map(|plan| {
                                plan.roots()
                                    .iter()
                                    .filter_map(|root| {
                                        let phoenix_db::ManagedProjectRoot::Checkout {
                                            source, ..
                                        } = root
                                        else {
                                            return None;
                                        };
                                        let name = source.file_name()?.to_str()?;
                                        resolve_managed_checkout(plan.roots(), name)
                                            .ok()
                                            .map(|_| name.to_owned())
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        Ok("direct") => manager
                            .db()
                            .supplied_project_tool_roots(&request)
                            .await
                            .ok()
                            .map(|roots| {
                                let names: Vec<_> = roots
                                    .iter()
                                    .filter_map(|(_, path, _)| {
                                        std::path::Path::new(path)
                                            .file_name()?
                                            .to_str()
                                            .map(str::to_owned)
                                    })
                                    .collect();
                                names
                                    .iter()
                                    .filter(|name| {
                                        names.iter().filter(|other| *other == *name).count() == 1
                                    })
                                    .cloned()
                                    .collect::<Vec<_>>()
                            }),
                        _ => None,
                    };
                    if let Some(names) = names {
                        let mut definitions = managed_definitions();
                        for definition in &mut definitions {
                            if definition.name != "managed_recovery" {
                                definition
                                    .description
                                    .push_str(" Available checkout names: ");
                                definition
                                    .description
                                    .push_str(&serde_json::to_string(&names).unwrap_or_default());
                                definition.description.push('.');
                            }
                        }
                        definitions
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            }
            ToolExecutionPolicy::Registry(executor) => {
                executor.definitions_for_language(language).await
            }
            ToolExecutionPolicy::Named(executor) => executor.definitions().await,
        }
    }

    fn clearable_tool_names(&self) -> std::collections::HashSet<String> {
        match &self.policy {
            ToolExecutionPolicy::Registry(executor) => executor.clearable_tool_names(),
            ToolExecutionPolicy::Named(executor) => executor
                .predecessor_history
                .iter()
                .filter(|tool| tool.clearable())
                .map(|tool| tool.name().to_owned())
                .collect(),
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(_) => std::collections::HashSet::new(),
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(_) => std::collections::HashSet::new(),
            ToolExecutionPolicy::NoTools => std::collections::HashSet::new(),
        }
    }

    fn coordinator_skill_catalog(
        &self,
    ) -> Option<phoenix_skills::AuthenticatedCoordinatorSkillCatalog> {
        match &self.policy {
            ToolExecutionPolicy::Registry(executor) => executor.coordinator_skill_catalog(),
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(_) => None,
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(_) => None,
            ToolExecutionPolicy::NoTools | ToolExecutionPolicy::Named(_) => None,
        }
    }

    fn coordinator_user_skills_home(&self) -> Option<std::path::PathBuf> {
        match &self.policy {
            ToolExecutionPolicy::Registry(executor) => executor.coordinator_user_skills_home(),
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(_) => None,
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(_) => None,
            ToolExecutionPolicy::NoTools | ToolExecutionPolicy::Named(_) => None,
        }
    }

    fn coordinator_extension_prompt(&self) -> Option<String> {
        match &self.policy {
            ToolExecutionPolicy::Registry(executor) => executor.coordinator_extension_prompt(),
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(_) => None,
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(_) => None,
            ToolExecutionPolicy::NoTools | ToolExecutionPolicy::Named(_) => None,
        }
    }

    fn follows_user_mcp_catalog(&self) -> bool {
        match &self.policy {
            ToolExecutionPolicy::Named(executor) => {
                executor.activation.follows_user_mcp_catalog(&executor.name)
            }
            _ => false,
        }
    }

    async fn require_current_named_coordinator(&self) -> Result<(), String> {
        match &self.policy {
            ToolExecutionPolicy::NoTools | ToolExecutionPolicy::Registry(_) => {
                Err("Named Coordinator requires a named tool executor".into())
            }
            ToolExecutionPolicy::Named(executor) => executor.require_current().await,
            #[cfg(all(test, unix))]
            ToolExecutionPolicy::PrivateProject(_) => {
                Err("Named Coordinator requires a named tool executor".into())
            }
            #[cfg(unix)]
            ToolExecutionPolicy::ManagedProject(_) => {
                Err("Named Coordinator requires a named tool executor".into())
            }
        }
    }

    fn upgrade_to_work_mode(&self) {
        if let ToolExecutionPolicy::Registry(executor) = &self.policy {
            executor.upgrade_to_work_mode();
        }
    }
}

/// Adapter to use `ToolRegistry` as `ToolExecutor`
///
/// Uses `RwLock` for interior mutability so the registry can be swapped
/// at runtime (e.g., Explore -> Work mode transition after task approval).
struct RegistryToolExecutor {
    registry: std::sync::RwLock<ToolRegistry>,
    /// When set, MCP tools are resolved live from the manager on every
    /// `definitions()` and `execute()` call instead of being snapshotted
    /// into the registry. This means enable/disable and reload take effect
    /// immediately across all conversations.
    mcp_manager: Option<Arc<crate::tools::mcp::McpClientManager>>,
    /// Named-worker descriptions used to construct the base tool registry.
    agent_catalog: Arc<[phoenix_agents::AgentDefinition]>,
    writing_tools: Option<WritingConversationTools>,
    host_bound_tools: Vec<Arc<dyn crate::tools::Tool>>,
    coordinator_skill_catalog: Option<phoenix_skills::AuthenticatedCoordinatorSkillCatalog>,
    coordinator_user_skills_home: Option<std::path::PathBuf>,
    /// Operator-activated extensions for the Coordinator identity this
    /// executor serves. Distinct from `mcp_manager` so it cannot be confused
    /// with the ordinary conversation connection pool.
    coordinator_extensions: Option<crate::coordinator_extensions::CoordinatorExtensions>,
}

impl RegistryToolExecutor {
    /// Create an executor with built-in tools only (no MCP).
    /// Used for sub-agents which have a restricted tool set.
    #[allow(dead_code)]
    fn builtin_only(
        registry: ToolRegistry,
        agent_catalog: Arc<[phoenix_agents::AgentDefinition]>,
    ) -> Self {
        Self {
            registry: std::sync::RwLock::new(registry),
            mcp_manager: None,
            agent_catalog,
            writing_tools: None,
            host_bound_tools: Vec::new(),
            coordinator_skill_catalog: None,
            coordinator_user_skills_home: None,
            coordinator_extensions: None,
        }
    }

    /// Create an executor with built-in tools + live MCP tool resolution.
    /// MCP tools are resolved from the manager on every `definitions()` and
    /// `execute()` call, so enable/disable and reload take effect immediately.
    fn with_mcp(
        registry: ToolRegistry,
        manager: Arc<crate::tools::mcp::McpClientManager>,
        agent_catalog: Arc<[phoenix_agents::AgentDefinition]>,
    ) -> Self {
        Self {
            registry: std::sync::RwLock::new(registry),
            mcp_manager: Some(manager),
            agent_catalog,
            writing_tools: None,
            host_bound_tools: Vec::new(),
            coordinator_skill_catalog: None,
            coordinator_user_skills_home: None,
            coordinator_extensions: None,
        }
    }

    #[must_use]
    fn with_coordinator_skill_catalog(
        mut self,
        catalog: Option<phoenix_skills::AuthenticatedCoordinatorSkillCatalog>,
    ) -> Self {
        self.coordinator_skill_catalog = catalog;
        self
    }

    #[must_use]
    fn with_coordinator_user_skills_home(mut self, home: std::path::PathBuf) -> Self {
        self.coordinator_user_skills_home = Some(home);
        self
    }

    #[must_use]
    fn with_coordinator_extensions(
        mut self,
        extensions: Option<crate::coordinator_extensions::CoordinatorExtensions>,
    ) -> Self {
        self.coordinator_extensions = extensions;
        self
    }

    #[must_use]
    fn with_writing_tools(mut self, tools: Option<WritingConversationTools>) -> Self {
        self.writing_tools = tools;
        self
    }

    #[must_use]
    fn with_host_bound_tool(mut self, tool: Arc<dyn crate::tools::Tool>) -> Self {
        self.host_bound_tools.push(tool);
        self
    }

    /// Replace the inner `ToolRegistry` (e.g., after Explore -> Work mode transition).
    fn swap_registry(&self, new_registry: ToolRegistry) {
        let mut guard = self
            .registry
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = new_registry;
    }
}

#[async_trait]
impl ToolExecutor for RegistryToolExecutor {
    fn has_conversation_skill(&self) -> bool {
        self.registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_conversation_skill()
    }

    fn foreground_execution(&self, name: &str) -> crate::tools::ForegroundExecution {
        let registered = self
            .registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .foreground_execution(name);
        registered.unwrap_or_else(|| {
            if (self.mcp_manager.is_some()
                && name
                    .split_once("__")
                    .is_some_and(|(server, tool)| !server.is_empty() && !tool.is_empty()))
                || self
                    .coordinator_extensions
                    .as_ref()
                    .is_some_and(|extensions| extensions.runs_concurrently(name))
            {
                crate::tools::ForegroundExecution::Concurrent
            } else {
                crate::tools::ForegroundExecution::Serial
            }
        })
    }

    async fn execute(&self, call: CheckedToolCall, ctx: ToolContext) -> Option<ToolOutput> {
        let (name, input, expected_schema) = call.into_bound_parts();
        // Look up the tool while holding the read lock, then drop the guard
        // before the async .run() call (RwLockReadGuard is !Send).
        let tool = {
            let registry = self
                .registry
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            registry.find_tool(&name)
        };
        if let Some(t) = tool {
            if expected_schema
                .as_ref()
                .is_some_and(|expected| *expected != t.input_schema())
            {
                return Some(ToolOutput::error(
                    "EUNAVAIL: tool input schema changed before execution",
                ));
            }
            return Some(t.run(input, ctx).await);
        }

        // Fall back to live MCP tool resolution.
        if let Some(ref manager) = self.mcp_manager {
            if let Some(mcp_tool) = crate::tools::mcp::create_mcp_tool_by_name_with_schema(
                manager,
                &name,
                expected_schema.as_ref(),
            )
            .await
            {
                return Some(mcp_tool.run(input, ctx).await);
            }
        }

        // Coordinator extensions resolve under the same admission that
        // governs `definitions_for_language`.
        if let Some(ref extensions) = self.coordinator_extensions {
            if let Some(tool) = extensions.resolve(&name, expected_schema.as_ref()).await {
                return Some(tool.run(input, ctx).await);
            }
        }

        expected_schema.map(|_| {
            ToolOutput::error(
                "EUNAVAIL: tool is unavailable or its input schema changed before execution",
            )
        })
    }

    fn coordinator_skill_catalog(
        &self,
    ) -> Option<phoenix_skills::AuthenticatedCoordinatorSkillCatalog> {
        self.coordinator_skill_catalog.clone()
    }

    fn coordinator_user_skills_home(&self) -> Option<std::path::PathBuf> {
        self.coordinator_user_skills_home.clone()
    }

    fn coordinator_extension_prompt(&self) -> Option<String> {
        self.coordinator_extensions
            .as_ref()
            .map(|extensions| extensions.policy().prompt_block())
    }

    async fn definitions(&self) -> Vec<phoenix_llm::ToolDefinition> {
        self.definitions_for_language(crate::llm_language::LlmLanguage::default())
            .await
    }

    fn clearable_tool_names(&self) -> std::collections::HashSet<String> {
        self.registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clearable_tool_names()
    }

    async fn definitions_for_language(
        &self,
        language: crate::llm_language::LlmLanguage,
    ) -> Vec<phoenix_llm::ToolDefinition> {
        let mut defs = {
            let registry = self
                .registry
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            registry.definitions_for_language(language)
        };

        // Merge live MCP tool definitions (respects current disabled state).
        // Built-in names are checked to prevent shadowing; MCP full names
        // are also tracked to detect cross-server collisions.
        if let Some(ref manager) = self.mcp_manager {
            append_live_mcp_definitions(&mut defs, manager.tool_definitions().await, |_| false);
        }

        if let Some(ref extensions) = self.coordinator_extensions {
            let taken: std::collections::HashSet<String> =
                defs.iter().map(|d| d.name.clone()).collect();
            defs.extend(extensions.definitions(&taken).await);
        }

        if defs.len() > 50 {
            let deferred = defs.iter().filter(|d| d.defer_loading).count();
            if deferred == 0 {
                tracing::warn!(
                    total = defs.len(),
                    "Tool count exceeds 50 with no deferred tools -- accuracy may degrade. \
                     Consider disabling unused MCP servers or using a model that supports tool search."
                );
            }
        }

        defs
    }

    fn upgrade_to_work_mode(&self) {
        let registry = match self.writing_tools.clone() {
            Some(tools) => ToolRegistry::writing_parent(self.agent_catalog.to_vec(), tools)
                .expect("fresh Git-backed writing registry has no global writing capabilities"),
            None => ToolRegistry::direct(self.agent_catalog.to_vec()).with_propose_task(),
        };
        let registry = self
            .host_bound_tools
            .iter()
            .fold(registry, |registry, tool| {
                registry
                    .try_with_host_bound_tool(tool.clone())
                    .expect("fresh writing registry cannot collide with host-bound tools")
            });
        self.swap_registry(registry);
        tracing::info!("Tool registry upgraded to Git-backed writing mode");
    }
}

fn append_live_mcp_definitions(
    definitions: &mut Vec<phoenix_llm::ToolDefinition>,
    catalog: Vec<(String, phoenix_mcp::McpToolDef)>,
    is_reserved: impl Fn(&str) -> bool,
) {
    let mut seen: std::collections::HashSet<String> = definitions
        .iter()
        .map(|definition| definition.name.clone())
        .collect();
    for (server, tool) in catalog {
        let name = format!("{server}__{}", tool.name);
        if is_reserved(&name) || !seen.insert(name.clone()) {
            tracing::debug!(tool = %name, "MCP tool name conflicts with existing tool, skipping");
            continue;
        }
        definitions.push(phoenix_llm::ToolDefinition {
            name,
            description: tool.description,
            input_schema: tool.input_schema,
            defer_loading: true,
        });
    }
}

#[cfg(test)]
mod tool_registry_executor_tests {
    use super::*;
    use crate::tools::{Tool, ToolContext, ToolOutput};
    use async_trait::async_trait;
    use serde_json::{json, Value};

    #[test]
    fn live_catalog_preserves_reserved_names_and_keeps_other_tools_deferred() {
        let definition = |tool: &str, source: &str| {
            (
                "same-server".to_owned(),
                phoenix_mcp::McpToolDef {
                    name: tool.to_owned(),
                    description: source.to_owned(),
                    input_schema: serde_json::json!({"type": "object"}),
                },
            )
        };
        let mut definitions = vec![tool_search_definition()];
        append_live_mcp_definitions(
            &mut definitions,
            vec![
                definition("offline_extension", "must not replace the extension"),
                definition("ordinary", "first ordinary tool"),
                definition("ordinary", "duplicate ordinary tool"),
            ],
            |name| name == "same-server__offline_extension",
        );
        assert_eq!(definitions.len(), 2);
        assert_eq!(definitions[0].name, TOOL_SEARCH_NAME);
        assert_eq!(definitions[1].name, "same-server__ordinary");
        assert_eq!(definitions[1].description, "first ordinary tool");
        assert!(definitions[1].defer_loading);
    }

    #[tokio::test]
    async fn named_executor_rejects_a_catalog_manager_without_startup_opt_in() {
        let named = crate::named_coordinators::NamedCoordinators::parse(
            r#"
version = 1
[coordinators.helper]
enabled = true
instructions = "Use only approved extension tools."
"#,
        )
        .unwrap();
        let executor = Arc::new(ToolRegistryExecutor::named_coordinator(
            Database::open_in_memory().await.unwrap(),
            crate::coordinator_extensions::ExtensionRuntime::with_named_instructions_for_test(
                named,
            ),
            phoenix_core::domain::product_conversation::ProductConversationId::parse(
                "named-product",
            )
            .unwrap(),
            "transcript".into(),
            "helper".into(),
            Some(Arc::new(crate::tools::mcp::McpClientManager::new())),
        ));
        assert!(!executor.follows_user_mcp_catalog());
        assert!(executor
            .require_current_named_coordinator()
            .await
            .unwrap_err()
            .contains("catalog mode"));
        assert!(executor.definitions().await.is_empty());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn named_previous_transcripts_requires_opt_in_and_a_current_head() {
        use crate::api::global_read::GlobalReadService;
        use crate::coordinator_extensions::ExtensionRuntime;
        use crate::named_coordinators::NamedCoordinators;
        use phoenix_core::work_scope::ResourceScopeKey;

        async fn continue_head(db: &crate::db::Database, head: &str) -> String {
            let summary = "Synthetic predecessor";
            db.add_message(
                &uuid::Uuid::new_v4().to_string(),
                head,
                &crate::db::MessageContent::continuation(summary),
                None,
                None,
            )
            .await
            .unwrap();
            db.update_conversation_state(
                head,
                &ConvState::ContextExhausted {
                    summary: summary.into(),
                },
            )
            .await
            .unwrap();
            let opening = uuid::Uuid::new_v4().to_string();
            let (crate::db::ContinueOutcome::Created(next), _) = db
                .continue_conversation_with_intent(
                    head,
                    crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                        phoenix_workflow::ClientTurnKey::try_from(opening.as_str()).unwrap(),
                        summary.into(),
                    ),
                )
                .await
                .unwrap()
            else {
                panic!("expected a named successor");
            };
            db.add_message(
                &format!("{}:{opening}", next.id),
                &next.id,
                &crate::db::MessageContent::continuation(summary),
                None,
                None,
            )
            .await
            .unwrap();
            next.id
        }
        let manager = crate::runtime::scope_liveness_tests::test_manager().await;
        let db = manager.db();
        let (product, predecessor) =
            crate::runtime::named_coordinator_tests::provision(db, "helper").await;
        let head = continue_head(db, &predecessor).await;
        let executor = |history_setting: &str| {
            let named = NamedCoordinators::parse(&format!(
                "version = 1\n[coordinators.helper]\nenabled = true\ninstructions = 'Test'\n{history_setting}"
            ))
            .unwrap();
            ToolRegistryExecutor::named_coordinator(
                db.clone(),
                ExtensionRuntime::with_named_instructions_for_test(named),
                product.clone(),
                head.clone(),
                "helper".into(),
                None,
            )
            .with_named_predecessor_history(GlobalReadService::new(
                db.clone(),
                Arc::new(db.fts_retriever()),
            ))
        };
        let default = executor("");
        let opted_in = executor("predecessor_history = true");
        assert!(default.definitions().await.is_empty());
        assert!(default.clearable_tool_names().is_empty());
        assert_eq!(
            opted_in.clearable_tool_names(),
            ["previous_transcripts".to_owned()].into()
        );
        let definition = opted_in
            .definitions()
            .await
            .into_iter()
            .find(|definition| definition.name == "previous_transcripts")
            .expect("opt-in exposes previous_transcripts");
        let call =
            CheckedToolCall::cleared_for_test(definition.name, json!({"request": {"op": "list"}}))
                .with_input_schema(definition.input_schema);
        let ctx = ToolContext::new_without_filesystem(
            tokio_util::sync::CancellationToken::new(),
            head.clone(),
            manager.browser_sessions.clone(),
            manager.bash_handles.clone(),
            manager.llm_registry.clone(),
            manager.terminals.clone(),
            manager.tmux_registry.clone(),
            ResourceScopeKey::Unattached(head.clone()),
            crate::work_scope::ResourceAuthority::Restricted,
        );
        let result = opted_in.execute(call.clone(), ctx.clone()).await.unwrap();
        assert!(result.is_success(), "{}", result.output());
        let result: Value = serde_json::from_str(result.output()).unwrap();
        assert_eq!(result["outcome"], "listed");
        let transcripts = result["transcripts"].as_array().unwrap();
        assert_eq!(transcripts.len(), 1);
        assert_eq!(
            transcripts[0]["transcript_ref"],
            json!(format!("@transcript:{predecessor}"))
        );

        let denied = default.execute(call.clone(), ctx.clone()).await.unwrap();
        assert!(!denied.is_success() && denied.output().starts_with("EUNAVAIL:"));
        let successor = continue_head(db, &head).await;
        assert!(db
            .is_current_named_coordinator_transcript(&product, &successor)
            .await
            .unwrap());
        assert!(opted_in.definitions().await.is_empty());
        let denied = opted_in.execute(call, ctx).await.unwrap();
        assert!(!denied.is_success() && denied.output().starts_with("EUNAVAIL:"));
    }

    struct NamedMarker(&'static str);

    #[async_trait]
    impl Tool for NamedMarker {
        fn foreground_execution(&self) -> crate::tools::ForegroundExecution {
            crate::tools::ForegroundExecution::Serial
        }

        fn name(&self) -> &'static str {
            self.0
        }

        fn description(&self) -> String {
            "test marker".to_string()
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }

        async fn run(&self, _input: Value, _ctx: ToolContext) -> ToolOutput {
            ToolOutput::success("ok")
        }
    }

    #[tokio::test]
    async fn no_tools_cannot_upgrade_to_a_writing_registry() {
        let executor = ToolRegistryExecutor::no_tools();
        assert!(executor.definitions().await.is_empty());
        executor.upgrade_to_work_mode();
        assert!(executor.definitions().await.is_empty());
        assert!(executor.clearable_tool_names().is_empty());
    }

    #[tokio::test]
    async fn direct_keeps_global_writing_and_host_bound_predecessor() {
        let writing = WritingConversationTools::new(
            Arc::new(NamedMarker("search_conversations")),
            Arc::new(NamedMarker("read_conversation")),
            Arc::new(NamedMarker("query_database")),
            Arc::new(NamedMarker("send_conversation_message")),
        )
        .unwrap();
        let registry = ToolRegistry::writing_parent(Vec::new(), writing)
            .unwrap()
            .try_with_host_bound_tool(Arc::new(NamedMarker("previous_transcripts")))
            .unwrap();
        let executor = ToolRegistryExecutor::builtin_only(registry, Arc::from(Vec::new()));
        let names = executor
            .definitions()
            .await
            .into_iter()
            .map(|definition| definition.name)
            .collect::<std::collections::HashSet<_>>();
        assert!(names.contains("search_conversations"));
        assert!(names.contains("send_conversation_message"));
        assert!(names.contains("previous_transcripts"));
    }

    #[tokio::test]
    async fn explore_upgrade_preserves_host_bound_predecessor_without_global_authority() {
        let predecessor: Arc<dyn Tool> = Arc::new(NamedMarker("previous_transcripts"));
        let reminder: Arc<dyn Tool> = Arc::new(NamedMarker("reminders"));
        let registry = ToolRegistry::explore(
            "tasks",
            Vec::new(),
            crate::tools::ExploreToolPolicy::from_platform(
                &phoenix_core::platform::PlatformCapability::None {
                    details: "test".to_string(),
                },
            ),
        )
        .try_with_host_bound_tool(predecessor.clone())
        .unwrap()
        .try_with_host_bound_tool(reminder.clone())
        .unwrap();
        let executor = ToolRegistryExecutor::builtin_only(registry, Arc::from(Vec::new()))
            .with_predecessor_tool(predecessor)
            .with_host_bound_tool(reminder);

        let names = |definitions: Vec<phoenix_llm::ToolDefinition>| {
            definitions
                .into_iter()
                .map(|definition| definition.name)
                .collect::<std::collections::HashSet<_>>()
        };
        let before = names(executor.definitions().await);
        assert!(before.contains("previous_transcripts"));
        assert!(before.contains("reminders"));
        assert!(!before.contains("search_conversations"));
        assert!(!before.contains("send_conversation_message"));
        executor.upgrade_to_work_mode();
        let after = names(executor.definitions().await);
        assert!(after.contains("previous_transcripts"));
        assert!(after.contains("reminders"));
        assert!(!after.contains("search_conversations"));
        assert!(!after.contains("send_conversation_message"));
        assert!(after.contains("propose_task"));
    }

    #[tokio::test]
    async fn explore_upgrade_preserves_writing_tools_and_propose_task() {
        let predecessor: Arc<dyn Tool> = Arc::new(NamedMarker("previous_transcripts"));
        let executor = ToolRegistryExecutor::builtin_only(
            ToolRegistry::explore(
                "tasks",
                Vec::new(),
                crate::tools::ExploreToolPolicy::from_platform(
                    &phoenix_core::platform::PlatformCapability::None {
                        details: "test".to_string(),
                    },
                ),
            )
            .try_with_host_bound_tool(predecessor.clone())
            .unwrap(),
            Arc::from(Vec::new()),
        )
        .with_predecessor_tool(predecessor)
        .with_writing_tools(Some(
            WritingConversationTools::new(
                Arc::new(NamedMarker("search_conversations")),
                Arc::new(NamedMarker("read_conversation")),
                Arc::new(NamedMarker("query_database")),
                Arc::new(NamedMarker("send_conversation_message")),
            )
            .unwrap(),
        ));

        assert!(!executor
            .definitions()
            .await
            .iter()
            .any(|definition| definition.name == "search_conversations"));
        executor.upgrade_to_work_mode();
        assert!(executor
            .definitions()
            .await
            .iter()
            .any(|definition| definition.name == "search_conversations"));
        assert!(executor
            .definitions()
            .await
            .iter()
            .any(|definition| definition.name == "previous_transcripts"));
        assert!(executor
            .definitions()
            .await
            .iter()
            .any(|definition| definition.name == "propose_task"));
    }
}

#[cfg(test)]
mod registry_llm_client_tests {
    use super::*;

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn frozen_request_cannot_send_prepared_private_replay_through_reloaded_account() {
        use phoenix_core::domain::{
            llm_types::{EffectiveEffort, EffectiveServiceTier, PromptCacheKey},
            provider_replay::ProviderReplayUpdate,
            responses_replay::ResponsesResponseSet,
        };
        use phoenix_llm::CredentialSource;

        let directory = tempfile::tempdir().unwrap();
        let write_account = |name: &str| {
            let path = directory.path().join(format!("{name}.json"));
            std::fs::write(&path, format!(
                r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"e30.eyJleHAiOjQxMDI0NDQ4MDB9.","refresh_token":"test","account_id":"{name}"}}}}"#,
            )).unwrap();
            path
        };
        let first_path = write_account("account-a");
        let first_credential = phoenix_llm::CodexCredential::load(first_path).unwrap().0;
        let registry = Arc::new(ModelRegistry::new(&phoenix_llm::LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(Arc::clone(&first_credential)),
            ..Default::default()
        }));
        let client = Arc::new(Arc::new(RegistryLlmClient::new(
            Arc::clone(&registry),
            "gpt-6.2-sol".into(),
            Some("codex".into()),
        )));
        let frozen = Arc::clone(&client).freeze_for_request().unwrap();
        let first_route = frozen.continuation_route_key().unwrap();
        let db = crate::db::Database::open_in_memory().await.unwrap();
        db.create_conversation("frozen", "frozen", "/tmp", true, None, None)
            .await
            .unwrap();
        let policy = db
            .prepare_tool_availability(
                "frozen",
                &first_route,
                None,
                &[],
                &std::collections::BTreeSet::new(),
                &[],
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        let replay = ResponsesResponseSet {
            response_id: "response-a".into(),
            model: "gpt-6.2-sol".into(),
            owner_message_id: "owner-a".into(),
            public_content: vec![],
            output_items: vec![serde_json::json!({
                "type":"reasoning", "id":"reason-a", "encrypted_content":"account-a-private",
            })],
        };
        db.update_state_and_replay(
            "frozen",
            &ConvState::LlmRequesting { attempt: 1 },
            phoenix_time::utc_now(),
            &ProviderReplayUpdate::Responses(replay.clone()),
        )
        .await
        .unwrap();
        let request = LlmRequest {
            system: vec![],
            messages: vec![],
            provider_replay: None,
            output_replay: db.load_output_replay_state("frozen").await.unwrap(),
            tool_availability: policy.clone(),
            max_tokens: 100,
            effective_effort: EffectiveEffort::native_unknown(),
            service_tier: EffectiveServiceTier::Standard,
            telemetry: None,
            cache_key: PromptCacheKey::ephemeral(),
        };
        assert_eq!(request.output_replay, vec![replay.clone().into()]);
        first_credential.revoke().await;
        let second_path = write_account("account-b");
        assert!(
            registry
                .reload_codex_credential_with(Some(second_path))
                .credential_loaded
        );
        assert!(registry
            .current_codex_credential()
            .unwrap()
            .get()
            .await
            .is_some());
        let second = Arc::clone(&client).freeze_for_request().unwrap();
        assert_ne!(second.continuation_route_key().unwrap(), first_route);
        assert_eq!(frozen.continuation_route_key().unwrap(), first_route);
        let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::channel(1);
        let error = phoenix_time::timer::timeout(
            std::time::Duration::from_secs(2),
            frozen.complete_streaming(&request, &chunk_tx),
        )
        .await
        .expect("revoked originating credential must fail before transport")
        .unwrap_err();
        assert_eq!(error.kind, phoenix_llm::LlmErrorKind::Auth);
        assert!(error.message.contains("credential signed out"));
        assert_eq!(
            db.load_output_replay_state("frozen").await.unwrap(),
            vec![replay.into()]
        );
        let retained = db
            .prepare_tool_availability(
                "frozen",
                &first_route,
                None,
                &[],
                &std::collections::BTreeSet::new(),
                &[],
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(retained.continuation_id(), policy.continuation_id());
    }

    fn codex_registry() -> (tempfile::TempDir, Arc<ModelRegistry>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            br#"{"auth_mode":"chatgpt","tokens":{"access_token":"test","refresh_token":"test","account_id":"test"}}"#,
        )
        .unwrap();
        let credential = phoenix_llm::CodexCredential::load(path).unwrap().0;
        let registry = Arc::new(ModelRegistry::new(&phoenix_llm::LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(credential),
            ..Default::default()
        }));
        (dir, registry)
    }

    #[test]
    fn pinned_route_mismatch_is_not_a_retryable_network_failure() {
        let (_dir, registry) = codex_registry();
        let client = RegistryLlmClient::new(
            registry.clone(),
            "gpt-6.2-sol".to_string(),
            Some("openai_responses".to_string()),
        );
        let Err(error) = client.service() else {
            panic!("must not substitute Codex for the selected direct connection");
        };
        assert_eq!(error.kind, phoenix_llm::LlmErrorKind::InvalidRequest);
        assert!(client.continuation_route_key().is_err());
        assert!(!error.kind.is_auto_retryable());
        assert_eq!(
            error.message,
            "Model 'gpt-6.2-sol' is unavailable via access plan 'openai_responses'; available via: codex"
        );
        assert!(RegistryLlmClient::new(
            registry.clone(),
            "gpt-6.2-sol".to_string(),
            Some("codex".to_string())
        )
        .service()
        .is_ok());
        let missing = RegistryLlmClient::new(
            registry.clone(),
            "missing-model".to_string(),
            Some("codex".to_string()),
        );
        let error = missing.service().err().unwrap();
        assert_eq!(error.kind, phoenix_llm::LlmErrorKind::InvalidRequest);
        assert_eq!(
            error.message,
            "Model 'missing-model' is unavailable via access plan 'codex'"
        );
        let unpinned = RegistryLlmClient::new(registry, "gpt-6.2-sol".to_string(), None);
        let error = unpinned.service().err().unwrap();
        assert_eq!(error.kind, phoenix_llm::LlmErrorKind::Network);
        assert_eq!(
            error.message,
            "Model 'gpt-6.2-sol' is unavailable: no access plan serves it"
        );
    }

    #[tokio::test]
    async fn unavailable_pinned_route_preserves_durable_policy_and_replay_until_restored() {
        let (directory, registry) = codex_registry();
        let client =
            RegistryLlmClient::new(registry.clone(), "gpt-6.2-sol".into(), Some("codex".into()));
        let db = crate::db::Database::open_in_memory().await.unwrap();
        db.create_conversation("pinned", "pinned", "/tmp", true, None, None)
            .await
            .unwrap();
        let route = client.continuation_route_key().unwrap();
        let before = db
            .prepare_tool_availability(
                "pinned",
                &route,
                None,
                &[],
                &std::collections::BTreeSet::new(),
                &[],
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        sqlx::query("INSERT INTO active_provider_replay_state (conversation_id,provider,model,response_id,payload) VALUES ('pinned','anthropic','model','response','{}')").execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO active_responses_replay_sets (conversation_id,response_id,ordinal,model,owner_message_id,public_content,api_format) VALUES ('pinned','response',0,'gpt','owner','[]','responses')").execute(db.pool()).await.unwrap();
        registry.reload_codex_credential_with(None);
        let error = client.continuation_route_key().unwrap_err();
        assert_eq!(error.kind, phoenix_llm::LlmErrorKind::InvalidRequest);
        let stored: String = sqlx::query_scalar(
            "SELECT continuation_id FROM conversation_tool_contexts WHERE conversation_id='pinned'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(before.continuation_id(), Some(stored.as_str()));
        let count: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM active_provider_replay_state) + (SELECT COUNT(*) FROM active_responses_replay_sets)").fetch_one(db.pool()).await.unwrap();
        assert_eq!(count, 2);
        registry.reload_codex_credential_with(Some(directory.path().join("auth.json")));
        let restored_route = client.continuation_route_key().unwrap();
        assert_eq!(restored_route, route);
        let restored = db
            .prepare_tool_availability(
                "pinned",
                &restored_route,
                None,
                &[],
                &std::collections::BTreeSet::new(),
                &[],
                &[],
                phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
            )
            .await
            .unwrap();
        assert_eq!(before.continuation_id(), restored.continuation_id());
        let count: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM active_provider_replay_state) + (SELECT COUNT(*) FROM active_responses_replay_sets)").fetch_one(db.pool()).await.unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn continuation_limits_use_the_selected_connection() {
        let (_dir, registry) = codex_registry();
        let client = RegistryLlmClient::new(
            registry.clone(),
            "gpt-6.2-sol".to_string(),
            Some("codex".to_string()),
        );
        assert!(matches!(
            client.continuation_request_limits(),
            phoenix_llm::ContinuationRequestLimits::MaxInputItems { .. }
        ));
        let mismatch = RegistryLlmClient::new(
            registry,
            "gpt-6.2-sol".to_string(),
            Some("openai_responses".to_string()),
        );
        assert_eq!(
            mismatch.continuation_request_limits(),
            phoenix_llm::ContinuationRequestLimits::TokenWindowOnly
        );
    }
}

#[async_trait]
impl SvgArtifactRepository for DatabaseStorage {
    async fn lookup(
        &self,
        conversation_id: &str,
        invocation: &crate::tools::present_svg::SvgInvocationId,
    ) -> Result<Option<crate::tools::present_svg::SvgArtifactReference>, String> {
        self.db
            .svg_artifact_for_invocation(conversation_id, invocation)
            .await
            .map(|artifact| artifact.map(crate::db::SvgArtifact::into_reference))
            .map_err(|error| error.to_string())
    }
    async fn publish(
        &self,
        conversation_id: &str,
        invocation: &crate::tools::present_svg::SvgInvocationId,
        draft: crate::tools::present_svg::SvgArtifactDraft,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<phoenix_svg::SvgArtifactReference, String>>
    {
        use phoenix_db::workflow::LocalAuthorityResult;
        match self
            .db
            .publish_svg_artifact(conversation_id, invocation, &draft.metadata, &draft.svg)
            .await
        {
            LocalAuthorityResult::DurableFactEstablished(result) => {
                LocalAuthorityResult::DurableFactEstablished(
                    result
                        .map(crate::db::SvgArtifact::into_reference)
                        .map_err(|error| error.to_string()),
                )
            }
            LocalAuthorityResult::DurableFactUnclassified => {
                LocalAuthorityResult::DurableFactUnclassified
            }
        }
    }
}

#[cfg(test)]
mod self_goal_policy_tests {
    use super::*;

    struct NoSelfGoal;

    #[async_trait]
    impl ToolExecutor for NoSelfGoal {
        fn permits_self_goal_tools(&self) -> bool {
            false
        }

        async fn execute(&self, _call: CheckedToolCall, _ctx: ToolContext) -> Option<ToolOutput> {
            None
        }

        async fn definitions(&self) -> Vec<phoenix_llm::ToolDefinition> {
            Vec::new()
        }
    }

    #[test]
    fn arc_preserves_self_goal_denial() {
        let executor = Arc::new(Arc::new(NoSelfGoal));
        assert!(!executor.permits_self_goal_tools());
    }
}
