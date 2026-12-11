//! Effects produced by state transitions

use crate::state::{
    AssistantMessage, ContinuationSummaryRequest, SubAgentOutcome, SubAgentResult, ToolCall,
};
use chrono::{DateTime, Utc};
use phoenix_bash_display::display_command;
use phoenix_core::domain::db_schema::{
    AskReference, FileAttachment, ImageData, MessageContent, ToolContent, ToolContentImage,
    ToolResult, UsageData,
};
use phoenix_core::domain::llm_error_kind::LlmAttemptReason;
use phoenix_core::domain::llm_types::ContentBlock;
use phoenix_core::domain::sm_event::{
    DirectTurnAttemptAuthority, PreparedDirectTurnDelivery, PreparedDirectTurnPayload,
    SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnIdentity,
};
use phoenix_core::domain::tool_round::ToolRoundAssembly;
pub use phoenix_core::domain::tool_round::ToolRoundError as PersistError;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// Atomic persistence payload holding an assistant message and its supplied results.
/// Construction proves unique call/result identity correspondence; storage admission
/// additionally checks row ownership and tool-specific disposition.
#[derive(Debug, Clone)]
pub enum CheckpointData {
    ToolRound(ToolRoundAssembly),
}

#[derive(Debug, Clone, PartialEq)]
pub enum QuestionSettlement {
    Answered {
        content: MessageContent,
        origin: phoenix_core::domain::db_schema::InputOrigin,
    },
    Dismissed {
        marker: &'static str,
    },
}

/// Transcript payload owned by one steering-drain commit.
#[derive(Debug, Clone, PartialEq)]
pub struct SteeringDrainMessage {
    pub content: MessageContent,
    pub origin: phoenix_core::domain::db_schema::InputOrigin,
    pub display_data: Option<Value>,
    pub usage_data: Option<UsageData>,
    pub message_id: String,
}

/// Reducer-owned work that may run only after a steering drain commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteeringDrainPostCommit {
    StartLlmAndNotifyState,
    ContinueExistingLlm,
}

impl CheckpointData {
    /// Construct a checkpoint with one result for each unique assistant call.
    ///
    /// # Errors
    ///
    /// Returns an error when call/result identities do not correspond one-to-one.
    pub fn tool_round(
        assistant_message: AssistantMessage,
        tool_results: Vec<ToolResult>,
    ) -> Result<Self, PersistError> {
        ToolRoundAssembly::new(
            assistant_message,
            tool_results.into_iter().map(Into::into).collect(),
            std::iter::empty::<ToolResult>(),
        )
        .map(Self::ToolRound)
    }
}

pub use phoenix_core::domain::tool_result_identity::tool_result_message_id;

/// Effects to be executed after state transition
#[derive(Debug, Clone)]
pub enum Effect {
    /// Persist a message to the database
    PersistMessage {
        content: MessageContent,
        display_data: Option<Value>,
        usage_data: Option<UsageData>,
        /// The canonical message identifier (client-generated for user messages,
        /// server-generated for agent/tool messages)
        message_id: String,
        /// If true, skip the insert (and broadcast) when a message with this
        /// `message_id` already exists. Set only by code paths where the same
        /// effect may be re-emitted after crash recovery (e.g., steering-queue
        /// re-drain). Default `false` for normal write paths to avoid the
        /// extra `message_exists` query.
        idempotent: bool,
        /// Who caused the message. `SystemGenerated` unless a delegated
        /// decision records the deciding Coordinator.
        origin: phoenix_core::domain::db_schema::InputOrigin,
    },
    /// User input accepted by a parent interaction (approval feedback or question response).
    PersistUserInputMessage {
        origin: phoenix_core::domain::db_schema::InputOrigin,
        content: MessageContent,
        message_id: String,
    },
    /// Settle the pending blocking question: one transaction commits the
    /// settling message, the resolution, and the new state (REQ-AUQ-014).
    SettleQuestion {
        ask: AskReference,
        message_id: String,
        settlement: QuestionSettlement,
    },
    PersistAuthoritativeUserMessage {
        payload: Box<PreparedDirectTurnPayload>,
        authority: DirectTurnAttemptAuthority,
        idempotent: bool,
    },

    /// Persist the new state
    PersistState,
    /// Complete the owned cancellation notice after its settlement commits.
    CancellationCompleted { accepted_child: Option<String> },

    /// Make an LLM request
    RequestLlm,

    /// Complete an initial-turn creation using the authority that enqueued it.
    CompleteCreation {
        job_id: String,
        claim: phoenix_core::domain::creation_protocol::CreationClaim,
    },
    /// Atomically persist the initial message, complete the creation job, and
    /// commit the dispatchable runtime state under one current claim.
    MaterializeCreation {
        job_id: String,
        claim: phoenix_core::domain::creation_protocol::CreationClaim,
        content: MessageContent,
        display_data: Option<Value>,
        usage_data: Option<UsageData>,
        message_id: String,
    },

    /// Execute a tool (spawns as background task)
    ExecuteTool { tool: ToolCall },

    /// Eagerly broadcast the assistant message to SSE clients before tools run,
    /// so the UI can render the in-flight `tool_use` blocks during execution.
    /// Pairs with the later `PersistCheckpoint` that performs the DB write —
    /// the UI dedups the duplicate `sse_message` by `message_id`.
    /// Broadcast-only on purpose: persisting eagerly would create half-written
    /// history (`tool_use` without `tool_result`) that the LLM history builder
    /// and crash recovery do not expect.
    BroadcastAssistantMessage { message: AssistantMessage },

    /// Abort the currently running tool
    AbortTool { tool_use_id: String },

    /// Abort the currently running LLM request
    AbortLlm,

    /// Cancel all pending sub-agents
    CancelSubAgents {
        ids: Vec<String>,
        cause: crate::event::CancelCause,
    },

    /// Notify parent of sub-agent completion (sub-agent only)
    NotifyParent { outcome: SubAgentOutcome },

    /// Notify connected clients that conversation state changed. The executor
    /// reconstructs the wire payload from the authoritative `self.state`, so
    /// this variant deliberately carries no payload — a label here would be a
    /// parallel representation of the state the executor already serializes.
    NotifyStateChange,

    /// Notify connected clients that the agent finished its turn (parent only).
    NotifyAgentDone,

    /// Schedule a retry after a retryable LLM error. Carries the
    /// classified `reason` and any quota-reset timestamp from the
    /// upstream error so the executor can emit `SseEvent::LlmAttempt`
    /// (specs/llm-retry-visibility/, REQ-LRV-001) immediately before
    /// spawning the backoff sleep, surfacing retry context to the
    /// client during the otherwise-silent backoff window.
    ScheduleRetry {
        delay: Duration,
        attempt: u32,
        max_attempts: u32,
        reason: LlmAttemptReason,
        resets_at: Option<DateTime<Utc>>,
    },

    /// Atomically persist a complete checkpoint (REQ-BED-007, FM-2 Prevention)
    PersistCheckpoint { data: CheckpointData },

    /// Persist multiple tool results at once.
    /// Retained for sub-agent result persistence; normal tool rounds use `PersistCheckpoint`.
    #[allow(dead_code)]
    PersistToolResults { results: Vec<ToolResult> },

    /// Persist a UI-hidden system marker.
    ///
    /// System content is ignored by LLM history construction, while the non-empty
    /// display text keeps recovery heuristics from treating the previous tool
    /// result as an interrupted turn after runtime recreation.
    PersistHiddenSystemMarker {
        marker: &'static str,
        message_id: String,
    },

    /// Persist aggregated sub-agent results as a message
    PersistSubAgentResults {
        results: Vec<SubAgentResult>,
        /// `tool_use_id` of `spawn_agents` call - used to update its `display_data`
        spawn_tool_id: Option<String>,
        /// Stable identity for the standalone summary when no tool message exists.
        summary_message_id: String,
    },

    /// Request continuation summary from LLM (no tools) - REQ-BED-020
    RequestContinuation { request: ContinuationSummaryRequest },

    /// Atomically persist the threshold-crossing assistant response and the
    /// durable continuation operation before summary generation begins.
    BeginContinuation {
        request: ContinuationSummaryRequest,
        content: MessageContent,
        display_data: Option<Value>,
        usage_data: UsageData,
        message_id: String,
    },

    /// Atomically persist the accepted continuation summary for an operation.
    ContinuationCommit {
        request: ContinuationSummaryRequest,
        summary: String,
    },

    /// Notify client of context exhaustion - REQ-BED-021
    NotifyContextExhausted { summary: String },

    /// Adopt an approved task in the current conversation (REQ-BED-028).
    ///
    /// `task_file` (relative to the conversation cwd) is the canonical source:
    /// the executor rereads it and requires it to match the approved snapshot in
    /// the remaining fields. The executor commits the transition's new state with
    /// the approval.
    ApproveTask {
        task_file: String,
        title: String,
        priority: phoenix_core::task_source::Priority,
        plan: String,
        reviewed_proposal: Option<phoenix_core::domain::task_approval::ReviewedProposal>,
        /// `Some` when a Coordinator, not the user, decided.
        approved_by: Option<phoenix_core::domain::task_approval::TaskDecisionSource>,
    },
    /// Task completed or abandoned: finalize conversation state, mode, and cwd.
    /// Executor calls `finalize_conversation`, injects system message, broadcasts SSE.
    ResolveTask {
        system_message: String,
        repo_root: String,
    },

    /// Commit the reducer-selected FIFO batch, current reducer state, and exact
    /// queue removals as one storage transaction. The executor may publish the
    /// committed projection and perform `post_commit` only after success.
    CommitSteeringDrain {
        messages: Vec<SteeringDrainMessage>,
        post_commit: SteeringDrainPostCommit,
    },
}

#[must_use]
pub fn prepared_direct_turn_content(
    payload: &PreparedDirectTurnPayload,
) -> (MessageContent, Option<Value>) {
    payload.message_content_and_display_data()
}

impl Effect {
    #[allow(clippy::too_many_arguments)]
    pub fn persist_user_message(
        text: impl Into<String>,
        llm_text: Option<String>,
        images: Vec<ImageData>,
        files: Vec<FileAttachment>,
        message_id: String,
        user_agent: Option<String>,
        skill_invocation: Option<phoenix_core::domain::skill_invocation::SkillInvocation>,
        idempotent: bool,
    ) -> Self {
        let text = text.into();
        let submitted = SubmittedDirectTurnIdentity {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            text: text.clone(),
            images: images.clone(),
            files: files.clone().into_iter().map(Into::into).collect(),
            message_id,
            user_agent: user_agent.clone(),
            skill_invocation: skill_invocation.clone(),
            expansion_policy: SubmittedDirectTurnExpansionPolicy::ExpandReferences,
        };
        let delivery = PreparedDirectTurnDelivery {
            text,
            llm_text,
            images,
            files,
            user_agent,
            skill_invocation,
        };
        let payload = PreparedDirectTurnPayload::from_parts(submitted, delivery);
        let (content, display_data) = prepared_direct_turn_content(&payload);
        Effect::PersistMessage {
            content,
            display_data,
            usage_data: None,
            message_id: payload.message_id().to_string(),
            idempotent,
            origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
        }
    }

    /// Create an agent message effect with display data computed for bash commands.
    ///
    /// The `cwd` parameter is used to determine whether to strip cd prefixes from
    /// bash commands in the display (REQ-BASH-011).
    ///
    /// `final_attempt` is the `attempt` field of the `LlmRequesting` /
    /// `AwaitingContinuation` state being transitioned out of — i.e. how
    /// many tries the LLM took to produce this response. The helper
    /// stamps `retry_count = saturating_sub(1)` into the message's
    /// `display_data` so the UI can render a post-hoc `(retried Nx)`
    /// badge on the persisted assistant message (specs/llm-retry-visibility/
    /// REQ-LRV-006). 1 means "succeeded on first try"; the badge is
    /// hidden in that case.
    #[must_use]
    pub fn persist_agent_message(
        blocks: Vec<ContentBlock>,
        usage: Option<UsageData>,
        cwd: Option<&Path>,
        message_id: String,
        final_attempt: u32,
    ) -> Self {
        let mut display_data = cwd.and_then(|root| compute_bash_display_data(&blocks, root));
        let retry_count = final_attempt.saturating_sub(1);
        if retry_count > 0 {
            // Only stamp the key when we actually retried — keeps the
            // persisted JSON minimal for the common no-retry case and
            // lets the UI's `display_data?.retry_count > 0` check
            // double as a `display_data?.retry_count !== undefined`
            // guard.
            let display_obj =
                display_data.get_or_insert_with(|| Value::Object(serde_json::Map::new()));
            if let Some(map) = display_obj.as_object_mut() {
                map.insert(
                    "retry_count".to_string(),
                    Value::Number(serde_json::Number::from(retry_count)),
                );
            }
        }
        Effect::PersistMessage {
            content: MessageContent::agent(blocks),
            display_data,
            usage_data: usage,
            message_id,
            idempotent: false,
            origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
        }
    }

    #[allow(dead_code)] // Retained for test utilities; normal tool rounds use PersistCheckpoint
    pub fn persist_tool_message(
        tool_use_id: impl Into<String>,
        output: impl Into<String>,
        is_error: bool,
        display_data: Option<Value>,
        images: Vec<ToolContentImage>,
    ) -> Self {
        let tool_use_id = tool_use_id.into();
        let message_id = uuid::Uuid::new_v4().to_string();
        Effect::PersistMessage {
            content: MessageContent::Tool(ToolContent::with_images(
                tool_use_id.clone(),
                output.into(),
                is_error,
                images,
            )),
            display_data,
            usage_data: None,
            message_id,
            idempotent: false,
            origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
        }
    }

    #[must_use]
    pub fn notify_state_change() -> Self {
        Effect::NotifyStateChange
    }

    #[must_use]
    pub fn notify_agent_done() -> Self {
        Effect::NotifyAgentDone
    }

    #[must_use]
    pub fn execute_tool(tool: ToolCall) -> Self {
        Effect::ExecuteTool { tool }
    }

    /// Persist a fallback summary when an ordinary turn is rejected for context
    /// exhaustion before a continuation operation exists.
    pub fn persist_continuation_message(summary: impl Into<String>) -> Self {
        let summary = summary.into();
        Effect::PersistMessage {
            content: MessageContent::continuation(summary.clone()),
            display_data: None,
            usage_data: None,
            message_id: uuid::Uuid::new_v4().to_string(),
            idempotent: false,
            origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
        }
    }

    #[must_use]
    pub fn begin_continuation(
        request: ContinuationSummaryRequest,
        blocks: Vec<ContentBlock>,
        usage_data: UsageData,
        cwd: Option<&Path>,
        message_id: String,
        final_attempt: u32,
    ) -> Self {
        let Effect::PersistMessage {
            content,
            display_data,
            ..
        } = Self::persist_agent_message(
            blocks,
            Some(usage_data.clone()),
            cwd,
            message_id.clone(),
            final_attempt,
        )
        else {
            unreachable!("agent message constructor always persists a message")
        };
        Effect::BeginContinuation {
            request,
            content,
            display_data,
            usage_data,
            message_id,
        }
    }

    /// Create an atomic continuation commit effect.
    pub fn continuation_commit(
        request: ContinuationSummaryRequest,
        summary: impl Into<String>,
    ) -> Self {
        Effect::ContinuationCommit {
            request,
            summary: summary.into(),
        }
    }
}

/// Compute display data for bash commands in content blocks.
///
/// For each bash `tool_use` block, computes a simplified display string
/// using `display_command()` which strips cd prefixes when they match cwd.
///
/// Returns `Some(json)` with display info if there are bash commands,
/// `None` otherwise.
#[must_use]
pub fn compute_bash_display_data(blocks: &[ContentBlock], cwd: &Path) -> Option<Value> {
    let cwd_str = cwd.to_string_lossy();
    let mut bash_displays: Vec<Value> = Vec::new();

    for block in blocks {
        if let ContentBlock::ToolUse { id, name, input } = block {
            if name == "bash" {
                let display_input = if input.get("request").is_some() {
                    phoenix_core::domain::bash_types::BashInvocation::from_with_work_scope_target(
                        input.clone(),
                    )
                    .map(|invocation| invocation.to_context_tool_value())
                    .unwrap_or_else(|_| input.clone())
                } else {
                    input.clone()
                };
                let display = serde_json::from_value::<
                    phoenix_core::domain::bash_types::BashToolInput,
                >(display_input)
                .ok()
                .and_then(|input| bash_input_display(&input, &cwd_str))
                .or_else(|| legacy_bash_input_display(input, &cwd_str));
                if let Some(display) = display {
                    bash_displays.push(serde_json::json!({
                        "tool_use_id": id,
                        "display": display
                    }));
                }
            }
        }
    }

    if bash_displays.is_empty() {
        None
    } else {
        Some(serde_json::json!({ "bash": bash_displays }))
    }
}

fn bash_input_display(
    input: &phoenix_core::domain::bash_types::BashToolInput,
    cwd: &str,
) -> Option<String> {
    match input.op {
        phoenix_core::domain::bash_types::BashOp::Run => {
            input.cmd.as_deref().map(|cmd| display_command(cmd, cwd))
        }
        phoenix_core::domain::bash_types::BashOp::Peek => input
            .handle
            .as_deref()
            .map(|handle| format!("peek {handle}")),
        phoenix_core::domain::bash_types::BashOp::Wait => input.handle.as_deref().map(|handle| {
            let suffix = input
                .wait_seconds
                .map(|seconds| format!(" (up to {seconds}s)"))
                .unwrap_or_default();
            format!("wait {handle}{suffix}")
        }),
        phoenix_core::domain::bash_types::BashOp::Kill => input.handle.as_deref().map(|handle| {
            let signal = input.signal.map_or(
                "TERM",
                phoenix_core::domain::kill_signal::KillSignal::as_str,
            );
            format!("kill {handle} ({signal})")
        }),
    }
}
fn legacy_bash_input_display(input: &Value, cwd: &str) -> Option<String> {
    input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)
        .map(|cmd| display_command(cmd, cwd))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_bash_display_data_strips_cwd_for_legacy_command() {
        let blocks = vec![ContentBlock::ToolUse {
            id: "tool-1".to_string(),
            name: "bash".to_string(),
            input: serde_json::json!({ "command": "cd /repo && cargo test" }),
        }];

        let display = compute_bash_display_data(&blocks, Path::new("/repo")).unwrap();
        assert_eq!(display["bash"][0]["display"], "cargo test");
    }

    #[test]
    fn scoped_bash_envelope_uses_the_existing_display_projection() {
        let blocks = [ContentBlock::ToolUse {
            id: "tool-1".into(),
            name: "bash".into(),
            input: serde_json::json!({"request": {
                "op": "run", "cmd": "cd /repo && cargo test", "work_scope_id": "scope"
            }}),
        }];
        let display = compute_bash_display_data(&blocks, Path::new("/repo")).unwrap();
        assert_eq!(display["bash"][0]["display"], "cargo test");
    }
}
