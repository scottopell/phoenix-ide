//! Pure state transition functions
//!
//! Two entry points:
//! - `transition()`: handles all events (user events + executor events)
//! - `handle_outcome()`: handles executor-produced outcomes via typed channels
//!
//! REQ-BED-001: Pure State Transitions
//! REQ-BED-002: User Message Handling
//! REQ-BED-003: LLM Response Processing
//! REQ-BED-004: Tool Execution Coordination
//! REQ-BED-005: Cancellation Handling
//! REQ-BED-006: Error Recovery

use super::effect::{compute_bash_display_data, CheckpointData, QuestionSettlement};
use super::event::{
    CancelCause, CoreEvent, CredentialFailureCause, ParentEvent, ParentOnlyEvent, SubAgentEvent,
    SubAgentOnlyEvent,
};
use super::outcome::{EffectOutcome, InvalidOutcome, LlmOutcome, PersistOutcome, ToolExecOutcome};
use super::state::{
    AssistantMessage, ContextExhaustionBehavior, ContinuationSummaryRequest, CoreState, ModeKind,
    OverloadRetryGuidance, ParentState, RecoverableContinuationFailure, RecoveryKind,
    RecoveryResumeTarget, ServerOverloadPhase, ServerOverloadRetry, ServerOverloadTarget,
    SubAgentOutcome, SubAgentResult, SubAgentState, TaskApprovalHandoff, TaskApprovalOutcome,
    ToolCall, ToolInput,
};
use super::{ConvContext, ConvState, Effect, Event};
use phoenix_core::domain::conversation_goal::ToolRoundResult;
use phoenix_core::domain::db_schema::{AskReference, ErrorKind, ToolResult, UsageData};
use phoenix_core::domain::llm_error_kind::LlmAttemptReason;
use phoenix_core::domain::mode_context::ModeContext;
use phoenix_core::domain::retry_policy::{
    AutoRetryPolicy, LlmFailureObservation, GENERIC_MAX_ATTEMPTS, OVERLOAD_MAX_ATTEMPTS,
};
use phoenix_core::domain::sub_agent_result::{continued_child_result, continued_child_run_id};
use phoenix_core::domain::task_approval::DelegatedChoice;
use phoenix_core::domain::tool_round::{
    result_for_invocation, validate_response_tool_calls, ToolRoundAssembly, ToolRoundError,
};
use std::path::Path;
use std::time::Duration;
use thiserror::Error;

/// Stable marker persisted as a hidden system message when the user dismisses
/// an `ask_user_question` panel without answering. Recovery uses this to
/// distinguish deliberate dismissal from an interrupted tool turn.
pub const USER_QUESTION_DISMISSED_MARKER: &str = "[ask-user-question-dismissed]";

/// Stable marker persisted as a hidden system message when the user dismisses
/// a persisted error (`DismissError`). Without it, a usage-limit error that
/// occurred after a tool result would persist as `Idle` with a trailing tool
/// result, and the restart recovery heuristic (`should_auto_continue`) would
/// auto-continue the exact turn the user dismissed. The marker becomes the
/// last message, so recovery sees a deliberate dismissal and stays `Idle`.
pub const ERROR_DISMISSED_MARKER: &str = "[error-dismissed]";

/// Tool name of an ordinary conversation's self-close (REQ-WL-002f).
pub const SELF_CLOSE_TOOL_NAME: &str = "close_conversation";

/// Statuses a task file may be in for `propose_task` to accept it.
const ACCEPTABLE_PROPOSE_STATUSES: &[taskmd_core::constants::Status] = &[
    taskmd_core::constants::Status::Ready,
    taskmd_core::constants::Status::InProgress,
    taskmd_core::constants::Status::Brainstorming,
];

/// Validated snapshot of a task file at the moment `propose_task` was called.
///
/// `task_file` is normalised to a forward-slash path relative to the
/// conversation cwd; `title`/`priority` come from the [`TaskSource`] (taskmd
/// filenames carry both; plain-markdown files take the body's `# H1` and a
/// `p2` default).
#[derive(Debug)]
struct TaskFileSnapshot {
    task_file: String,
    title: String,
    priority: phoenix_core::task_source::Priority,
    /// The authoritative file bytes, exactly as read from disk (untrimmed).
    /// Review and approval use this verbatim, so it must equal the file
    /// byte-for-byte (REQ-PROJ-033).
    body_raw: String,
    source: phoenix_core::task_source::TaskSource,
}

/// Read and validate a task file referenced by `propose_task`.
///
/// The task file may be either a taskmd 1.0 filename (`NNNNN-pX-status--slug.md`
/// — id/priority/status/slug come from the filename; this form is *required* to
/// live under the project's tasks dir) or any other markdown file anywhere in
/// the worktree (a plain task brief — title from the body's `# H1`, priority
/// defaults to `p2`). See [`phoenix_core::task_source::TaskSource`].
///
/// The state machine treats this read as a deterministic data-load — like
/// reading the conversation cwd off disk — not as an external side effect.
/// All I/O is local to the worktree, synchronous, and bounded.
fn resolve_task_file(
    cwd: &Path,
    tasks_dir_name: &str,
    task_file: &str,
) -> Result<TaskFileSnapshot, String> {
    use phoenix_core::task_source::TaskSource;

    if task_file.is_empty() {
        return Err("task_file is required".to_string());
    }
    let rel_path = Path::new(task_file);
    if rel_path.is_absolute() {
        return Err(format!(
            "task_file must be a relative path (got '{task_file}')"
        ));
    }
    // Reject `..` components: a path like `tasks/../other/foo.md` has
    // `tasks` as its first component but escapes the tree once joined to
    // cwd. PatchTool enforces the same rule.
    if rel_path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "task_file must not contain '..' components (got '{task_file}')"
        ));
    }

    let filename = rel_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("task_file has no filename component: '{task_file}'"))?;
    let source = TaskSource::detect(filename)
        .ok_or_else(|| format!("task_file must be a markdown file (.md) (got '{task_file}')"))?;

    let first_component = rel_path
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_str());

    match &source {
        TaskSource::Taskmd { status, .. } => {
            // A taskmd-named file is required to live under the project's tasks
            // dir — that's where `taskmd validate` (and the project's task
            // tooling generally) expects taskmd files. A plain `.md` brief that
            // wants to live elsewhere just must not use the taskmd naming.
            if first_component != Some(tasks_dir_name) {
                return Err(format!(
                    "taskmd-named task files must be under {tasks_dir_name}/ (got '{task_file}'). \
                     Use a non-taskmd `.md` filename if you want it elsewhere."
                ));
            }
            if !ACCEPTABLE_PROPOSE_STATUSES.contains(status) {
                let allowed: Vec<&str> = ACCEPTABLE_PROPOSE_STATUSES
                    .iter()
                    .map(taskmd_core::constants::Status::as_str)
                    .collect();
                return Err(format!(
                    "task file status '{status}' cannot be proposed for approval. \
                     Acceptable statuses: {}.",
                    allowed.join(", ")
                ));
            }
        }
        TaskSource::PlainMarkdown { .. } => {
            // Any markdown file inside the worktree is acceptable as a plain
            // task brief. (Keeping plain-markdown task files *outside* the
            // tasks dir is a convention the agent prompt recommends, not a
            // hard rule — there is nothing structurally wrong with one there.)
        }
    }

    let abs_path = cwd.join(rel_path);
    let meta = abs_path.symlink_metadata().map_err(|e| {
        format!(
            "Failed to read task file '{task_file}': {e}. \
             Create the file in your working directory before calling propose_task."
        )
    })?;
    // The task file must be a plain regular file: a symlink would show the
    // target's contents in the approval reader while the link itself could change
    // after review, so the approved plan wouldn't match what was reviewed
    // (and a symlink could also point outside the worktree).
    if !meta.file_type().is_file() {
        return Err(format!(
            "task_file '{task_file}' must be a regular file — not a symlink, directory, \
             or special file."
        ));
    }
    // Belt-and-suspenders against an intermediate symlink in the path that
    // escapes the worktree (the lexical `..` check doesn't catch those):
    // resolve everything and confirm it stays under `cwd`.
    let abs_canon = abs_path
        .canonicalize()
        .map_err(|e| format!("Failed to resolve task file '{task_file}': {e}"))?;
    let cwd_canon = cwd
        .canonicalize()
        .map_err(|e| format!("Failed to resolve the working directory: {e}"))?;
    if !abs_canon.starts_with(&cwd_canon) {
        return Err(format!(
            "task_file '{task_file}' resolves outside your working directory. \
             The task file must be a real file inside the worktree."
        ));
    }
    let body = std::fs::read_to_string(&abs_path)
        .map_err(|e| format!("Failed to read task file '{task_file}': {e}"))?;

    let title = source.title(&body);
    let priority = source.priority();
    Ok(TaskFileSnapshot {
        task_file: task_file.replace('\\', "/"),
        title,
        priority,
        body_raw: body,
        source,
    })
}

/// The retry-budget ceiling for retryable LLM errors. Surfaced via
/// `SseEvent::LlmAttempt.max_attempts` on every retry-scheduling event
/// so the client can render `(retry K/N <reason>)` (specs/llm-retry-visibility/
/// REQ-LRV-001). `pub` exposure is for the executor's
/// `Effect::ScheduleRetry` handler, which sends the value on the wire.
pub const MAX_RETRY_ATTEMPTS: u32 = GENERIC_MAX_ATTEMPTS;
pub const MAX_OVERLOAD_ATTEMPTS: u32 = OVERLOAD_MAX_ATTEMPTS;

/// Stamp `retry_count = saturating_sub(1)` onto an assistant message's
/// `display_data` (the JSON-blob form `Option<serde_json::Value>`) iff
/// the final attempt count is > 1. No-op for first-try successes so
/// the persisted JSON stays minimal and the UI's
/// `retry_count > 0` check doubles as a presence check. Used by both
/// the `persist_agent_message` helper (no-tool `LlmResponse` path) and
/// the tool-round inline `assistant_message` build
/// (`handle_core_llm_response`'s `ToolExecuting` branch). Specs:
/// `specs/llm-retry-visibility/` REQ-LRV-006.
fn stamp_retry_count(display_data: &mut Option<serde_json::Value>, final_attempt: u32) {
    let retry_count = final_attempt.saturating_sub(1);
    if retry_count == 0 {
        return;
    }
    let display_obj =
        display_data.get_or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if let Some(map) = display_obj.as_object_mut() {
        map.insert(
            "retry_count".to_string(),
            serde_json::Value::Number(serde_json::Number::from(retry_count)),
        );
    }
}

/// Project a runtime `ErrorKind` onto the retryable
/// `LlmAttemptReason` variants. `is_auto_retryable()` is the gate for
/// `Effect::ScheduleRetry`; this helper is the wire-side projection of
/// the same predicate. Timeout remains distinct from a network failure so
/// retry visibility preserves the terminal attempt reason.
fn error_kind_to_attempt_reason(kind: &ErrorKind) -> LlmAttemptReason {
    match kind {
        ErrorKind::RateLimit => LlmAttemptReason::RateLimit,
        // A malformed response is retryable; its transient retry banner reuses
        // the `server_error` reason rather than widening the spec'd
        // `server_error` wire reason rather than adding another class.
        ErrorKind::ServerError | ErrorKind::InvalidResponse => LlmAttemptReason::ServerError,
        ErrorKind::ServerOverloaded => LlmAttemptReason::ServerOverloaded,
        ErrorKind::Network => LlmAttemptReason::Network,
        ErrorKind::TimedOut => LlmAttemptReason::TimedOut,
        // Non-retryable kinds. `db::ErrorKind::is_auto_retryable` admits
        // exactly the four kinds matched above, and every caller guards on it
        // before reaching here, so a non-retryable kind landing in this arm is
        // a runtime invariant violation. Log it (a wrong `reason` on the wire
        // is a capability gap, not a crash — keep returning a well-formed
        // value rather than panicking the conversation).
        ErrorKind::Auth
        | ErrorKind::UsageLimitReached
        | ErrorKind::InvalidRequest
        | ErrorKind::PromptRejected
        | ErrorKind::Cancelled
        | ErrorKind::SubAgentError
        | ErrorKind::ContextExhausted
        | ErrorKind::ContextCapacityConflict
        | ErrorKind::PlannedContextPressure
        | ErrorKind::OutputTokensExhausted
        | ErrorKind::TurnLimitExhausted
        | ErrorKind::ContentFilter
        | ErrorKind::ConnectivityUnavailable => {
            tracing::error!(
                ?kind,
                "error_kind_to_attempt_reason reached with a non-retryable kind; \
                 is_auto_retryable() guard should preclude this — defaulting wire reason to network"
            );
            LlmAttemptReason::Network
        }
    }
}

/// Discriminator for a `propose_task` tool call found in an LLM response: the
/// payload either parsed into the typed input or failed serde (carrying the
/// error string). Both cases are intercepted in the same arm of
/// `transition_parent`; this enum keeps the dispatch exhaustive without an
/// `unreachable!()`. See task 13018 follow-up.
enum ProposeTaskCall<'a> {
    Typed(&'a super::state::ProposeTaskInput),
    Malformed(&'a str),
}

/// Sibling of [`ProposeTaskCall`] for `ask_user_question`.
enum AskUserQuestionCall<'a> {
    Typed(&'a super::state::AskUserQuestionInput),
    Malformed(&'a str),
}

/// Result of a state transition
#[derive(Debug, Clone)]
pub struct TransitionResult {
    pub new_state: ConvState,
    pub effects: Vec<Effect>,
}

impl TransitionResult {
    #[must_use]
    pub fn new(state: ConvState) -> Self {
        Self {
            new_state: state,
            effects: vec![],
        }
    }

    #[must_use]
    pub fn with_effect(mut self, effect: Effect) -> Self {
        self.effects.push(effect);
        self
    }

    #[allow(dead_code)] // Builder method
    #[must_use]
    pub fn with_effects(mut self, effects: impl IntoIterator<Item = Effect>) -> Self {
        self.effects.extend(effects);
        self
    }
}

/// Errors that can occur during transition.
///
/// Every variant is either payload-free or carries structured data. In
/// particular `InvalidTransition` carries `&'static str` discriminators
/// sourced from [`ConvState::variant_name`] / [`Event::variant_name`]
/// instead of a `format!("{state:?}/{event:?}")` dump — task 24682
/// follow-up. This means `Display`-formatting a `TransitionError`
/// anywhere in the codebase produces output that is always safe to
/// show to humans, never leaks the internal `Debug` shape of
/// `ConvState` or `Event`, and never embeds payload data.
#[derive(Debug, Error)]
pub enum TransitionError {
    #[error("Invalid tool round: {0}")]
    InvalidToolRound(#[from] ToolRoundError),
    #[error("Agent is busy, cannot accept message (cancel current operation first)")]
    AgentBusy,
    #[error("Cancellation in progress")]
    CancellationInProgress,
    #[error("Context window exhausted, please start a new conversation")]
    ContextExhausted,
    #[error("Conversation is awaiting task approval")]
    AwaitingTaskApproval,
    #[error("Conversation is awaiting user response to questions")]
    AwaitingUserResponse,
    #[error("Conversation has reached terminal state (completed or abandoned)")]
    ConversationTerminal,
    #[error("Conversation error does not allow a new message; start a new conversation")]
    NonResumableError,
    #[error("Invalid transition: no arm for state={state} event={event}")]
    InvalidTransition {
        /// Variant name of the `ConvState` that didn't have a matching
        /// transition arm, e.g. `"Idle"`. Populated via
        /// [`ConvState::variant_name`]. Never contains payload data.
        state: &'static str,
        /// Variant name of the `Event` we were trying to apply, e.g.
        /// `"UserCancel"`. Populated via [`Event::variant_name`].
        /// Never contains payload data.
        event: &'static str,
    },
}

/// Synchronously check whether a `UserMessage` event would be accepted by
/// `transition()` for the given parent-conversation state.
///
/// Returns `Ok(())` if the state would accept (and persist + send to LLM) a
/// user message. Returns the same `TransitionError` variant `transition()`
/// would produce, so callers can map it to a typed HTTP error.
///
/// Used by the `/api/conversations/:id/chat` handler to fail-fast with a 409
/// instead of silently queueing the event into a runtime executor that will
/// drop it when the executor wakes and observes a rejecting state. Without
/// this precheck the chat POST returns 200, the optimistic UI transitions to
/// `awaiting_llm`, and the only signal of rejection is a server-side log line
/// (`"Transition rejected"`) — leaving the UI permanently in optimistic
/// `awaiting_llm` while the server stays in the rejecting state.
///
/// The arms here mirror the rejection arms of `transition_core` and
/// `transition_parent` for `UserMessage` events. Drift is caught by
/// `prop_check_user_message_acceptable_matches_transition` in proptests.rs.
///
/// Only valid for parent (top-level) conversations. Sub-agent conversations
/// don't accept chat HTTP traffic.
///
/// # Errors
///
/// Returns [`TransitionError`] when the conversation is in a state that does
/// not accept a new user message.
pub fn check_user_message_acceptable(state: &ConvState) -> Result<(), TransitionError> {
    match state {
        ConvState::Idle => Ok(()),
        ConvState::Error { error_kind, .. } if error_kind.is_user_resumable() => Ok(()),
        ConvState::Error { .. } => Err(TransitionError::NonResumableError),

        // transition_core: AgentBusy
        ConvState::ServerOverloadRetrying { retry }
            if matches!(retry.target, ServerOverloadTarget::Continuation { .. }) =>
        {
            Err(TransitionError::ContextExhausted)
        }
        ConvState::LlmRequesting { .. }
        | ConvState::ServerOverloadRetrying { .. }
        | ConvState::SeededLlmRequesting { .. }
        | ConvState::ToolExecuting { .. }
        | ConvState::AwaitingSubAgents { .. } => Err(TransitionError::AgentBusy),

        // transition_core: CancellationInProgress
        ConvState::CancellingTool { .. } | ConvState::CancellingSubAgents { .. } => {
            Err(TransitionError::CancellationInProgress)
        }

        // transition_parent: explicit reject arms
        ConvState::AwaitingTaskApproval { .. } => Err(TransitionError::AwaitingTaskApproval),
        ConvState::AwaitingUserResponse { .. } => Err(TransitionError::AwaitingUserResponse),
        ConvState::ContextExhausted { .. } => Err(TransitionError::ContextExhausted),
        ConvState::HandedOff { .. } | ConvState::Terminal => {
            Err(TransitionError::ConversationTerminal)
        }

        // No explicit arm in transition_core/transition_parent — falls through
        // to the catch-all `InvalidTransition`. Enumerated explicitly so
        // adding a new state forces a decision here.
        ConvState::AwaitingRecovery { .. }
        | ConvState::AwaitingContinuation { .. }
        | ConvState::RecoverableContinuationFailure { .. }
        | ConvState::Provisioning { .. }
        | ConvState::CreationFailed { .. }
        | ConvState::CreationCancelled { .. }
        | ConvState::Completed { .. }
        | ConvState::Failed { .. } => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: "UserMessage",
        }),
    }
}

/// Pure transition function — compatibility wrapper.
///
/// Dispatches to `transition_parent` or `transition_sub_agent` based on
/// `context.is_sub_agent`. `ConvState`/`Event` are converted to the split types,
/// the result is converted back to `ConvState`. This preserves the existing API
/// while the split functions enforce structural type safety.
///
/// REQ-BED-001: This function is pure - given the same inputs, it always
/// produces the same outputs, with no I/O side effects.
///
/// # Errors
///
/// Returns [`TransitionError`] when the event is not valid for the current
/// state.
#[allow(clippy::too_many_lines, clippy::wildcard_enum_match_arm)]
pub fn transition(
    state: &ConvState,
    context: &ConvContext,
    event: Event,
) -> Result<TransitionResult, TransitionError> {
    if let Event::LlmResponse {
        content,
        tool_calls,
        ..
    } = &event
    {
        validate_response_tool_calls(content, tool_calls)?;
    }
    let event = match event {
        Event::ToolRoundComplete {
            tool_use_id,
            result,
        } => {
            if result.tool_use_id() != tool_use_id {
                return Err(TransitionError::InvalidTransition {
                    state: state.variant_name(),
                    event: "ToolRoundComplete",
                });
            }
            Event::ToolRoundComplete {
                tool_use_id,
                result,
            }
        }
        Event::ToolComplete {
            tool_use_id,
            result,
        } => Event::ToolComplete {
            result: result_for_invocation(result, &tool_use_id),
            tool_use_id,
        },
        Event::SpawnAgentsComplete {
            tool_use_id,
            result,
            spawned,
        } => Event::SpawnAgentsComplete {
            result: result_for_invocation(result, &tool_use_id),
            tool_use_id,
            spawned,
        },
        event => event,
    };
    if matches!(
        &event,
        Event::LlmError {
            error_kind: ErrorKind::ServerOverloaded,
            ..
        } | Event::ContinuationError {
            error_kind: ErrorKind::ServerOverloaded,
            ..
        }
    ) && !state.is_terminal()
        && !matches!(state, ConvState::ContextExhausted { .. })
    {
        return Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        });
    }
    if let ConvState::ServerOverloadRetrying { retry } = state {
        if matches!(retry.target, ServerOverloadTarget::Continuation { .. })
            && matches!(&event, Event::UserMessage { .. })
        {
            return Err(TransitionError::ContextExhausted);
        }
        if matches!(retry.phase, ServerOverloadPhase::InFlight) {
            if let Event::LlmResponse { .. } = event {
                if context.is_sub_agent {
                    return transition(&overload_in_flight_state(retry), context, event);
                }
            }
            if let Event::LlmError {
                message,
                error_kind,
                observed_at,
                observation,
                ..
            } = &event
            {
                if error_kind.is_auto_retryable() {
                    let result = continue_overload_after_mixed_transient(
                        retry,
                        context,
                        message,
                        error_kind,
                        observation.as_ref(),
                        *observed_at,
                    )?;
                    return Ok(if context.is_sub_agent {
                        finish_sub_agent_overload_error(result)
                    } else {
                        result
                    });
                }
                if context.is_sub_agent
                    || !matches!(
                        &event,
                        Event::LlmError {
                            error_kind: ErrorKind::Auth,
                            recovery_in_progress: true,
                            ..
                        }
                    )
                {
                    return transition(&overload_in_flight_state(retry), context, event);
                }
            }
        }
    }
    if let ConvState::ServerOverloadRetrying { retry } = state {
        if let ServerOverloadTarget::Continuation {
            operation_id,
            rejected_tool_calls,
        } = &retry.target
        {
            let is_matching_continuation = match &event {
                Event::ContinuationError {
                    operation_id: event_operation_id,
                    ..
                }
                | Event::ContinuationServerOverloaded {
                    operation_id: event_operation_id,
                    ..
                }
                | Event::ContinuationResponse {
                    operation_id: event_operation_id,
                    ..
                }
                | Event::ContinuationFailed {
                    operation_id: event_operation_id,
                    ..
                } => event_operation_id == operation_id,
                _ => false,
            };
            if !is_matching_continuation
                && matches!(
                    &event,
                    Event::ContinuationError { .. }
                        | Event::ContinuationServerOverloaded { .. }
                        | Event::ContinuationResponse { .. }
                        | Event::ContinuationFailed { .. }
                )
            {
                return Ok(TransitionResult::new(state.clone()));
            }
            if matches!(retry.phase, ServerOverloadPhase::InFlight)
                && is_matching_continuation
                && !matches!(&event, Event::ContinuationServerOverloaded { .. })
            {
                if let Event::ContinuationError {
                    message,
                    error_kind,
                    observed_at,
                    ..
                } = &event
                {
                    if error_kind.is_auto_retryable() {
                        return continue_overload_after_mixed_transient(
                            retry,
                            context,
                            message,
                            error_kind,
                            None,
                            *observed_at,
                        );
                    }
                }
                let delegated = ConvState::AwaitingContinuation {
                    request: ServerOverloadTarget::continuation_request_from_parts(
                        operation_id,
                        rejected_tool_calls,
                        retry.attempt,
                    ),
                };
                return transition(&delegated, context, event);
            }
        }
    }
    if let Event::CreationRequestResume { job_id, claim } = event {
        if !matches!(state, ConvState::LlmRequesting { .. }) || context.is_sub_agent {
            return Err(TransitionError::InvalidTransition {
                state: state.variant_name(),
                event: "CreationRequestResume",
            });
        }
        return Ok(TransitionResult::new(state.clone())
            .with_effect(Effect::CompleteCreation { job_id, claim })
            .with_effect(Effect::RequestLlm));
    }

    if let Event::CreationProvisioned {
        initial_message,
        job_id,
        claim,
    } = event
    {
        if !matches!(state, ConvState::Provisioning { .. }) || context.is_sub_agent {
            return Err(TransitionError::InvalidTransition {
                state: state.variant_name(),
                event: "CreationProvisioned",
            });
        }
        return creation_provisioned_transition(context, initial_message, job_id, claim);
    }
    if context.is_sub_agent {
        let sub_state = SubAgentState::try_from(state.clone()).map_err(|e| {
            TransitionError::InvalidTransition {
                state: e.from_variant,
                event: event.variant_name(),
            }
        })?;
        let sub_event = match SubAgentEvent::try_from(event) {
            Ok(e) => e,
            Err(e) => {
                // Parent-only events reaching a sub-agent context are invalid.
                // Terminal states absorb; non-terminal states reject.
                if sub_state.is_terminal() {
                    tracing::debug!(
                        event = e.event_variant,
                        state = state.variant_name(),
                        "absorbing parent-only event in terminal sub-agent state"
                    );
                    return Ok(TransitionResult::new(state.clone()));
                }
                return Err(TransitionError::InvalidTransition {
                    state: state.variant_name(),
                    event: e.event_variant,
                });
            }
        };
        let result = transition_sub_agent(&sub_state, context, sub_event)?.into_conv_result();
        Ok(
            if matches!(state, ConvState::ServerOverloadRetrying { .. }) {
                finish_sub_agent_overload_error(result)
            } else {
                result
            },
        )
    } else {
        let parent_state = ParentState::try_from(state.clone()).map_err(|e| {
            TransitionError::InvalidTransition {
                state: e.from_variant,
                event: event.variant_name(),
            }
        })?;
        let parent_event = match ParentEvent::try_from(event) {
            Ok(e) => e,
            Err(e) => {
                // Sub-agent-only events reaching a parent context are stale/invalid.
                // Terminal states absorb; non-terminal states reject.
                if parent_state.is_terminal() {
                    tracing::debug!(
                        event = e.event_variant,
                        state = state.variant_name(),
                        "absorbing sub-agent-only event in terminal parent state"
                    );
                    return Ok(TransitionResult::new(state.clone()));
                }
                return Err(TransitionError::InvalidTransition {
                    state: state.variant_name(),
                    event: e.event_variant,
                });
            }
        };
        let result = transition_parent(&parent_state, context, parent_event)?;
        Ok(result.into_conv_result())
    }
}

// ============================================================================
// Split transition functions — CoreState, ParentState, SubAgentState
// ============================================================================

/// Result of a parent state transition
#[derive(Debug)]
pub struct ParentTransitionResult {
    pub new_state: ParentState,
    pub effects: Vec<Effect>,
}

impl ParentTransitionResult {
    fn new(state: ParentState) -> Self {
        Self {
            new_state: state,
            effects: vec![],
        }
    }

    fn with_effect(mut self, effect: Effect) -> Self {
        self.effects.push(effect);
        self
    }

    fn into_conv_result(self) -> TransitionResult {
        TransitionResult {
            new_state: self.new_state.into(),
            effects: self.effects,
        }
    }
}

/// Result of a sub-agent state transition
#[derive(Debug)]
pub struct SubAgentTransitionResult {
    pub new_state: SubAgentState,
    pub effects: Vec<Effect>,
}

impl SubAgentTransitionResult {
    fn new(state: SubAgentState) -> Self {
        Self {
            new_state: state,
            effects: vec![],
        }
    }

    fn with_effect(mut self, effect: Effect) -> Self {
        self.effects.push(effect);
        self
    }

    fn into_conv_result(self) -> TransitionResult {
        TransitionResult {
            new_state: self.new_state.into(),
            effects: self.effects,
        }
    }
}

/// Result of a core state transition
#[derive(Debug)]
pub struct CoreTransitionResult {
    pub new_state: CoreState,
    pub effects: Vec<Effect>,
}

impl CoreTransitionResult {
    fn new(state: CoreState) -> Self {
        Self {
            new_state: state,
            effects: vec![],
        }
    }

    fn with_effect(mut self, effect: Effect) -> Self {
        self.effects.push(effect);
        self
    }

    fn into_parent_result(self) -> ParentTransitionResult {
        ParentTransitionResult {
            new_state: ParentState::Core(self.new_state),
            effects: self.effects,
        }
    }

    fn into_sub_agent_result(self) -> SubAgentTransitionResult {
        SubAgentTransitionResult {
            new_state: SubAgentState::Core(self.new_state),
            effects: self.effects,
        }
    }

    fn into_conv_result(self) -> TransitionResult {
        TransitionResult {
            new_state: self.new_state.into(),
            effects: self.effects,
        }
    }
}

// ============================================================================
// transition_core — shared behavior for both parent and sub-agent
// ============================================================================

fn core_state_accepts_user_message(state: &CoreState) -> bool {
    match state {
        CoreState::Idle => true,
        CoreState::Error { error_kind, .. } => error_kind.is_user_resumable(),
        CoreState::LlmRequesting { .. }
        | CoreState::ServerOverloadRetrying { .. }
        | CoreState::ToolExecuting { .. }
        | CoreState::CancellingTool { .. }
        | CoreState::AwaitingSubAgents { .. }
        | CoreState::CancellingSubAgents { .. }
        | CoreState::AwaitingContinuation { .. }
        | CoreState::RecoverableContinuationFailure { .. } => false,
    }
}

/// Core transition function handling behavior shared by both conversation types.
///
/// Routes (state, event) pairs to domain-specific handlers. Each handler is
/// independently testable with explicit inputs and outputs.
///
/// Does NOT handle: `propose_task` interception (parent-only), terminal tools
/// (sub-agent-only), `LlmError` -> `Error` vs `Failed` (diverges by type),
/// `UserCancel` from `LlmRequesting` (parent -> `Idle`, sub-agent -> `Failed`).
///
/// # Errors
///
/// Returns [`TransitionError`] when the core event is not valid for the
/// current core state.
#[allow(clippy::too_many_lines)]
pub fn transition_core(
    state: &CoreState,
    context: &ConvContext,
    event: CoreEvent,
) -> Result<CoreTransitionResult, TransitionError> {
    if let CoreEvent::ToolComplete {
        tool_use_id,
        result,
    } = &event
    {
        if result.tool_use_id() != tool_use_id {
            return Err(TransitionError::InvalidTransition {
                state: state.variant_name(),
                event: "ToolComplete",
            });
        }
    }
    match (state, &event) {
        // User Message Handling (REQ-BED-002)
        (
            CoreState::Idle | CoreState::Error { .. },
            CoreEvent::UserMessage {
                text,
                llm_text,
                images,
                files,
                message_id,
                user_agent,
                skill_invocation,
            },
        ) if core_state_accepts_user_message(state) => Ok(CoreTransitionResult::new(
            CoreState::LlmRequesting { attempt: 1 },
        )
        .with_effect(Effect::persist_user_message(
            text.clone(),
            llm_text.clone(),
            images.clone(),
            files.clone(),
            message_id.clone(),
            user_agent.clone(),
            skill_invocation.clone(),
            false,
        ))
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change())
        .with_effect(Effect::RequestLlm)),
        (
            CoreState::Idle | CoreState::Error { .. },
            CoreEvent::AuthoritativeUserMessage { payload, authority },
        ) if core_state_accepts_user_message(state) => Ok(CoreTransitionResult::new(
            CoreState::LlmRequesting { attempt: 1 },
        )
        .with_effect(Effect::PersistAuthoritativeUserMessage {
            payload: payload.clone(),
            authority: authority.clone(),
            idempotent: false,
        })
        .with_effect(Effect::notify_state_change())
        .with_effect(Effect::RequestLlm)),

        (
            CoreState::Error { .. },
            CoreEvent::UserMessage { .. } | CoreEvent::AuthoritativeUserMessage { .. },
        ) => Err(TransitionError::NonResumableError),

        (
            CoreState::LlmRequesting { .. }
            | CoreState::ToolExecuting { .. }
            | CoreState::AwaitingSubAgents { .. },
            CoreEvent::UserMessage { .. } | CoreEvent::AuthoritativeUserMessage { .. },
        )
        | (
            CoreState::ToolExecuting { .. } | CoreState::AwaitingSubAgents { .. },
            CoreEvent::SteerDrainedUserMessages { .. },
        ) => Err(TransitionError::AgentBusy),

        (
            CoreState::CancellingTool { .. } | CoreState::CancellingSubAgents { .. },
            CoreEvent::UserMessage { .. }
            | CoreEvent::AuthoritativeUserMessage { .. }
            | CoreEvent::SteerDrainedUserMessages { .. },
        ) => Err(TransitionError::CancellationInProgress),

        (CoreState::LlmRequesting { .. }, CoreEvent::ServerOverloaded { .. })
        | (
            CoreState::AwaitingContinuation { .. },
            CoreEvent::ContinuationServerOverloaded { .. },
        )
        | (
            CoreState::ServerOverloadRetrying { .. },
            CoreEvent::ServerOverloaded { .. }
            | CoreEvent::ContinuationServerOverloaded { .. }
            | CoreEvent::OverloadRetryDeadlineExpired
            | CoreEvent::RetryTimeout { .. },
        ) => handle_server_overload_retry(state, context, event),

        (CoreState::ServerOverloadRetrying { retry }, CoreEvent::LlmResponse { .. })
            if matches!(retry.target, ServerOverloadTarget::Ordinary) =>
        {
            handle_core_llm_response(
                &CoreState::LlmRequesting {
                    attempt: retry.attempt,
                },
                context,
                event,
            )
        }

        // LLM Response Processing (REQ-BED-003)
        (CoreState::LlmRequesting { .. }, CoreEvent::LlmResponse { .. }) => {
            handle_core_llm_response(state, context, event)
        }

        // Error Handling and Retry (REQ-BED-006)
        (CoreState::LlmRequesting { .. }, CoreEvent::LlmError { .. })
        | (CoreState::LlmRequesting { .. }, CoreEvent::RetryTimeout { .. }) => {
            handle_core_error_retry(state, context, event)
        }

        // Tool Execution (REQ-BED-004)
        (CoreState::ToolExecuting { .. }, CoreEvent::ToolComplete { .. })
        | (CoreState::ToolExecuting { .. }, CoreEvent::SpawnAgentsComplete { .. })
        | (CoreState::ToolExecuting { .. }, CoreEvent::SubAgentResult { .. }) => {
            handle_core_tool_complete(state, event)
        }

        // Cancellation (REQ-BED-005)
        (CoreState::AwaitingSubAgents { .. }, CoreEvent::UserCancel { .. })
        | (CoreState::ToolExecuting { .. }, CoreEvent::UserCancel { .. })
        | (CoreState::CancellingTool { .. }, CoreEvent::UserCancel { .. })
        | (CoreState::LlmRequesting { .. }, CoreEvent::UserCancel { .. })
        | (CoreState::ServerOverloadRetrying { .. }, CoreEvent::UserCancel { .. })
        | (CoreState::CancellingTool { .. }, CoreEvent::ToolAborted { .. })
        | (CoreState::CancellingTool { .. }, CoreEvent::ToolCancellationRetired { .. })
        | (CoreState::CancellingTool { .. }, CoreEvent::ToolComplete { .. })
        | (CoreState::CancellingTool { .. }, CoreEvent::SubAgentResult { .. }) => {
            handle_core_cancellation(state, event)
        }

        // Sub-Agent Results (REQ-BED-008)
        (CoreState::AwaitingSubAgents { .. }, CoreEvent::SubAgentResult { .. })
        | (CoreState::CancellingSubAgents { .. }, CoreEvent::SubAgentResult { .. }) => {
            handle_core_sub_agents(state, event)
        }

        // Context Continuation (REQ-BED-019 through REQ-BED-024)
        (CoreState::AwaitingContinuation { .. }, CoreEvent::LlmError { .. })
        | (CoreState::AwaitingContinuation { .. }, CoreEvent::RetryTimeout { .. })
        | (
            CoreState::RecoverableContinuationFailure { .. },
            CoreEvent::UserTriggerContinuation { .. },
        )
        | (CoreState::Idle, CoreEvent::UserTriggerContinuation { .. }) => {
            handle_core_continuation(state, context, event)
        }

        // Stale LlmResponse after cancel
        (CoreState::Idle, CoreEvent::LlmResponse { .. }) => {
            Ok(CoreTransitionResult::new(CoreState::Idle))
        }

        // Stale UserTriggerContinuation: any non-Idle Core state means the
        // conversation is already in flight (LLM round, tools, sub-agents,
        // continuation summary) or in a sub-agent terminal state. The user's
        // intent ("summarize now") is either being served by the in-flight
        // path or no longer meaningful. Absorbing avoids the SSE-vs-click
        // race surfacing as an error to the user.
        (state, CoreEvent::UserTriggerContinuation { .. }) => {
            tracing::debug!(
                state = state.variant_name(),
                "Absorbing stale UserTriggerContinuation"
            );
            Ok(CoreTransitionResult::new(state.clone()))
        }

        // Steering queue drain (REQ-SM-*): commit the exact reducer-selected
        // batch and next state before asking the LLM.
        (CoreState::Idle, CoreEvent::SteerDrainedUserMessages { entries }) => {
            if entries.is_empty() {
                return Ok(CoreTransitionResult::new(CoreState::Idle));
            }
            Ok(
                CoreTransitionResult::new(CoreState::LlmRequesting { attempt: 1 }).with_effect(
                    Effect::CommitSteeringDrain {
                        messages: entries.iter().map(steer_entry_to_drain_message).collect(),
                        post_commit: crate::effect::SteeringDrainPostCommit::StartLlmAndNotifyState,
                    },
                ),
            )
        }

        // Mid-turn drain: an LLM request is already in flight (just transitioned
        // from ToolExecuting), so persist entries but do NOT issue a new RequestLlm.
        (CoreState::LlmRequesting { attempt }, CoreEvent::SteerDrainedUserMessages { entries }) => {
            let attempt = *attempt;
            if entries.is_empty() {
                return Ok(CoreTransitionResult::new(CoreState::LlmRequesting {
                    attempt,
                }));
            }
            Ok(
                CoreTransitionResult::new(CoreState::LlmRequesting { attempt }).with_effect(
                    Effect::CommitSteeringDrain {
                        messages: entries.iter().map(steer_entry_to_drain_message).collect(),
                        post_commit: crate::effect::SteeringDrainPostCommit::ContinueExistingLlm,
                    },
                ),
            )
        }

        // Invalid Transitions
        (state, event) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

fn steer_entry_to_drain_message(
    entry: &crate::event::SteerEntry,
) -> crate::effect::SteeringDrainMessage {
    let effect = Effect::persist_user_message(
        entry.text.clone(),
        entry.llm_text.clone(),
        entry.images.clone(),
        entry.files.clone(),
        entry.message_id.clone(),
        entry.user_agent.clone(),
        entry.skill_invocation.clone(),
        false,
    );
    let Effect::PersistMessage {
        content,
        display_data,
        usage_data,
        message_id,
        ..
    } = effect
    else {
        unreachable!("persist_user_message must produce PersistMessage")
    };
    crate::effect::SteeringDrainMessage {
        content,
        origin: entry.origin.clone(),
        display_data,
        usage_data,
        message_id,
    }
}

// ============================================================================
// Domain-specific handlers for transition_core
// ============================================================================

/// Handles `LlmResponse` events when in `LlmRequesting` state.
///
/// By the time we get here, `propose_task` interception, `ask_user_question`
/// interception, context exhaustion check, and sub-agent terminal tool handling
/// have already been done by the parent/sub-agent wrappers. `LlmResponse` here
/// means "normal tool execution or text-only response."
#[allow(clippy::unnecessary_wraps)]
fn handle_core_llm_response(
    state: &CoreState,
    context: &ConvContext,
    event: CoreEvent,
) -> Result<CoreTransitionResult, TransitionError> {
    let CoreEvent::LlmResponse {
        content,
        tool_calls,
        end_turn: _,
        usage: usage_data,
        request_id,
    } = event
    else {
        unreachable!("handle_core_llm_response called with non-LlmResponse event");
    };
    let CoreState::LlmRequesting { attempt } = state else {
        unreachable!("handle_core_llm_response called in non-LlmRequesting state");
    };
    let final_attempt = *attempt;

    if tool_calls.is_empty() && content.is_empty() {
        tracing::debug!("LLM returned end_turn with empty content — no message to persist");
        return Ok(CoreTransitionResult::new(CoreState::Idle)
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_agent_done()));
    }

    if tool_calls.is_empty() {
        return Ok(CoreTransitionResult::new(CoreState::Idle)
            .with_effect(Effect::persist_agent_message(
                content,
                Some(usage_data),
                context.execution_environment.working_dir(),
                request_id,
                final_attempt,
            ))
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_agent_done()));
    }

    // Has tools -> ToolExecuting
    let first = tool_calls[0].clone();
    let rest = tool_calls[1..].to_vec();
    let mut display_data = context
        .execution_environment
        .working_dir()
        .and_then(|cwd| compute_bash_display_data(&content, cwd));
    // REQ-LRV-006: same retry_count stamp as the no-tool path
    // (persist_agent_message above). The tool-round flow persists the
    // assistant message via PersistCheckpoint, not persist_agent_message,
    // so we have to inline the stamp here instead of going through the
    // helper.
    stamp_retry_count(&mut display_data, final_attempt);
    let assistant_message =
        AssistantMessage::new(request_id, content, Some(usage_data), display_data);
    // Broadcast (not persist) the assistant message now so the UI's main
    // message list renders the in-flight `tool_use` blocks during execution.
    // Atomic DB persistence still happens later via `PersistCheckpoint`; the
    // UI dedups the duplicate `sse_message` by `message_id`.
    let broadcast_effect = Effect::BroadcastAssistantMessage {
        message: assistant_message.clone(),
    };

    Ok(CoreTransitionResult::new(CoreState::ToolExecuting {
        current_tool: first.clone(),
        remaining_tools: rest,
        completed_results: vec![],
        pending_sub_agents: vec![],
        assistant_message,
    })
    .with_effect(Effect::PersistState)
    .with_effect(broadcast_effect)
    .with_effect(Effect::notify_state_change())
    .with_effect(Effect::execute_tool(first)))
}

fn source_order_results(assistant: &AssistantMessage, results: &mut [ToolRoundResult]) {
    results.sort_by_key(|result| {
        assistant.content.iter().position(|block| {
            matches!(block, phoenix_core::domain::llm_types::ContentBlock::ToolUse { id, .. }
                if id == result.tool_use_id())
        })
    });
}

fn source_order_checkpoint(
    assistant: &AssistantMessage,
    mut completed: Vec<ToolRoundResult>,
    tail: impl IntoIterator<Item = impl Into<ToolRoundResult>>,
) -> Result<CheckpointData, ToolRoundError> {
    completed.extend(tail.into_iter().map(Into::into));
    source_order_results(assistant, &mut completed);
    ToolRoundAssembly::new(
        assistant.clone(),
        completed,
        std::iter::empty::<ToolRoundResult>(),
    )
    .map(CheckpointData::ToolRound)
}

fn complete_ordinary_sibling(
    state: &CoreState,
    tool_use_id: &str,
    result: ToolRoundResult,
) -> Result<CoreTransitionResult, TransitionError> {
    let CoreState::ToolExecuting {
        current_tool,
        remaining_tools,
        completed_results,
        pending_sub_agents,
        assistant_message,
    } = state
    else {
        unreachable!("completion requires a tool round")
    };
    let mut unresolved: Vec<_> = std::iter::once(current_tool)
        .chain(remaining_tools)
        .cloned()
        .collect();
    let Some(index) = unresolved.iter().position(|call| call.id == tool_use_id) else {
        return Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: "ToolComplete",
        });
    };
    unresolved.remove(index);
    let mut results = completed_results.clone();
    results.push(result);
    source_order_results(assistant_message, &mut results);
    if !unresolved.is_empty() {
        let next = unresolved.remove(0);
        return Ok(CoreTransitionResult::new(CoreState::ToolExecuting {
            current_tool: next.clone(),
            remaining_tools: unresolved,
            completed_results: results,
            pending_sub_agents: pending_sub_agents.clone(),
            assistant_message: assistant_message.clone(),
        })
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change())
        .with_effect(Effect::execute_tool(next)));
    }
    let checkpoint = ToolRoundAssembly::new(
        assistant_message.clone(),
        results,
        std::iter::empty::<ToolRoundResult>(),
    )
    .map(CheckpointData::ToolRound)?;
    let mut next = if pending_sub_agents.is_empty() {
        CoreTransitionResult::new(CoreState::LlmRequesting { attempt: 1 })
    } else {
        CoreTransitionResult::new(CoreState::AwaitingSubAgents {
            pending: pending_sub_agents.clone(),
            completed_results: vec![],
            spawn_tool_id: None,
        })
    }
    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
    .with_effect(Effect::PersistState)
    .with_effect(Effect::notify_state_change());
    if pending_sub_agents.is_empty() {
        next = next.with_effect(Effect::RequestLlm);
    }
    Ok(next)
}

fn settle_cancelled_receipt(result: ToolRoundResult, message: &str) -> ToolRoundResult {
    match result {
        finalized @ ToolRoundResult::Finalized(_) => finalized,
        pending @ (ToolRoundResult::PendingSelfGoal { .. }
        | ToolRoundResult::PendingGoalReport { .. }) => {
            ToolResult::cancelled(pending.tool_use_id().to_owned(), message).into()
        }
    }
}

fn cancel_ordinary_sibling(
    state: &CoreState,
    event: &CoreEvent,
    cancellation_message: &str,
) -> Option<Result<CoreTransitionResult, TransitionError>> {
    let CoreState::CancellingTool {
        tool_use_id,
        cause,
        skipped_tools,
        completed_results,
        assistant_message,
        pending_sub_agents,
    } = state
    else {
        return None;
    };
    if skipped_tools.is_empty() {
        return None;
    }
    let (settled_id, result) = match event {
        CoreEvent::ToolComplete {
            tool_use_id,
            result,
        } => (
            tool_use_id,
            settle_cancelled_receipt(result.clone(), cancellation_message),
        ),
        CoreEvent::ToolAborted { tool_use_id } => (
            tool_use_id,
            ToolResult::cancelled(tool_use_id.clone(), cancellation_message).into(),
        ),
        CoreEvent::UserMessage { .. }
        | CoreEvent::AuthoritativeUserMessage { .. }
        | CoreEvent::UserCancel { .. }
        | CoreEvent::LlmResponse { .. }
        | CoreEvent::LlmError { .. }
        | CoreEvent::ServerOverloaded { .. }
        | CoreEvent::ContinuationServerOverloaded { .. }
        | CoreEvent::OverloadRetryDeadlineExpired
        | CoreEvent::RetryTimeout { .. }
        | CoreEvent::SpawnAgentsComplete { .. }
        | CoreEvent::SubAgentResult { .. }
        | CoreEvent::ContinuationResponse { .. }
        | CoreEvent::ContinuationFailed { .. }
        | CoreEvent::ContinuationError { .. }
        | CoreEvent::UserTriggerContinuation { .. }
        | CoreEvent::SteerDrainedUserMessages { .. }
        | CoreEvent::ToolCancellationRetired { .. } => return None,
    };
    if settled_id != tool_use_id && !skipped_tools.iter().any(|call| call.id == *settled_id) {
        return Some(Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }));
    }
    let mut remaining = skipped_tools.clone();
    let representative = if settled_id == tool_use_id {
        remaining.remove(0).id
    } else {
        remaining.retain(|call| call.id != *settled_id);
        tool_use_id.clone()
    };
    let mut results = completed_results.clone();
    results.push(result);
    source_order_results(assistant_message, &mut results);
    Some(Ok(CoreTransitionResult::new(CoreState::CancellingTool {
        tool_use_id: representative,
        cause: *cause,
        skipped_tools: remaining,
        completed_results: results,
        assistant_message: assistant_message.clone(),
        pending_sub_agents: pending_sub_agents.clone(),
    })
    .with_effect(Effect::PersistState)
    .with_effect(Effect::notify_state_change())))
}

/// Handles tool completion and sub-agent admission or results during a tool round.
#[allow(clippy::too_many_lines)]
fn handle_core_tool_complete(
    state: &CoreState,
    event: CoreEvent,
) -> Result<CoreTransitionResult, TransitionError> {
    let CoreState::ToolExecuting {
        current_tool,
        remaining_tools,
        completed_results,
        pending_sub_agents,
        assistant_message,
    } = state
    else {
        unreachable!("handle_core_tool_complete called in non-ToolExecuting state");
    };

    let continuation_run = matches!(current_tool.input, ToolInput::ContinueSubagent(_))
        .then(|| continued_child_run_id(&assistant_message.message_id, &current_tool.id));
    let waiting_for_continuation = continuation_run.as_ref().is_some_and(|run_id| {
        pending_sub_agents
            .iter()
            .any(|agent| agent.agent_id == *run_id)
    });

    if let CoreEvent::ToolComplete {
        tool_use_id,
        result,
    } = event
    {
        if waiting_for_continuation {
            return Err(TransitionError::InvalidTransition {
                state: state.variant_name(),
                event: "ToolComplete",
            });
        }
        return complete_ordinary_sibling(state, &tool_use_id, result);
    }

    match event {
        CoreEvent::SpawnAgentsComplete {
            tool_use_id,
            result,
            spawned,
        } if continuation_run.is_some() && tool_use_id == current_tool.id => {
            if waiting_for_continuation
                || result.tool_use_id != tool_use_id
                || !matches!(spawned.as_slice(), [run]
                    if continuation_run.as_deref() == Some(run.agent_id.as_str()))
            {
                return Err(TransitionError::InvalidTransition {
                    state: state.variant_name(),
                    event: "SpawnAgentsComplete",
                });
            }
            let mut pending = pending_sub_agents.clone();
            pending.extend(spawned);
            Ok(CoreTransitionResult::new(CoreState::ToolExecuting {
                current_tool: current_tool.clone(),
                remaining_tools: remaining_tools.clone(),
                completed_results: completed_results.clone(),
                pending_sub_agents: pending,
                assistant_message: assistant_message.clone(),
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()))
        }

        CoreEvent::SubAgentResult { agent_id, outcome }
            if waiting_for_continuation
                && continuation_run.as_deref() == Some(agent_id.as_str()) =>
        {
            let ToolInput::ContinueSubagent(input) = &current_tool.input else {
                unreachable!("an admitted continuation owns a typed continue call");
            };
            let result = continued_child_result(
                current_tool.id.clone(),
                &input.child_id,
                &agent_id,
                &outcome,
            );
            let pending = pending_sub_agents
                .iter()
                .filter(|agent| agent.agent_id != agent_id)
                .cloned()
                .collect();
            let state = CoreState::ToolExecuting {
                current_tool: current_tool.clone(),
                remaining_tools: remaining_tools.clone(),
                completed_results: completed_results.clone(),
                pending_sub_agents: pending,
                assistant_message: assistant_message.clone(),
            };
            complete_ordinary_sibling(&state, &current_tool.id, result.into())
        }

        // SpawnAgentsComplete (more tools) -> accumulate
        CoreEvent::SpawnAgentsComplete {
            tool_use_id,
            result,
            spawned,
        } if tool_use_id == current_tool.id && !remaining_tools.is_empty() => {
            let mut new_results = completed_results.clone();
            new_results.push(result.into());

            let mut new_pending = pending_sub_agents.clone();
            new_pending.extend(spawned);

            let next_tool = remaining_tools[0].clone();
            let new_remaining = remaining_tools[1..].to_vec();

            Ok(CoreTransitionResult::new(CoreState::ToolExecuting {
                current_tool: next_tool.clone(),
                remaining_tools: new_remaining,
                completed_results: new_results,
                pending_sub_agents: new_pending,
                assistant_message: assistant_message.clone(),
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change())
            .with_effect(Effect::execute_tool(next_tool)))
        }

        // SpawnAgentsComplete (last tool) -> AwaitingSubAgents
        CoreEvent::SpawnAgentsComplete {
            tool_use_id,
            result,
            spawned,
        } if tool_use_id == current_tool.id && remaining_tools.is_empty() => {
            let mut all_pending = pending_sub_agents.clone();
            all_pending.extend(spawned);

            let spawn_id = result.tool_use_id.clone();
            let checkpoint = ToolRoundAssembly::new(
                assistant_message.clone(),
                completed_results.clone(),
                std::iter::once(result),
            )
            .map(CheckpointData::ToolRound)?;

            Ok(CoreTransitionResult::new(CoreState::AwaitingSubAgents {
                pending: all_pending.clone(),
                completed_results: vec![],
                spawn_tool_id: Some(spawn_id),
            })
            .with_effect(Effect::PersistCheckpoint { data: checkpoint })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()))
        }

        // tool_use_id mismatch or unexpected event variant
        CoreEvent::ToolComplete { .. }
        | CoreEvent::SpawnAgentsComplete { .. }
        | CoreEvent::UserMessage { .. }
        | CoreEvent::AuthoritativeUserMessage { .. }
        | CoreEvent::UserCancel { .. }
        | CoreEvent::LlmResponse { .. }
        | CoreEvent::LlmError { .. }
        | CoreEvent::ServerOverloaded { .. }
        | CoreEvent::ContinuationServerOverloaded { .. }
        | CoreEvent::OverloadRetryDeadlineExpired
        | CoreEvent::RetryTimeout { .. }
        | CoreEvent::ToolAborted { .. }
        | CoreEvent::ToolCancellationRetired { .. }
        | CoreEvent::SubAgentResult { .. }
        | CoreEvent::ContinuationResponse { .. }
        | CoreEvent::ContinuationFailed { .. }
        | CoreEvent::ContinuationError { .. }
        | CoreEvent::UserTriggerContinuation { .. }
        | CoreEvent::SteerDrainedUserMessages { .. } => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

fn settle_cancelled_continuation(
    state: &CoreState,
    event: &CoreEvent,
) -> Option<Result<CoreTransitionResult, TransitionError>> {
    let CoreState::CancellingTool {
        tool_use_id,
        cause,
        skipped_tools,
        completed_results,
        assistant_message,
        pending_sub_agents,
    } = state
    else {
        return None;
    };
    let run_id = continued_child_run_id(&assistant_message.message_id, tool_use_id);
    let continued = pending_sub_agents
        .iter()
        .find(|child| child.agent_id == run_id)?;

    Some(match event {
        CoreEvent::SubAgentResult { agent_id, outcome } if agent_id == &run_id => {
            let Some(child_id) = continued.child_id.as_deref() else {
                return Some(Err(TransitionError::InvalidTransition {
                    state: state.variant_name(),
                    event: event.variant_name(),
                }));
            };
            let receipt = continued_child_result(tool_use_id.clone(), child_id, &run_id, outcome);
            let skipped = skipped_tools
                .iter()
                .map(|call| ToolResult::cancelled(call.id.clone(), "Skipped due to cancellation"));
            source_order_checkpoint(
                assistant_message,
                completed_results.clone(),
                std::iter::once(receipt).chain(skipped),
            )
            .map_err(TransitionError::from)
            .map(|checkpoint| {
                let pending: Vec<_> = pending_sub_agents
                    .iter()
                    .filter(|child| child.agent_id != run_id)
                    .cloned()
                    .collect();
                let next = if pending.is_empty() {
                    CoreState::Idle
                } else {
                    CoreState::CancellingSubAgents {
                        pending,
                        completed_results: vec![],
                        cause: *cause,
                        spawn_tool_id: None,
                        forced_tool_retirement: crate::state::ForcedToolRetirement::NotObserved,
                    }
                };
                let idle = matches!(next, CoreState::Idle);
                let result = CoreTransitionResult::new(next)
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState);
                if idle {
                    result.with_effect(Effect::notify_agent_done())
                } else {
                    result
                }
            })
        }
        CoreEvent::ToolAborted {
            tool_use_id: finished,
        }
        | CoreEvent::ToolCancellationRetired {
            tool_use_id: finished,
        }
        | CoreEvent::ToolComplete {
            tool_use_id: finished,
            ..
        } if finished == tool_use_id => Ok(CoreTransitionResult::new(state.clone())),
        CoreEvent::UserMessage { .. }
        | CoreEvent::AuthoritativeUserMessage { .. }
        | CoreEvent::UserCancel { .. }
        | CoreEvent::LlmResponse { .. }
        | CoreEvent::LlmError { .. }
        | CoreEvent::ServerOverloaded { .. }
        | CoreEvent::ContinuationServerOverloaded { .. }
        | CoreEvent::OverloadRetryDeadlineExpired
        | CoreEvent::RetryTimeout { .. }
        | CoreEvent::ToolComplete { .. }
        | CoreEvent::ToolAborted { .. }
        | CoreEvent::ToolCancellationRetired { .. }
        | CoreEvent::SpawnAgentsComplete { .. }
        | CoreEvent::SubAgentResult { .. }
        | CoreEvent::ContinuationResponse { .. }
        | CoreEvent::ContinuationFailed { .. }
        | CoreEvent::ContinuationError { .. }
        | CoreEvent::UserTriggerContinuation { .. }
        | CoreEvent::SteerDrainedUserMessages { .. } => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    })
}

/// Handles cancellation-related events: `UserCancel` from active states,
/// `ToolAborted`/`ToolComplete` during `CancellingTool`, `SubAgentResult` during `CancellingTool`.
#[allow(clippy::too_many_lines)]
fn handle_core_cancellation(
    state: &CoreState,
    event: CoreEvent,
) -> Result<CoreTransitionResult, TransitionError> {
    if let Some(continued) = settle_cancelled_continuation(state, &event) {
        return continued;
    }
    if let Some(partial) = cancel_ordinary_sibling(state, &event, "Cancelled by user") {
        return partial;
    }
    let forced_tool_retirement = if matches!(event, CoreEvent::ToolCancellationRetired { .. }) {
        crate::state::ForcedToolRetirement::Observed
    } else {
        crate::state::ForcedToolRetirement::NotObserved
    };
    match (state, event) {
        // AwaitingSubAgents + UserCancel -> CancellingSubAgents
        (
            CoreState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            },
            CoreEvent::UserCancel { cause, .. },
        ) => {
            let ids: Vec<String> = pending.iter().map(|p| p.agent_id.clone()).collect();
            Ok(CoreTransitionResult::new(CoreState::CancellingSubAgents {
                pending: pending.clone(),
                completed_results: completed_results.clone(),
                cause,
                spawn_tool_id: spawn_tool_id.clone(),
                forced_tool_retirement: crate::state::ForcedToolRetirement::NotObserved,
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::CancelSubAgents { ids, cause }))
        }

        // ToolExecuting + UserCancel -> CancellingTool
        (
            CoreState::ToolExecuting {
                current_tool,
                remaining_tools,
                completed_results,
                pending_sub_agents,
                assistant_message,
            },
            CoreEvent::UserCancel { cause, .. },
        ) => {
            let mut result = CoreTransitionResult::new(CoreState::CancellingTool {
                tool_use_id: current_tool.id.clone(),
                cause,
                skipped_tools: remaining_tools.clone(),
                completed_results: completed_results.clone(),
                assistant_message: assistant_message.clone(),
                pending_sub_agents: pending_sub_agents.clone(),
            })
            .with_effect(Effect::AbortTool {
                tool_use_id: current_tool.id.clone(),
            })
            .with_effect(Effect::PersistState);

            if !pending_sub_agents.is_empty() {
                let ids: Vec<String> = pending_sub_agents
                    .iter()
                    .map(|p| p.agent_id.clone())
                    .collect();
                result = result.with_effect(Effect::CancelSubAgents { ids, cause });
            }

            Ok(result)
        }

        // CancellingTool + UserCancel -> absorb (preserve state, phase, and cutoff)
        (cancelling @ CoreState::CancellingTool { .. }, CoreEvent::UserCancel { .. }) => {
            Ok(CoreTransitionResult::new(cancelling.clone()))
        }

        // LlmRequesting + UserCancel -> Idle
        (
            CoreState::LlmRequesting { .. } | CoreState::ServerOverloadRetrying { .. },
            CoreEvent::UserCancel { .. },
        ) => Ok(CoreTransitionResult::new(CoreState::Idle)
            .with_effect(Effect::PersistState)
            .with_effect(Effect::AbortLlm)
            .with_effect(Effect::notify_agent_done())),

        // CancellingTool + ToolAborted -> Idle or CancellingSubAgents
        (
            CoreState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            },
            CoreEvent::ToolAborted {
                tool_use_id: aborted_id,
            }
            | CoreEvent::ToolCancellationRetired {
                tool_use_id: aborted_id,
            },
        ) if *tool_use_id == aborted_id => {
            let cancellation_results =
                build_cancellation_results(tool_use_id, "Cancelled by user", skipped_tools);

            let checkpoint = source_order_checkpoint(
                assistant_message,
                completed_results.clone(),
                cancellation_results,
            )?;

            if pending_sub_agents.is_empty() {
                let mut result = CoreTransitionResult::new(CoreState::Idle)
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_agent_done());
                if forced_tool_retirement == crate::state::ForcedToolRetirement::Observed {
                    result = result.with_effect(Effect::CancellationCompleted {
                        accepted_child: None,
                    });
                }
                Ok(result)
            } else {
                Ok(CoreTransitionResult::new(CoreState::CancellingSubAgents {
                    pending: pending_sub_agents.clone(),
                    completed_results: vec![],
                    cause: *cause,
                    spawn_tool_id: None,
                    forced_tool_retirement,
                })
                .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                .with_effect(Effect::PersistState))
            }
        }

        // CancellingTool + ToolComplete -> Idle or CancellingSubAgents
        (
            CoreState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools: _,
                completed_results,
                assistant_message,
                pending_sub_agents,
            },
            CoreEvent::ToolComplete {
                tool_use_id: completed_id,
                result,
            },
        ) if *tool_use_id == completed_id => {
            let checkpoint = source_order_checkpoint(
                assistant_message,
                completed_results.clone(),
                std::iter::once(settle_cancelled_receipt(result, "Cancelled by user")),
            )?;

            if pending_sub_agents.is_empty() {
                Ok(CoreTransitionResult::new(CoreState::Idle)
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_agent_done()))
            } else {
                Ok(CoreTransitionResult::new(CoreState::CancellingSubAgents {
                    pending: pending_sub_agents.clone(),
                    completed_results: vec![],
                    cause: *cause,
                    spawn_tool_id: None,
                    forced_tool_retirement: crate::state::ForcedToolRetirement::NotObserved,
                })
                .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                .with_effect(Effect::PersistState))
            }
        }

        // CancellingTool + SubAgentResult -> absorb
        (
            CoreState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            },
            CoreEvent::SubAgentResult { agent_id, .. },
        ) if pending_sub_agents.iter().any(|p| p.agent_id == agent_id) => {
            let new_pending: Vec<_> = pending_sub_agents
                .iter()
                .filter(|p| p.agent_id != agent_id)
                .cloned()
                .collect();
            Ok(CoreTransitionResult::new(CoreState::CancellingTool {
                tool_use_id: tool_use_id.clone(),
                cause: *cause,
                skipped_tools: skipped_tools.clone(),
                completed_results: completed_results.clone(),
                assistant_message: assistant_message.clone(),
                pending_sub_agents: new_pending,
            })
            .with_effect(Effect::PersistState))
        }

        (state, event) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

/// Builds the tool results list for cancellation transitions, including the
/// cancelled current tool and skipped remaining tools.
fn build_cancellation_results(
    cancelled_tool_id: &str,
    cancel_reason: &str,
    skipped_tools: &[ToolCall],
) -> Vec<ToolResult> {
    let mut all_results = vec![ToolResult::cancelled(
        cancelled_tool_id.to_string(),
        cancel_reason,
    )];
    for tool in skipped_tools {
        all_results.push(ToolResult::cancelled(
            tool.id.clone(),
            "Skipped due to cancellation",
        ));
    }
    all_results
}

/// Map a sub-agent's reported outcome to the outcome recorded when the parent
/// is tearing the sub-agent down. A `Timeout` cause records `TimedOut` for ANY
/// result — even a late `Success` — because the completion deadline is a hard
/// contract; a `UserRequested` cancel keeps the reported outcome (e.g. a
/// `Success`, or a `Failure { Cancelled }`).
fn map_teardown_outcome(outcome: SubAgentOutcome, cause: CancelCause) -> SubAgentOutcome {
    match cause {
        // The completion deadline is a hard contract: any result (including a
        // late Success) that arrives during a timeout teardown counts as timed out.
        CancelCause::Timeout => SubAgentOutcome::TimedOut,
        // A user-requested cancel keeps what the agent reported (Success, or
        // Failure { Cancelled }).
        CancelCause::UserRequested
        | CancelCause::RuntimeToolCycleCap
        | CancelCause::OwnerRuntimeStop { .. }
        | CancelCause::OwnerStop { .. } => outcome,
    }
}

/// Handles `SubAgentResult` events in `AwaitingSubAgents` and `CancellingSubAgents` states.
#[allow(clippy::too_many_lines)]
fn handle_core_sub_agents(
    state: &CoreState,
    event: CoreEvent,
) -> Result<CoreTransitionResult, TransitionError> {
    match (state, event) {
        // AwaitingSubAgents + SubAgentResult (more pending)
        (
            CoreState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            },
            CoreEvent::SubAgentResult { agent_id, outcome },
        ) if pending.iter().any(|p| p.agent_id == agent_id) && pending.len() > 1 => {
            let (task, child_id) = pending
                .iter()
                .find(|p| p.agent_id == agent_id)
                .map(|p| (p.task.clone(), p.child_id.clone()))
                .unwrap_or_default();
            let new_pending: Vec<_> = pending
                .iter()
                .filter(|p| p.agent_id != agent_id)
                .cloned()
                .collect();
            let mut new_results = completed_results.clone();
            new_results.push(SubAgentResult {
                child_id,
                agent_id,
                task,
                outcome,
            });

            let notify = Effect::notify_state_change();

            Ok(CoreTransitionResult::new(CoreState::AwaitingSubAgents {
                pending: new_pending,
                completed_results: new_results,
                spawn_tool_id: spawn_tool_id.clone(),
            })
            .with_effect(Effect::PersistState)
            .with_effect(notify))
        }

        // AwaitingSubAgents + SubAgentResult (last one) -> LlmRequesting
        (
            CoreState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            },
            CoreEvent::SubAgentResult { agent_id, outcome },
        ) if pending.iter().any(|p| p.agent_id == agent_id) && pending.len() == 1 => {
            let (task, child_id) = pending
                .iter()
                .find(|p| p.agent_id == agent_id)
                .map(|p| (p.task.clone(), p.child_id.clone()))
                .unwrap_or_default();
            let mut new_results = completed_results.clone();
            new_results.push(SubAgentResult {
                child_id,
                agent_id,
                task,
                outcome,
            });

            Ok(
                CoreTransitionResult::new(CoreState::LlmRequesting { attempt: 1 })
                    .with_effect(Effect::PersistSubAgentResults {
                        results: new_results,
                        spawn_tool_id: spawn_tool_id.clone(),
                        summary_message_id: uuid::Uuid::new_v4().to_string(),
                    })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change())
                    .with_effect(Effect::RequestLlm),
            )
        }

        // CancellingSubAgents + SubAgentResult (more pending)
        (
            CoreState::CancellingSubAgents {
                pending,
                completed_results,
                cause,
                spawn_tool_id,
                forced_tool_retirement,
            },
            CoreEvent::SubAgentResult { agent_id, outcome },
        ) if pending.iter().any(|p| p.agent_id == agent_id) && pending.len() > 1 => {
            let (task, child_id) = pending
                .iter()
                .find(|p| p.agent_id == agent_id)
                .map(|p| (p.task.clone(), p.child_id.clone()))
                .unwrap_or_default();
            let new_pending: Vec<_> = pending
                .iter()
                .filter(|p| p.agent_id != agent_id)
                .cloned()
                .collect();
            let recorded = map_teardown_outcome(outcome, *cause);
            let mut new_results = completed_results.clone();
            new_results.push(SubAgentResult {
                child_id,
                agent_id,
                task,
                outcome: recorded,
            });

            Ok(CoreTransitionResult::new(CoreState::CancellingSubAgents {
                pending: new_pending,
                completed_results: new_results,
                cause: *cause,
                spawn_tool_id: spawn_tool_id.clone(),
                forced_tool_retirement: *forced_tool_retirement,
            })
            .with_effect(Effect::PersistState))
        }

        // CancellingSubAgents + SubAgentResult (last one)
        // A completion timeout reports-and-continues (resume the parent's LLM
        // turn); a user cancel reports-and-stops (settle to Idle).
        (
            CoreState::CancellingSubAgents {
                pending,
                completed_results,
                cause,
                spawn_tool_id,
                forced_tool_retirement,
            },
            CoreEvent::SubAgentResult { agent_id, outcome },
        ) if pending.iter().any(|p| p.agent_id == agent_id) && pending.len() == 1 => {
            let (task, child_id) = pending
                .iter()
                .find(|p| p.agent_id == agent_id)
                .map(|p| (p.task.clone(), p.child_id.clone()))
                .unwrap_or_default();
            let recorded = map_teardown_outcome(outcome, *cause);
            let mut new_results = completed_results.clone();
            new_results.push(SubAgentResult {
                child_id,
                agent_id: agent_id.clone(),
                task,
                outcome: recorded,
            });

            // Always persist the drained results. The id is threaded through
            // as-is: `Some` updates the originating spawn_agents tool message
            // (AwaitingSubAgents-origin); `None` (CancellingTool-origin, or a
            // multi-tool batch where spawn_agents wasn't last) persists a
            // safe non-tool summary. The persist handler — not this gate —
            // guarantees no orphaned tool_result is ever produced.
            let mut result = match cause {
                CancelCause::Timeout => {
                    CoreTransitionResult::new(CoreState::LlmRequesting { attempt: 1 })
                        .with_effect(Effect::PersistSubAgentResults {
                            results: new_results,
                            spawn_tool_id: spawn_tool_id.clone(),
                            summary_message_id: uuid::Uuid::new_v4().to_string(),
                        })
                        .with_effect(Effect::PersistState)
                        .with_effect(Effect::notify_state_change())
                        .with_effect(Effect::RequestLlm)
                }
                CancelCause::UserRequested
                | CancelCause::RuntimeToolCycleCap
                | CancelCause::OwnerRuntimeStop { .. }
                | CancelCause::OwnerStop { .. } => CoreTransitionResult::new(CoreState::Idle)
                    .with_effect(Effect::PersistSubAgentResults {
                        results: new_results,
                        spawn_tool_id: spawn_tool_id.clone(),
                        summary_message_id: uuid::Uuid::new_v4().to_string(),
                    })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_agent_done()),
            };
            if *forced_tool_retirement == crate::state::ForcedToolRetirement::Observed {
                result = result.with_effect(Effect::CancellationCompleted {
                    accepted_child: Some(agent_id),
                });
            }
            Ok(result)
        }

        (state, event) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

fn finish_sub_agent_overload_error(mut result: TransitionResult) -> TransitionResult {
    if let ConvState::Error {
        message,
        error_kind,
        ..
    } = &result.new_state
    {
        let message = message.clone();
        let error_kind = error_kind.clone();
        result.new_state = ConvState::Failed {
            error: message.clone(),
            error_kind: error_kind.clone(),
        };
        result
            .effects
            .retain(|effect| !matches!(effect, Effect::NotifyStateChange));
        result.effects.push(Effect::NotifyParent {
            outcome: SubAgentOutcome::Failure {
                error: message,
                error_kind,
            },
        });
    }
    result
}

fn overload_retry_delay(attempt: u32, logical_request_id: &str) -> Duration {
    let base_ms = 4_000_u64 << (attempt - 2);
    let hash = logical_request_id
        .bytes()
        .fold(u64::from(attempt), |acc, byte| {
            acc.wrapping_mul(1_099_511_628_211)
                .wrapping_add(u64::from(byte))
        });
    Duration::from_millis(base_ms * (75 + hash % 51) / 100)
}

fn overload_in_flight_state(retry: &ServerOverloadRetry) -> ConvState {
    match &retry.target {
        ServerOverloadTarget::Ordinary => ConvState::LlmRequesting {
            attempt: retry.attempt,
        },
        target @ ServerOverloadTarget::Continuation { .. } => ConvState::AwaitingContinuation {
            request: target
                .continuation_request(retry.attempt)
                .expect("continuation target reconstructs its request"),
        },
    }
}

/// Terminal error kind of a failed credential recovery.
fn credential_failure_kind(stored: &ErrorKind, cause: CredentialFailureCause) -> ErrorKind {
    match cause {
        CredentialFailureCause::HelperFailed => stored.clone(),
        CredentialFailureCause::ConnectivityUnavailable => ErrorKind::ConnectivityUnavailable,
    }
}

#[allow(clippy::unnecessary_wraps)]
fn overload_terminal(
    retry: &ServerOverloadRetry,
    message: String,
    error_kind: ErrorKind,
    resets_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<CoreTransitionResult, TransitionError> {
    let state = match &retry.target {
        ServerOverloadTarget::Ordinary => CoreState::Error {
            message,
            error_kind,
            resets_at,
        },
        target @ ServerOverloadTarget::Continuation { .. } => {
            CoreState::RecoverableContinuationFailure {
                failure: RecoverableContinuationFailure {
                    request: target
                        .continuation_request(retry.attempt)
                        .expect("continuation target reconstructs its request"),
                    error_kind,
                    message,
                },
            }
        }
    };
    Ok(CoreTransitionResult::new(state)
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change()))
}

#[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
fn schedule_server_overload(
    target: ServerOverloadTarget,
    attempt: u32,
    started_at: chrono::DateTime<chrono::Utc>,
    deadline_at: chrono::DateTime<chrono::Utc>,
    detected_at: chrono::DateTime<chrono::Utc>,
    guidance: Option<OverloadRetryGuidance>,
    logical_request_id: String,
    model_id: String,
    message: String,
) -> Result<CoreTransitionResult, TransitionError> {
    let terminal_retry = ServerOverloadRetry {
        target: target.clone(),
        phase: ServerOverloadPhase::InFlight,
        attempt: attempt.saturating_sub(1),
        started_at,
        deadline_at,
        logical_request_id: logical_request_id.clone(),
        model_id: model_id.clone(),
    };
    if let Some(OverloadRetryGuidance::ExceedsLimit(duration)) = guidance {
        return overload_terminal(
            &terminal_retry,
            format!("{message} Retry-After was {duration:?}, beyond the automatic retry limit."),
            ErrorKind::ServerOverloaded,
            None,
        );
    }
    if attempt > OVERLOAD_MAX_ATTEMPTS {
        return overload_terminal(
            &terminal_retry,
            format!("{message} Automatic overload retry attempts exhausted."),
            ErrorKind::ServerOverloaded,
            None,
        );
    }
    let delay = overload_retry_delay(attempt, &logical_request_id).max(
        guidance
            .map(OverloadRetryGuidance::duration)
            .unwrap_or_default(),
    );
    let retry_at = detected_at
        + chrono::Duration::from_std(delay).expect("overload retry delay fits chrono duration");
    let retry = ServerOverloadRetry {
        target,
        phase: ServerOverloadPhase::Waiting { retry_at },
        attempt,
        started_at,
        deadline_at,
        logical_request_id,
        model_id,
    };
    if retry_at >= deadline_at {
        let mut last_dispatched = retry;
        last_dispatched.attempt = last_dispatched.attempt.saturating_sub(1);
        last_dispatched.phase = ServerOverloadPhase::InFlight;
        return overload_terminal(
            &last_dispatched,
            format!("{message} Automatic overload retry deadline elapsed."),
            ErrorKind::ServerOverloaded,
            None,
        );
    }
    Ok(
        CoreTransitionResult::new(CoreState::ServerOverloadRetrying { retry })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::ScheduleRetry {
                delay,
                attempt,
                max_attempts: OVERLOAD_MAX_ATTEMPTS,
                reason: LlmAttemptReason::ServerOverloaded,
                resets_at: None,
            })
            .with_effect(Effect::notify_state_change()),
    )
}

fn continue_overload_after_mixed_transient(
    retry: &ServerOverloadRetry,
    _context: &ConvContext,
    message: &str,
    error_kind: &ErrorKind,
    observation: Option<&LlmFailureObservation>,
    observed_at: chrono::DateTime<chrono::Utc>,
) -> Result<TransitionResult, TransitionError> {
    if retry_policy(error_kind, observation).is_none() {
        return overload_terminal(
            retry,
            retry_terminal_message(error_kind, retry.attempt, message, observation),
            error_kind.clone(),
            None,
        )
        .map(CoreTransitionResult::into_conv_result);
    }
    let next_attempt = retry.attempt + 1;
    if next_attempt > OVERLOAD_MAX_ATTEMPTS {
        return overload_terminal(
            retry,
            format!("{message} Automatic overload retry attempts exhausted."),
            ErrorKind::ServerOverloaded,
            None,
        )
        .map(CoreTransitionResult::into_conv_result);
    }
    let delay = overload_retry_delay(next_attempt, &retry.logical_request_id);
    let retry_at =
        observed_at + chrono::Duration::from_std(delay).expect("overload delay fits chrono");
    if retry_at >= retry.deadline_at {
        return overload_terminal(
            retry,
            format!("{message} Automatic overload retry deadline elapsed."),
            ErrorKind::ServerOverloaded,
            None,
        )
        .map(CoreTransitionResult::into_conv_result);
    }
    let mut next = retry.clone();
    next.attempt = next_attempt;
    next.phase = ServerOverloadPhase::Waiting { retry_at };
    Ok(
        CoreTransitionResult::new(CoreState::ServerOverloadRetrying { retry: next })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::ScheduleRetry {
                delay,
                attempt: next_attempt,
                max_attempts: OVERLOAD_MAX_ATTEMPTS,
                reason: LlmAttemptReason::ServerOverloaded,
                resets_at: None,
            })
            .with_effect(Effect::notify_state_change())
            .into_conv_result(),
    )
}

#[allow(clippy::too_many_lines)]
fn handle_server_overload_retry(
    state: &CoreState,
    _context: &ConvContext,
    event: CoreEvent,
) -> Result<CoreTransitionResult, TransitionError> {
    match (state, event) {
        (
            CoreState::LlmRequesting { attempt },
            CoreEvent::ServerOverloaded {
                message,
                detected_at,
                guidance,
                logical_request_id,
                model_id,
            },
        ) => {
            let deadline_at = detected_at + chrono::Duration::seconds(120);
            schedule_server_overload(
                ServerOverloadTarget::Ordinary,
                attempt + 1,
                detected_at,
                deadline_at,
                detected_at,
                guidance,
                logical_request_id,
                model_id,
                message,
            )
        }
        (
            CoreState::AwaitingContinuation { request },
            CoreEvent::ContinuationServerOverloaded {
                operation_id,
                message,
                detected_at,
                guidance,
                logical_request_id,
                model_id,
            },
        ) if request.operation_id == operation_id => {
            let deadline_at = detected_at + chrono::Duration::seconds(120);
            schedule_server_overload(
                ServerOverloadTarget::Continuation {
                    operation_id: request.operation_id.clone(),
                    rejected_tool_calls: request.rejected_tool_calls.clone(),
                },
                request.attempt + 1,
                detected_at,
                deadline_at,
                detected_at,
                guidance,
                logical_request_id,
                model_id,
                message,
            )
        }
        (CoreState::ServerOverloadRetrying { retry }, CoreEvent::RetryTimeout { attempt })
            if retry.attempt == attempt
                && matches!(retry.phase, ServerOverloadPhase::Waiting { .. }) =>
        {
            let mut in_flight = retry.clone();
            in_flight.phase = ServerOverloadPhase::InFlight;
            let effect = match &in_flight.target {
                ServerOverloadTarget::Ordinary => Effect::RequestLlm,
                target @ ServerOverloadTarget::Continuation { .. } => Effect::RequestContinuation {
                    request: target
                        .continuation_request(attempt)
                        .expect("continuation target reconstructs its request"),
                },
            };
            Ok(
                CoreTransitionResult::new(CoreState::ServerOverloadRetrying { retry: in_flight })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change())
                    .with_effect(effect),
            )
        }
        (CoreState::ServerOverloadRetrying { retry }, CoreEvent::OverloadRetryDeadlineExpired) => {
            overload_terminal(
                retry,
                "Server overload retry deadline elapsed".to_string(),
                ErrorKind::ServerOverloaded,
                None,
            )
        }
        (
            CoreState::ServerOverloadRetrying { retry },
            CoreEvent::ServerOverloaded {
                message,
                guidance: Some(OverloadRetryGuidance::ExceedsLimit(duration)),
                ..
            },
        ) if matches!(retry.target, ServerOverloadTarget::Ordinary) => overload_terminal(
            retry,
            format!("{message} Retry-After was {duration:?}, beyond the automatic retry limit."),
            ErrorKind::ServerOverloaded,
            None,
        ),
        (
            CoreState::ServerOverloadRetrying { retry },
            CoreEvent::ContinuationServerOverloaded {
                operation_id,
                message,
                guidance: Some(OverloadRetryGuidance::ExceedsLimit(duration)),
                ..
            },
        ) if matches!(
            &retry.target,
            ServerOverloadTarget::Continuation { operation_id: expected, .. } if expected == &operation_id
        ) =>
        {
            overload_terminal(
                retry,
                format!(
                    "{message} Retry-After was {duration:?}, beyond the automatic retry limit."
                ),
                ErrorKind::ServerOverloaded,
                None,
            )
        }
        (
            CoreState::ServerOverloadRetrying { retry },
            CoreEvent::ServerOverloaded {
                message,
                detected_at,
                guidance,
                ..
            },
        ) if matches!(retry.phase, ServerOverloadPhase::InFlight) => schedule_server_overload(
            retry.target.clone(),
            retry.attempt + 1,
            retry.started_at,
            retry.deadline_at,
            detected_at,
            guidance,
            retry.logical_request_id.clone(),
            retry.model_id.clone(),
            message,
        ),
        (
            CoreState::ServerOverloadRetrying { retry },
            CoreEvent::ContinuationServerOverloaded {
                operation_id,
                message,
                detected_at,
                guidance,
                ..
            },
        ) if matches!(retry.phase, ServerOverloadPhase::InFlight)
            && matches!(
                &retry.target,
                ServerOverloadTarget::Continuation { operation_id: expected, .. } if expected == &operation_id
            ) =>
        {
            schedule_server_overload(
                retry.target.clone(),
                retry.attempt + 1,
                retry.started_at,
                retry.deadline_at,
                detected_at,
                guidance,
                retry.logical_request_id.clone(),
                retry.model_id.clone(),
                message,
            )
        }
        (state, event) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

/// Handles `LlmError` and `RetryTimeout` events during `LlmRequesting` state.
fn handle_core_error_retry(
    state: &CoreState,
    context: &ConvContext,
    event: CoreEvent,
) -> Result<CoreTransitionResult, TransitionError> {
    match (state, event) {
        // Retryable LlmError below max -> retry (shared)
        (
            CoreState::LlmRequesting { attempt },
            CoreEvent::LlmError {
                ref error_kind,
                resets_at,
                ref observation,
                ..
            },
        ) if retry_policy(error_kind, observation.as_ref())
            .is_some_and(|policy| *attempt < policy.max_attempts()) =>
        {
            let new_attempt = attempt + 1;
            let policy = retry_policy(error_kind, observation.as_ref())
                .expect("retry guard established policy");
            let delay = retry_delay(policy, new_attempt, &context.conversation_id);
            let reason = error_kind_to_attempt_reason(error_kind);

            Ok(CoreTransitionResult::new(CoreState::LlmRequesting {
                attempt: new_attempt,
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::ScheduleRetry {
                delay,
                attempt: new_attempt,
                max_attempts: policy.max_attempts(),
                reason,
                resets_at,
            })
            .with_effect(Effect::notify_state_change()))
        }

        // Non-retryable or exhausted LlmError -> Error (core default)
        (
            CoreState::LlmRequesting { attempt },
            CoreEvent::LlmError {
                message,
                error_kind,
                resets_at,
                observation,
                ..
            },
        ) => {
            let error_message =
                retry_terminal_message(&error_kind, *attempt, &message, observation.as_ref());

            Ok(CoreTransitionResult::new(CoreState::Error {
                message: error_message.clone(),
                error_kind,
                // Carry the quota-window reset time so the auto-clear sweep can
                // return the conversation to Idle once the window passes. Only
                // a usage-limit 429 populates this; None for every other error.
                resets_at,
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()))
        }

        // RetryTimeout -> Make LLM request
        (
            CoreState::LlmRequesting { attempt },
            CoreEvent::RetryTimeout {
                attempt: retry_attempt,
            },
        ) if *attempt == retry_attempt => {
            Ok(
                CoreTransitionResult::new(CoreState::LlmRequesting { attempt: *attempt })
                    .with_effect(Effect::RequestLlm),
            )
        }

        (state, event) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

/// Build the durable transition for an explicitly admitted changed-model replan.
#[must_use]
pub fn replan_continuation_failure(
    failure: &RecoverableContinuationFailure,
) -> CoreTransitionResult {
    let mut request = failure.request.clone();
    request.attempt += 1;
    CoreTransitionResult::new(CoreState::AwaitingContinuation {
        request: request.clone(),
    })
    .with_effect(Effect::PersistState)
    .with_effect(Effect::notify_state_change())
    .with_effect(Effect::RequestContinuation { request })
}

fn handle_core_continuation(
    state: &CoreState,
    context: &ConvContext,
    event: CoreEvent,
) -> Result<CoreTransitionResult, TransitionError> {
    match (state, event) {
        (
            CoreState::AwaitingContinuation { request },
            CoreEvent::LlmError {
                ref error_kind,
                resets_at,
                ref observation,
                ..
            },
        ) if retry_policy(error_kind, observation.as_ref())
            .is_some_and(|policy| request.attempt < policy.max_attempts()) =>
        {
            let new_attempt = request.attempt + 1;
            let policy = retry_policy(error_kind, observation.as_ref())
                .expect("retry guard established policy");
            let delay = retry_delay(policy, new_attempt, &context.conversation_id);
            let reason = error_kind_to_attempt_reason(error_kind);
            let mut next_request = request.clone();
            next_request.attempt = new_attempt;

            Ok(CoreTransitionResult::new(CoreState::AwaitingContinuation {
                request: next_request,
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::ScheduleRetry {
                delay,
                attempt: new_attempt,
                max_attempts: policy.max_attempts(),
                reason,
                resets_at,
            })
            .with_effect(Effect::notify_state_change()))
        }

        (
            CoreState::AwaitingContinuation { request },
            CoreEvent::RetryTimeout {
                attempt: timeout_attempt,
            },
        ) if request.attempt == timeout_attempt => Ok(CoreTransitionResult::new(state.clone())
            .with_effect(Effect::RequestContinuation {
                request: request.clone(),
            })),

        (CoreState::Idle, CoreEvent::UserTriggerContinuation { operation_id }) => {
            let request = ContinuationSummaryRequest {
                operation_id,
                rejected_tool_calls: vec![],
                attempt: 1,
            };
            Ok(CoreTransitionResult::new(CoreState::AwaitingContinuation {
                request: request.clone(),
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change())
            .with_effect(Effect::RequestContinuation { request }))
        }

        (
            CoreState::RecoverableContinuationFailure { failure },
            CoreEvent::UserTriggerContinuation { operation_id },
        ) if failure.request.operation_id == operation_id
            && failure.error_kind != ErrorKind::ContextCapacityConflict =>
        {
            let mut request = failure.request.clone();
            request.attempt += 1;
            Ok(CoreTransitionResult::new(CoreState::AwaitingContinuation {
                request: request.clone(),
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change())
            .with_effect(Effect::RequestContinuation { request }))
        }

        (
            CoreState::RecoverableContinuationFailure { .. },
            CoreEvent::UserTriggerContinuation { operation_id },
        ) => {
            tracing::debug!(%operation_id, "Absorbing stale continuation trigger for continuation failure");
            Ok(CoreTransitionResult::new(state.clone()))
        }

        (state, event) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

// ============================================================================
// transition_parent — parent-specific transitions, delegates core
// ============================================================================

fn creation_provisioned_transition(
    context: &ConvContext,
    initial_message: phoenix_core::domain::sm_event::SteerEntry,
    job_id: String,
    claim: phoenix_core::domain::creation_protocol::CreationClaim,
) -> Result<TransitionResult, TransitionError> {
    let mut result = transition(
        &ConvState::Idle,
        context,
        Event::UserMessage {
            text: initial_message.text,
            llm_text: initial_message.llm_text,
            images: initial_message.images,
            files: initial_message.files,
            message_id: initial_message.message_id,
            user_agent: initial_message.user_agent,
            skill_invocation: initial_message.skill_invocation,
        },
    )?;
    for effect in &mut result.effects {
        match effect {
            Effect::PersistMessage { idempotent, .. }
            | Effect::PersistAuthoritativeUserMessage { idempotent, .. } => {
                *idempotent = true;
            }
            Effect::PersistState
            | Effect::CancellationCompleted { .. }
            | Effect::RequestLlm
            | Effect::CompleteCreation { .. }
            | Effect::MaterializeCreation { .. }
            | Effect::ExecuteTool { .. }
            | Effect::BroadcastAssistantMessage { .. }
            | Effect::AbortTool { .. }
            | Effect::AbortLlm
            | Effect::CancelSubAgents { .. }
            | Effect::NotifyParent { .. }
            | Effect::NotifyStateChange
            | Effect::NotifyAgentDone
            | Effect::ScheduleRetry { .. }
            | Effect::PersistCheckpoint { .. }
            | Effect::PersistToolResults { .. }
            | Effect::PersistHiddenSystemMarker { .. }
            | Effect::PersistSubAgentResults { .. }
            | Effect::RequestContinuation { .. }
            | Effect::BeginContinuation { .. }
            | Effect::ContinuationCommit { .. }
            | Effect::NotifyContextExhausted { .. }
            | Effect::ApproveTask { .. }
            | Effect::ResolveTask { .. }
            | Effect::PersistUserInputMessage { .. }
            | Effect::SettleQuestion { .. }
            | Effect::CommitSteeringDrain { .. } => {}
        }
    }
    let message_index = result
        .effects
        .iter()
        .position(|effect| matches!(effect, Effect::PersistMessage { .. }))
        .ok_or(TransitionError::InvalidTransition {
            state: "Provisioning",
            event: "CreationProvisioned",
        })?;
    let Effect::PersistMessage {
        content,
        display_data,
        usage_data,
        message_id,
        ..
    } = result.effects.remove(message_index)
    else {
        unreachable!("creation message index is structurally PersistMessage")
    };
    let persist_state_index = result
        .effects
        .iter()
        .position(|effect| matches!(effect, Effect::PersistState))
        .ok_or(TransitionError::InvalidTransition {
            state: "Provisioning",
            event: "CreationProvisioned",
        })?;
    result.effects[persist_state_index] = Effect::MaterializeCreation {
        job_id,
        claim,
        content,
        display_data,
        usage_data,
        message_id,
    };
    Ok(result)
}

fn task_rejected_result(
    source: Option<&phoenix_core::domain::task_approval::TaskDecisionSource>,
) -> ParentTransitionResult {
    let (text, message_id, origin, idempotent) = source.map_or_else(
        || {
            (
                "Task rejected.",
                uuid::Uuid::new_v4().to_string(),
                phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
                false,
            )
        },
        |source| {
            (
                "Task rejected by a Coordinator.",
                source.message_id().to_owned(),
                source.origin().clone(),
                // A retried decision names the same message; persisting it again is a no-op.
                true,
            )
        },
    );
    ParentTransitionResult::new(ParentState::Core(CoreState::Idle))
        .with_effect(Effect::PersistMessage {
            content: phoenix_core::domain::db_schema::MessageContent::system(text),
            display_data: None,
            usage_data: None,
            message_id,
            idempotent,
            origin,
        })
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change())
        .with_effect(Effect::notify_agent_done())
}

fn task_feedback_result(
    annotations: &str,
    source: Option<&phoenix_core::domain::task_approval::TaskDecisionSource>,
) -> ParentTransitionResult {
    let (notice, origin, feedback_id) = match source {
        None => (
            "Plan not approved. The user provided feedback below. \
             You must call propose_task again with a revised plan \
             that addresses their feedback.",
            phoenix_core::domain::db_schema::InputOrigin::UserApi,
            uuid::Uuid::new_v4().to_string(),
        ),
        Some(source) => (
            "Plan not approved. A Coordinator, not the user, provided feedback below. \
             You must call propose_task again with a revised plan \
             that addresses their feedback.",
            source.origin().clone(),
            source.message_id().to_owned(),
        ),
    };
    ParentTransitionResult::new(ParentState::Core(CoreState::LlmRequesting { attempt: 1 }))
        .with_effect(Effect::PersistMessage {
            content: phoenix_core::domain::db_schema::MessageContent::system(notice),
            display_data: None,
            usage_data: None,
            message_id: uuid::Uuid::new_v4().to_string(),
            idempotent: false,
            origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
        })
        .with_effect(Effect::PersistUserInputMessage {
            origin,
            content: phoenix_core::domain::db_schema::MessageContent::user(annotations),
            message_id: feedback_id,
        })
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change())
        .with_effect(Effect::RequestLlm)
}

/// Parent transition function. Handles parent-only states and events, delegates
/// core state + core event combinations to `transition_core`.
///
/// # Errors
///
/// Returns [`TransitionError`] when the parent event is not valid for the
/// current parent state.
///
/// # Panics
///
/// Panics if internal invariants are violated — e.g. a per-tool result count
/// that does not match the tool-call count, or a core transition that yields a
/// state the parent layer cannot represent. These reflect reducer bugs, not
/// reachable inputs.
#[allow(clippy::too_many_lines, clippy::wildcard_enum_match_arm)]
pub fn transition_parent(
    state: &ParentState,
    context: &ConvContext,
    event: ParentEvent,
) -> Result<ParentTransitionResult, TransitionError> {
    match (state, event) {
        // ============================================================
        // Parent-only state: AwaitingTaskApproval
        // ============================================================
        (
            ParentState::AwaitingTaskApproval { .. },
            ParentEvent::Core(
                CoreEvent::UserMessage { .. }
                | CoreEvent::AuthoritativeUserMessage { .. }
                | CoreEvent::UserTriggerContinuation { .. },
            ),
        ) => Err(TransitionError::AwaitingTaskApproval),

        (
            ParentState::AwaitingTaskApproval {
                task_file,
                title,
                priority,
                plan,
                reviewed_proposal,
            },
            ParentEvent::Parent(ParentOnlyEvent::TaskApprovalDecided {
                outcome:
                    TaskApprovalOutcome::Approved {
                        handoff: TaskApprovalHandoff::ContinueInCurrentConversation,
                    },
            }),
        ) => Ok(
            ParentTransitionResult::new(ParentState::Core(CoreState::LlmRequesting { attempt: 1 }))
                .with_effect(Effect::ApproveTask {
                    task_file: task_file.clone(),
                    title: title.clone(),
                    priority: *priority,
                    plan: plan.clone(),
                    reviewed_proposal: reviewed_proposal.clone(),
                    approved_by: None,
                })
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestLlm),
        ),
        (
            ParentState::AwaitingTaskApproval {
                task_file,
                title,
                priority,
                plan,
                reviewed_proposal,
            },
            ParentEvent::Parent(ParentOnlyEvent::TaskApprovalDecided {
                outcome:
                    TaskApprovalOutcome::Approved {
                        handoff: TaskApprovalHandoff::CompactAndContinue,
                    },
            }),
        ) => {
            let request = ContinuationSummaryRequest {
                operation_id: uuid::Uuid::new_v4().to_string(),
                rejected_tool_calls: vec![],
                attempt: 1,
            };
            Ok(
                ParentTransitionResult::new(ParentState::Core(CoreState::AwaitingContinuation {
                    request: request.clone(),
                }))
                .with_effect(Effect::ApproveTask {
                    task_file: task_file.clone(),
                    title: title.clone(),
                    priority: *priority,
                    plan: plan.clone(),
                    reviewed_proposal: reviewed_proposal.clone(),
                    approved_by: None,
                })
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestContinuation { request }),
            )
        }

        (
            ParentState::AwaitingTaskApproval { .. },
            ParentEvent::Parent(ParentOnlyEvent::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::FeedbackProvided { annotations },
            }),
        ) => Ok(task_feedback_result(&annotations, None)),

        (
            ParentState::AwaitingTaskApproval { .. },
            ParentEvent::Parent(ParentOnlyEvent::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::Rejected,
            })
            | ParentEvent::Core(CoreEvent::UserCancel { .. }),
        ) => Ok(task_rejected_result(None)),

        (
            ParentState::AwaitingTaskApproval {
                task_file,
                title,
                priority,
                plan,
                reviewed_proposal,
            },
            ParentEvent::Parent(ParentOnlyEvent::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::Delegated(decision),
            }),
        ) => {
            if !decision.guard.matches(reviewed_proposal.as_ref()) {
                return Err(TransitionError::InvalidTransition {
                    state: "AwaitingTaskApproval",
                    event: "stale task proposal occurrence",
                });
            }
            Ok(match &decision.choice {
                DelegatedChoice::Approve => {
                    ParentTransitionResult::new(ParentState::Core(CoreState::LlmRequesting {
                        attempt: 1,
                    }))
                    .with_effect(Effect::ApproveTask {
                        task_file: task_file.clone(),
                        title: title.clone(),
                        priority: *priority,
                        plan: plan.clone(),
                        reviewed_proposal: reviewed_proposal.clone(),
                        approved_by: Some(decision.source.clone()),
                    })
                    .with_effect(Effect::notify_state_change())
                    .with_effect(Effect::RequestLlm)
                }
                DelegatedChoice::Reject => task_rejected_result(Some(&decision.source)),
                DelegatedChoice::RequestChanges { feedback } => {
                    task_feedback_result(feedback, Some(&decision.source))
                }
            })
        }

        (
            ParentState::AwaitingUserResponse { .. },
            ParentEvent::Core(
                CoreEvent::UserMessage { .. }
                | CoreEvent::AuthoritativeUserMessage { .. }
                | CoreEvent::UserTriggerContinuation { .. },
            ),
        ) => Err(TransitionError::AwaitingUserResponse),

        (
            ParentState::AwaitingUserResponse {
                ask_message_id,
                tool_use_id,
                request_authority,
                ..
            },
            ParentEvent::Parent(ParentOnlyEvent::UserQuestionDismissed { request_id }),
        ) if request_authority.matches_submitted(request_id.as_ref()) => Ok(
            ParentTransitionResult::new(ParentState::Core(CoreState::Idle))
                .with_effect(Effect::SettleQuestion {
                    ask: AskReference {
                        message_id: ask_message_id.clone(),
                        tool_use_id: tool_use_id.clone(),
                        request_authority: request_authority.clone(),
                    },
                    message_id: uuid::Uuid::new_v4().to_string(),
                    settlement: QuestionSettlement::Dismissed {
                        marker: USER_QUESTION_DISMISSED_MARKER,
                    },
                })
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change()),
        ),

        (
            ParentState::AwaitingUserResponse {
                questions,
                ask_message_id,
                tool_use_id,
                request_authority,
            },
            ParentEvent::Parent(ParentOnlyEvent::UserQuestionResponse {
                source,
                request_id,
                answers,
                annotations,
            }),
        ) if request_authority.matches_submitted(request_id.as_ref()) => {
            let answered_by_conversation = source.as_ref().is_some_and(|source| {
                matches!(
                    source.origin,
                    phoenix_core::domain::db_schema::InputOrigin::InternalConversation { .. }
                        | phoenix_core::domain::db_schema::InputOrigin::RemoteCoordinator { .. }
                )
            });
            let responder = if answered_by_conversation {
                phoenix_core::domain::sm_state::QuestionResponder::Coordinator
            } else {
                phoenix_core::domain::sm_state::QuestionResponder::User
            };
            let answers_text = phoenix_core::domain::sm_state::render_question_answers(
                questions,
                &answers,
                annotations.as_ref(),
                responder,
            );

            let user_text = if answered_by_conversation {
                format!("The Coordinator answered your questions for the user:\n{answers_text}")
            } else {
                format!("Here are my answers:\n{answers_text}")
            };

            Ok(
                ParentTransitionResult::new(ParentState::Core(CoreState::LlmRequesting {
                    attempt: 1,
                }))
                .with_effect(Effect::SettleQuestion {
                    ask: AskReference {
                        message_id: ask_message_id.clone(),
                        tool_use_id: tool_use_id.clone(),
                        request_authority: request_authority.clone(),
                    },
                    message_id: source.as_ref().map_or_else(
                        || uuid::Uuid::new_v4().to_string(),
                        |s| s.message_id.clone(),
                    ),
                    settlement: QuestionSettlement::Answered {
                        content: phoenix_core::domain::db_schema::MessageContent::user(user_text),
                        origin: source
                            .map_or(phoenix_core::domain::db_schema::InputOrigin::UserApi, |s| {
                                s.origin
                            }),
                    },
                })
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestLlm),
            )
        }

        (
            ParentState::AwaitingUserResponse { .. },
            ParentEvent::Parent(
                ParentOnlyEvent::UserQuestionResponse { .. }
                | ParentOnlyEvent::UserQuestionDismissed { .. },
            ),
        ) => Err(TransitionError::InvalidTransition {
            state: "AwaitingUserResponse",
            event: "stale question request identity",
        }),

        // ============================================================
        // Parent-only state: AwaitingRecovery (REQ-BED-030)
        // ============================================================
        (
            ParentState::AwaitingRecovery { resume, .. },
            ParentEvent::Parent(ParentOnlyEvent::CredentialBecameAvailable { observed_at }),
        ) => match resume {
            RecoveryResumeTarget::ConversationTurn => Ok(ParentTransitionResult::new(
                ParentState::Core(CoreState::LlmRequesting { attempt: 1 }),
            )
            .with_effect(Effect::PersistState)
            .with_effect(Effect::RequestLlm)),
            RecoveryResumeTarget::ContinuationSummary { request } => Ok(
                ParentTransitionResult::new(ParentState::Core(CoreState::AwaitingContinuation {
                    request: request.clone(),
                }))
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestContinuation {
                    request: request.clone(),
                }),
            ),
            RecoveryResumeTarget::ServerOverloadRetry { retry } => {
                let next_attempt = retry.attempt + 1;
                if next_attempt > OVERLOAD_MAX_ATTEMPTS {
                    return overload_terminal(
                        retry,
                        "Automatic overload retry attempts exhausted during credential recovery"
                            .to_string(),
                        ErrorKind::ServerOverloaded,
                        None,
                    )
                    .map(CoreTransitionResult::into_parent_result);
                }
                if observed_at >= retry.deadline_at {
                    return overload_terminal(
                        retry,
                        "Server overload retry deadline elapsed during credential recovery"
                            .to_string(),
                        ErrorKind::ServerOverloaded,
                        None,
                    )
                    .map(CoreTransitionResult::into_parent_result);
                }
                let mut next_retry = retry.clone();
                next_retry.attempt = next_attempt;
                next_retry.phase = ServerOverloadPhase::InFlight;
                let effect = match &next_retry.target {
                    ServerOverloadTarget::Ordinary => Effect::RequestLlm,
                    target @ ServerOverloadTarget::Continuation { .. } => {
                        Effect::RequestContinuation {
                            request: target
                                .continuation_request(next_attempt)
                                .expect("continuation overload target reconstructs its request"),
                        }
                    }
                };
                Ok(ParentTransitionResult::new(ParentState::Core(
                    CoreState::ServerOverloadRetrying { retry: next_retry },
                ))
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change())
                .with_effect(effect))
            }
        },

        (
            ParentState::AwaitingRecovery {
                resume: RecoveryResumeTarget::ServerOverloadRetry { retry },
                ..
            },
            ParentEvent::Core(CoreEvent::OverloadRetryDeadlineExpired),
        ) => overload_terminal(
            retry,
            "Server overload retry deadline elapsed during credential recovery".to_string(),
            ErrorKind::ServerOverloaded,
            None,
        )
        .map(CoreTransitionResult::into_parent_result),

        (
            ParentState::AwaitingRecovery {
                error_kind,
                resume: RecoveryResumeTarget::ServerOverloadRetry { retry },
                ..
            },
            ParentEvent::Parent(ParentOnlyEvent::CredentialHelperFailed { message, cause }),
        ) => overload_terminal(
            retry,
            message.clone(),
            credential_failure_kind(error_kind, cause),
            None,
        )
        .map(CoreTransitionResult::into_parent_result),

        (
            ParentState::AwaitingRecovery {
                error_kind,
                resume: RecoveryResumeTarget::ContinuationSummary { request },
                ..
            },
            ParentEvent::Parent(ParentOnlyEvent::CredentialHelperFailed { message, cause }),
        ) => Ok(ParentTransitionResult::new(ParentState::Core(
            CoreState::RecoverableContinuationFailure {
                failure: RecoverableContinuationFailure {
                    request: request.clone(),
                    error_kind: credential_failure_kind(error_kind, cause),
                    message: message.clone(),
                },
            },
        ))
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change())),

        (
            ParentState::AwaitingRecovery { error_kind, .. },
            ParentEvent::Parent(ParentOnlyEvent::CredentialHelperFailed { message, cause }),
        ) => Ok(
            ParentTransitionResult::new(ParentState::Core(CoreState::Error {
                message: message.clone(),
                error_kind: credential_failure_kind(error_kind, cause),
                resets_at: None,
            }))
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()),
        ),

        (ParentState::AwaitingRecovery { .. }, ParentEvent::Core(CoreEvent::UserCancel { .. })) => {
            Ok(
                ParentTransitionResult::new(ParentState::Core(CoreState::Idle))
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change()),
            )
        }

        // Error dismissal: Error -> Idle, guarded to user-resumable errors.
        // The resumable-only policy and its rationale live in the bedrock spec
        // (core_status dismissal). Non-resumable errors fall through to
        // InvalidTransition.
        (
            ParentState::Core(CoreState::Error { error_kind, .. }),
            ParentEvent::Parent(ParentOnlyEvent::DismissError),
        ) if error_kind.is_user_resumable() => Ok(ParentTransitionResult::new(ParentState::Core(
            CoreState::Idle,
        ))
        // Persist a hidden dismissal marker as the last message so a restart's
        // recovery heuristic does not auto-continue a turn the user dismissed
        // (see ERROR_DISMISSED_MARKER).
        .with_effect(Effect::PersistHiddenSystemMarker {
            marker: ERROR_DISMISSED_MARKER,
            message_id: uuid::Uuid::new_v4().to_string(),
        })
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change())),

        // ============================================================
        // Task resolution: terminal cleanup (mark-merged / abandon) ->
        // Terminal (REQ-BED-029).
        //
        // Reachable from a *stuck* conversation, not just Idle: an Error
        // (e.g. a usage-limit window the user merged around externally) or a
        // ContextExhausted parent whose work was merged externally must still
        // be disposable without first forcing a successful LLM turn. All three
        // converge to Terminal via the same ResolveTask effect. This arm
        // precedes the ContextExhausted catch-all below so TaskResolved is not
        // swallowed as a no-op for that state.
        // ============================================================
        (
            ParentState::Core(
                CoreState::Idle
                | CoreState::Error { .. }
                | CoreState::RecoverableContinuationFailure { .. },
            )
            | ParentState::ContextExhausted { .. },
            ParentEvent::Parent(ParentOnlyEvent::TaskResolved {
                system_message,
                repo_root,
            }),
        ) => Ok(
            ParentTransitionResult::new(ParentState::Terminal).with_effect(Effect::ResolveTask {
                system_message,
                repo_root,
            }),
        ),

        // ============================================================
        // Parent-only state: ContextExhausted
        // ============================================================
        (
            ParentState::ContextExhausted { .. },
            ParentEvent::Core(
                CoreEvent::UserMessage { .. } | CoreEvent::AuthoritativeUserMessage { .. },
            ),
        ) => Err(TransitionError::ContextExhausted),

        (
            ParentState::ContextExhausted { .. },
            ParentEvent::Core(CoreEvent::UserTriggerContinuation { operation_id }),
        ) => {
            let request = ContinuationSummaryRequest {
                operation_id,
                rejected_tool_calls: vec![],
                attempt: 1,
            };
            Ok(
                ParentTransitionResult::new(ParentState::Core(CoreState::AwaitingContinuation {
                    request: request.clone(),
                }))
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestContinuation { request }),
            )
        }

        (state @ ParentState::ContextExhausted { .. }, _event) => {
            Ok(ParentTransitionResult::new(state.clone()))
        }

        // ============================================================
        // Parent-only state: Terminal / handed-off
        // ============================================================
        (
            ParentState::HandedOff { .. },
            ParentEvent::Core(
                CoreEvent::UserMessage { .. } | CoreEvent::AuthoritativeUserMessage { .. },
            ),
        )
        | (
            ParentState::Terminal,
            ParentEvent::Core(
                CoreEvent::UserMessage { .. } | CoreEvent::AuthoritativeUserMessage { .. },
            ),
        ) => Err(TransitionError::ConversationTerminal),

        (state @ ParentState::HandedOff { .. }, _event) => {
            Ok(ParentTransitionResult::new(state.clone()))
        }

        (ParentState::Terminal, _event) => Ok(ParentTransitionResult::new(ParentState::Terminal)),

        // ============================================================
        // Parent-specific LLM response interceptions (before core)
        //
        // Combined into a single match arm to avoid borrow-after-move
        // issues with guards on the same event payload.
        // ============================================================
        (
            ParentState::Core(
                core_state @ (CoreState::LlmRequesting { .. }
                | CoreState::ServerOverloadRetrying {
                    retry:
                        ServerOverloadRetry {
                            target: ServerOverloadTarget::Ordinary,
                            phase: ServerOverloadPhase::InFlight,
                            ..
                        },
                }),
            ),
            ParentEvent::Core(CoreEvent::LlmResponse {
                content,
                tool_calls,
                usage: usage_data,
                request_id,
                ..
            }),
        ) => {
            let final_attempt = match core_state {
                CoreState::LlmRequesting { attempt } => *attempt,
                CoreState::ServerOverloadRetrying { retry } => retry.attempt,
                _ => unreachable!("response interception only accepts request states"),
            };
            // REQ-LRV-006: stamp the retry count onto every parent-intercepted
            // assistant message (propose_task / ask_user_question — typed,
            // malformed, and validation-retry branches all persist a
            // checkpointed AssistantMessage). Without this the retry audit
            // trail is missing on exactly these tool replies, unlike the
            // normal no-tool/tool paths. `content` is a parameter (not
            // captured by ref) so each branch can still move its own `content`
            // into `AssistantMessage::new` after calling this.
            let make_display_data = |c: &[phoenix_core::domain::llm_types::ContentBlock]| {
                let mut dd = context
                    .execution_environment
                    .working_dir()
                    .and_then(|cwd| compute_bash_display_data(c, cwd));
                stamp_retry_count(&mut dd, final_attempt);
                dd
            };
            // REQ-WL-002f: self-close must be the only tool call in its response.
            let self_close_mixed = context.is_ordinary_parent()
                && tool_calls.len() > 1
                && tool_calls.iter().any(|t| match &t.input {
                    ToolInput::Unknown { name, .. } | ToolInput::Malformed { name, .. } => {
                        name == SELF_CLOSE_TOOL_NAME
                    }
                    ToolInput::Bash(_)
                    | ToolInput::Think(_)
                    | ToolInput::Patch(_)
                    | ToolInput::KeywordSearch(_)
                    | ToolInput::ReadImage(_)
                    | ToolInput::PresentSvg(_)
                    | ToolInput::CoordinatorPresentSvg(_)
                    | ToolInput::SpawnAgents(_)
                    | ToolInput::ContinueSubagent(_)
                    | ToolInput::SubmitResult(_)
                    | ToolInput::SubmitPartial(_)
                    | ToolInput::SubmitError(_)
                    | ToolInput::ProposeTask(_)
                    | ToolInput::AskUserQuestion(_) => false,
                });
            if self_close_mixed {
                let msg = format!(
                    "{SELF_CLOSE_TOOL_NAME} must be the only tool in response; none of these \
                     calls ran. Finish other work first, then call {SELF_CLOSE_TOOL_NAME} alone."
                );
                let display_data = make_display_data(&content);
                let assistant_message = AssistantMessage::new(
                    request_id.clone(),
                    content,
                    Some(usage_data),
                    display_data,
                );
                let error_results: Vec<ToolResult> = tool_calls
                    .iter()
                    .map(|t| ToolResult::error(t.id.clone(), msg.clone()))
                    .collect();
                let checkpoint = CheckpointData::tool_round(assistant_message, error_results)?;
                return Ok(ParentTransitionResult::new(ParentState::Core(
                    CoreState::LlmRequesting { attempt: 1 },
                ))
                .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestLlm));
            }
            // REQ-BED-028: propose_task interception (checked first).
            //
            // Find the propose_task call whether it parsed as typed input or
            // failed serde (ToolInput::Malformed{name: "propose_task"}). The
            // two cases dispatch differently but share the same pre-checks
            // (mode, "must be the only tool") because they are both the LLM
            // calling propose_task — only the payload differs.
            let propose_task_call = (context.is_ordinary_parent())
                .then(|| {
                    tool_calls.iter().find_map(|t| match &t.input {
                        ToolInput::ProposeTask(input) => Some((t, ProposeTaskCall::Typed(input))),
                        ToolInput::Malformed { name, error, .. } if name == "propose_task" => {
                            Some((t, ProposeTaskCall::Malformed(error.as_str())))
                        }
                        ToolInput::Bash(_)
                        | ToolInput::Think(_)
                        | ToolInput::Patch(_)
                        | ToolInput::KeywordSearch(_)
                        | ToolInput::ReadImage(_)
                        | ToolInput::PresentSvg(_)
                        | ToolInput::CoordinatorPresentSvg(_)
                        | ToolInput::SpawnAgents(_)
                        | ToolInput::ContinueSubagent(_)
                        | ToolInput::SubmitResult(_)
                        | ToolInput::SubmitPartial(_)
                        | ToolInput::SubmitError(_)
                        | ToolInput::AskUserQuestion(_)
                        | ToolInput::Unknown { .. }
                        | ToolInput::Malformed { .. } => None,
                    })
                })
                .flatten();
            if let Some((tool, call)) = propose_task_call {
                if tool_calls.len() > 1 {
                    let msg = "propose_task must be the only tool in response".to_string();
                    let display_data = make_display_data(&content);
                    let assistant_message = AssistantMessage::new(
                        request_id.clone(),
                        content,
                        Some(usage_data),
                        display_data,
                    );
                    let error_results: Vec<ToolResult> = tool_calls
                        .iter()
                        .map(|t| ToolResult::error(t.id.clone(), msg.clone()))
                        .collect();
                    let checkpoint = CheckpointData::tool_round(assistant_message, error_results)?;
                    return Ok(ParentTransitionResult::new(ParentState::Core(
                        CoreState::LlmRequesting { attempt: 1 },
                    ))
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change())
                    .with_effect(Effect::RequestLlm));
                }

                let input = match call {
                    ProposeTaskCall::Typed(input) => input,
                    ProposeTaskCall::Malformed(err) => {
                        // The payload failed to deserialise into ProposeTaskInput.
                        // Surface the serde error as a tool_result and re-request
                        // the LLM so it can fix the payload, mirroring the
                        // resolve_task_file Err branch below — without this the
                        // typed interception is bypassed and the malformed call
                        // falls through to propose_task's fallback run().
                        let err_msg = format!(
                            "propose_task input failed to parse: {err}. Re-emit the \
                             call with a valid payload (expected `{{\"task_file\": \"<path>\"}}`)."
                        );
                        let display_data = make_display_data(&content);
                        let assistant_message = AssistantMessage::new(
                            request_id.clone(),
                            content,
                            Some(usage_data),
                            display_data,
                        );
                        let tool_result = ToolResult::error(tool.id.clone(), err_msg);
                        let checkpoint =
                            CheckpointData::tool_round(assistant_message, vec![tool_result])?;
                        return Ok(ParentTransitionResult::new(ParentState::Core(
                            CoreState::LlmRequesting { attempt: 1 },
                        ))
                        .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                        .with_effect(Effect::PersistState)
                        .with_effect(Effect::notify_state_change())
                        .with_effect(Effect::RequestLlm));
                    }
                };

                let snapshot = match resolve_task_file(
                    context.filesystem_root(),
                    &context.tasks_dir_name,
                    &input.task_file,
                ) {
                    Ok(s) => s,
                    Err(err_msg) => {
                        // Validation failed: surface the error as a tool_result and
                        // re-request the LLM so it can fix the file (or pick another)
                        // and retry.
                        let display_data = make_display_data(&content);
                        let assistant_message = AssistantMessage::new(
                            request_id.clone(),
                            content,
                            Some(usage_data),
                            display_data,
                        );
                        let tool_result = ToolResult::error(tool.id.clone(), err_msg);
                        let checkpoint =
                            CheckpointData::tool_round(assistant_message, vec![tool_result])?;
                        return Ok(ParentTransitionResult::new(ParentState::Core(
                            CoreState::LlmRequesting { attempt: 1 },
                        ))
                        .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                        .with_effect(Effect::PersistState)
                        .with_effect(Effect::notify_state_change())
                        .with_effect(Effect::RequestLlm));
                    }
                };

                let proposal_eligible = matches!(
                    context.mode_context,
                    Some(
                        ModeContext::Explore { .. }
                            | ModeContext::Work { .. }
                            | ModeContext::Branch { .. }
                            | ModeContext::DetachedApprovedTask { .. }
                    )
                ) || matches!(context.mode, ModeKind::Branch)
                    || (matches!(context.mode_context, Some(ModeContext::Direct))
                        && matches!(
                            context.resource_scope,
                            phoenix_core::work_scope::ResourceScopeKey::Work(_)
                        ));

                if !proposal_eligible {
                    let err_msg = "propose_task is unavailable for this conversation.".to_string();
                    let display_data = make_display_data(&content);
                    let assistant_message = AssistantMessage::new(
                        request_id.clone(),
                        content,
                        Some(usage_data),
                        display_data,
                    );
                    let tool_result = ToolResult::error(tool.id.clone(), err_msg);
                    let checkpoint =
                        CheckpointData::tool_round(assistant_message, vec![tool_result])?;
                    return Ok(ParentTransitionResult::new(ParentState::Core(
                        CoreState::LlmRequesting { attempt: 1 },
                    ))
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change())
                    .with_effect(Effect::RequestLlm));
                }

                if should_trigger_continuation(&usage_data, context) {
                    let tr = handle_context_exhaustion(
                        context,
                        content,
                        tool_calls,
                        usage_data,
                        request_id,
                        final_attempt,
                        match core_state {
                            CoreState::ServerOverloadRetrying { retry } => Some(retry),
                            _ => None,
                        },
                    );
                    return Ok(ParentTransitionResult {
                        new_state: ParentState::try_from(tr.new_state)
                            .expect("handle_context_exhaustion returns parent-valid state"),
                        effects: tr.effects,
                    });
                }

                let tool_result =
                    ToolResult::success(tool.id.clone(), "Plan submitted for review".to_string());
                let display_data = make_display_data(&content);
                let assistant_message = AssistantMessage::new(
                    request_id.clone(),
                    content,
                    Some(usage_data),
                    display_data,
                );
                let checkpoint = CheckpointData::tool_round(assistant_message, vec![tool_result])?;

                return Ok(
                    ParentTransitionResult::new(ParentState::AwaitingTaskApproval {
                        task_file: snapshot.task_file.clone(),
                        title: snapshot.title.clone(),
                        priority: snapshot.priority,
                        plan: snapshot.body_raw.clone(),
                        reviewed_proposal:
                            phoenix_core::domain::task_approval::ProposalOccurrence::capture(
                                &request_id,
                                &tool.id,
                            )
                            .map(|occurrence| {
                                phoenix_core::domain::task_approval::ReviewedProposal::capture(
                                    occurrence,
                                    &snapshot.source,
                                    &snapshot.body_raw,
                                )
                            }),
                    })
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change()),
                );
            }

            // REQ-AUQ-001: ask_user_question interception. Same shape as
            // propose_task: typed input takes the AwaitingUserResponse path,
            // a malformed payload surfaces the serde error to the LLM so it
            // can re-emit. The latter is the structural backstop for the
            // Malformed variant added in task 13018.
            if let Some((tool, call)) = tool_calls
                .iter()
                .filter(|_| !context.is_named_coordinator())
                .find_map(|t| match &t.input {
                    ToolInput::AskUserQuestion(input) => {
                        Some((t, AskUserQuestionCall::Typed(input)))
                    }
                    ToolInput::Malformed { name, error, .. } if name == "ask_user_question" => {
                        Some((t, AskUserQuestionCall::Malformed(error.as_str())))
                    }
                    ToolInput::Bash(_)
                    | ToolInput::Think(_)
                    | ToolInput::Patch(_)
                    | ToolInput::KeywordSearch(_)
                    | ToolInput::ReadImage(_)
                    | ToolInput::PresentSvg(_)
                    | ToolInput::CoordinatorPresentSvg(_)
                    | ToolInput::SpawnAgents(_)
                    | ToolInput::ContinueSubagent(_)
                    | ToolInput::SubmitResult(_)
                    | ToolInput::SubmitPartial(_)
                    | ToolInput::SubmitError(_)
                    | ToolInput::ProposeTask(_)
                    | ToolInput::Unknown { .. }
                    | ToolInput::Malformed { .. } => None,
                })
            {
                if tool_calls.len() > 1 {
                    let msg = "ask_user_question must be the only tool in response".to_string();
                    let display_data = make_display_data(&content);
                    let assistant_message = AssistantMessage::new(
                        request_id.clone(),
                        content,
                        Some(usage_data),
                        display_data,
                    );
                    let error_results: Vec<ToolResult> = tool_calls
                        .iter()
                        .map(|t| ToolResult::error(t.id.clone(), msg.clone()))
                        .collect();
                    let checkpoint = CheckpointData::tool_round(assistant_message, error_results)?;
                    return Ok(ParentTransitionResult::new(ParentState::Core(
                        CoreState::LlmRequesting { attempt: 1 },
                    ))
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change())
                    .with_effect(Effect::RequestLlm));
                }

                let mut input = match call {
                    AskUserQuestionCall::Typed(input) => input.clone(),
                    AskUserQuestionCall::Malformed(err) => {
                        let err_msg = format!(
                            "ask_user_question input failed to parse: {err}. Re-emit the \
                             call with a valid `questions` array."
                        );
                        let display_data = make_display_data(&content);
                        let assistant_message = AssistantMessage::new(
                            request_id.clone(),
                            content,
                            Some(usage_data),
                            display_data,
                        );
                        let tool_result = ToolResult::error(tool.id.clone(), err_msg);
                        let checkpoint =
                            CheckpointData::tool_round(assistant_message, vec![tool_result])?;
                        return Ok(ParentTransitionResult::new(ParentState::Core(
                            CoreState::LlmRequesting { attempt: 1 },
                        ))
                        .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                        .with_effect(Effect::PersistState)
                        .with_effect(Effect::notify_state_change())
                        .with_effect(Effect::RequestLlm));
                    }
                };

                if let Err(err) = input.validate_and_normalize() {
                    let display_data = make_display_data(&content);
                    let assistant_message = AssistantMessage::new(
                        request_id.clone(),
                        content,
                        Some(usage_data),
                        display_data,
                    );
                    let tool_result = ToolResult::error(tool.id.clone(), err);
                    let checkpoint =
                        CheckpointData::tool_round(assistant_message, vec![tool_result])?;
                    return Ok(ParentTransitionResult::new(ParentState::Core(
                        CoreState::LlmRequesting { attempt: 1 },
                    ))
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change())
                    .with_effect(Effect::RequestLlm));
                }

                let tool_result = ToolResult::success(
                    tool.id.clone(),
                    "Awaiting user response. See following message for answers.".to_string(),
                );
                let display_data = make_display_data(&content);
                let assistant_message = AssistantMessage::new(
                    request_id.clone(),
                    content,
                    Some(usage_data),
                    display_data,
                );
                let ask_message_id = assistant_message.message_id.clone();
                let checkpoint = CheckpointData::tool_round(assistant_message, vec![tool_result])?;

                return Ok(
                    ParentTransitionResult::new(ParentState::AwaitingUserResponse {
                        questions: input.questions,
                        tool_use_id: tool.id.clone(),
                        ask_message_id: Some(ask_message_id),
                        request_authority:
                            phoenix_core::domain::sm_state::QuestionRequestAuthority::new(),
                    })
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::notify_state_change()),
                );
            }

            // REQ-BED-019: Context exhaustion check (after propose_task/ask_user_question)
            if should_trigger_continuation(&usage_data, context) {
                let tr = handle_context_exhaustion(
                    context,
                    content,
                    tool_calls,
                    usage_data,
                    request_id,
                    final_attempt,
                    match core_state {
                        CoreState::ServerOverloadRetrying { retry } => Some(retry),
                        _ => None,
                    },
                );
                return Ok(ParentTransitionResult {
                    new_state: ParentState::try_from(tr.new_state)
                        .expect("handle_context_exhaustion returns parent-valid state"),
                    effects: tr.effects,
                });
            }

            // No interception needed — delegate to core
            let core_event = CoreEvent::LlmResponse {
                content,
                tool_calls,
                end_turn: false,
                usage: usage_data,
                request_id,
            };
            let core_result = transition_core(core_state, context, core_event)?;
            Ok(core_result.into_parent_result())
        }

        // AwaitingRecovery interception for auth errors
        (
            ParentState::Core(CoreState::LlmRequesting { .. }),
            ParentEvent::Core(CoreEvent::LlmError {
                message,
                error_kind,
                recovery_in_progress: true,
                ..
            }),
        ) if matches!(error_kind, ErrorKind::Auth) => {
            Ok(ParentTransitionResult::new(ParentState::AwaitingRecovery {
                message: message.clone(),
                error_kind: error_kind.clone(),
                recovery_kind: RecoveryKind::Credential,
                resume: RecoveryResumeTarget::ConversationTurn,
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()))
        }

        (
            ParentState::Core(CoreState::ServerOverloadRetrying { retry }),
            ParentEvent::Core(CoreEvent::LlmError {
                message,
                error_kind,
                recovery_in_progress: true,
                ..
            }),
        ) if matches!(retry.phase, ServerOverloadPhase::InFlight)
            && matches!(error_kind, ErrorKind::Auth) =>
        {
            Ok(ParentTransitionResult::new(ParentState::AwaitingRecovery {
                message: message.clone(),
                error_kind: error_kind.clone(),
                recovery_kind: RecoveryKind::Credential,
                resume: RecoveryResumeTarget::ServerOverloadRetry {
                    retry: retry.clone(),
                },
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()))
        }

        (
            pressure_state,
            ParentEvent::Core(CoreEvent::LlmError {
                message,
                error_kind: ErrorKind::ContextExhausted | ErrorKind::PlannedContextPressure,
                ..
            }),
        ) if matches!(
            pressure_state,
            ParentState::Core(CoreState::LlmRequesting { .. })
        ) || matches!(pressure_state, ParentState::Core(CoreState::ServerOverloadRetrying { retry })
                if matches!(retry.target, ServerOverloadTarget::Ordinary)
                    && matches!(retry.phase, ServerOverloadPhase::InFlight)) =>
        {
            tracing::warn!(detail = %message, "request context pressure requires durable compaction");
            let request = ContinuationSummaryRequest {
                operation_id: uuid::Uuid::new_v4().to_string(),
                rejected_tool_calls: vec![],
                attempt: 1,
            };
            Ok(
                ParentTransitionResult::new(ParentState::Core(CoreState::AwaitingContinuation {
                    request: request.clone(),
                }))
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestContinuation { request }),
            )
        }

        // ============================================================
        // Parent-specific continuation transitions
        // ============================================================
        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::ContinuationResponse {
                operation_id,
                summary,
            }),
        ) if request.operation_id == operation_id => {
            Ok(ParentTransitionResult::new(ParentState::ContextExhausted {
                summary: summary.clone(),
            })
            .with_effect(Effect::continuation_commit(request.clone(), &summary)))
        }

        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::ContinuationResponse { operation_id, .. }),
        ) => {
            tracing::debug!(expected = %request.operation_id, actual = %operation_id, "Absorbing stale ContinuationResponse");
            Ok(ParentTransitionResult::new(state.clone()))
        }

        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::ContinuationFailed {
                operation_id,
                error,
                error_kind,
            }),
        ) if request.operation_id == operation_id => Ok(ParentTransitionResult::new(
            ParentState::Core(CoreState::RecoverableContinuationFailure {
                failure: crate::state::RecoverableContinuationFailure {
                    request: request.clone(),
                    error_kind,
                    message: error,
                },
            }),
        )
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change())),

        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::ContinuationFailed { operation_id, .. }),
        ) => {
            tracing::debug!(expected = %request.operation_id, actual = %operation_id, "Absorbing stale ContinuationFailed");
            Ok(ParentTransitionResult::new(state.clone()))
        }

        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::LlmError {
                message,
                error_kind,
                recovery_in_progress: true,
                ..
            }),
        ) if matches!(error_kind, ErrorKind::Auth) => {
            Ok(ParentTransitionResult::new(ParentState::AwaitingRecovery {
                message: message.clone(),
                error_kind: error_kind.clone(),
                recovery_kind: RecoveryKind::Credential,
                resume: RecoveryResumeTarget::ContinuationSummary {
                    request: request.clone(),
                },
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()))
        }

        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::ContinuationError {
                operation_id,
                error_kind,
                resets_at,
                ..
            }),
        ) if request.operation_id == operation_id
            && retry_policy(&error_kind, None)
                .is_some_and(|policy| request.attempt < policy.max_attempts()) =>
        {
            let policy = retry_policy(&error_kind, None).expect("retry guard established policy");
            let mut next_request = request.clone();
            next_request.attempt += 1;
            let attempt = next_request.attempt;
            Ok(
                ParentTransitionResult::new(ParentState::Core(CoreState::AwaitingContinuation {
                    request: next_request,
                }))
                .with_effect(Effect::PersistState)
                .with_effect(Effect::ScheduleRetry {
                    delay: retry_delay(policy, attempt, &context.conversation_id),
                    attempt,
                    max_attempts: policy.max_attempts(),
                    reason: error_kind_to_attempt_reason(&error_kind),
                    resets_at,
                })
                .with_effect(Effect::notify_state_change()),
            )
        }

        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::ContinuationError {
                operation_id,
                message,
                error_kind,
                ..
            }),
        ) if request.operation_id == operation_id => Ok(ParentTransitionResult::new(
            ParentState::Core(CoreState::RecoverableContinuationFailure {
                failure: crate::state::RecoverableContinuationFailure {
                    request: request.clone(),
                    error_kind,
                    message,
                },
            }),
        )
        .with_effect(Effect::PersistState)
        .with_effect(Effect::notify_state_change())),

        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::ContinuationError { operation_id, .. }),
        ) => {
            tracing::debug!(expected = %request.operation_id, actual = %operation_id, "Absorbing stale ContinuationError");
            Ok(ParentTransitionResult::new(state.clone()))
        }

        (
            ParentState::Core(CoreState::AwaitingContinuation { request }),
            ParentEvent::Core(CoreEvent::LlmError {
                ref message,
                ref error_kind,
                ref observation,
                ..
            }),
        ) if retry_policy(error_kind, observation.as_ref())
            .is_none_or(|policy| request.attempt >= policy.max_attempts()) =>
        {
            Ok(ParentTransitionResult::new(ParentState::Core(
                CoreState::RecoverableContinuationFailure {
                    failure: crate::state::RecoverableContinuationFailure {
                        request: request.clone(),
                        error_kind: error_kind.clone(),
                        message: message.clone(),
                    },
                },
            ))
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()))
        }

        (
            ParentState::Core(CoreState::RecoverableContinuationFailure { .. }),
            ParentEvent::Core(
                CoreEvent::ServerOverloaded { .. }
                | CoreEvent::ContinuationServerOverloaded { .. }
                | CoreEvent::ContinuationResponse { .. }
                | CoreEvent::ContinuationError { .. }
                | CoreEvent::ContinuationFailed { .. },
            ),
        ) => Ok(ParentTransitionResult::new(state.clone())),

        // A delegated decision names an occurrence; it is never silently absorbed.
        (
            state,
            ParentEvent::Parent(ParentOnlyEvent::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::Delegated(_),
            }),
        ) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: "task proposal is no longer pending",
        }),

        // Stale TaskApprovalDecided
        (state, ParentEvent::Parent(ParentOnlyEvent::TaskApprovalDecided { .. })) => {
            tracing::debug!("Absorbing stale TaskApprovalDecided");
            Ok(ParentTransitionResult::new(state.clone()))
        }

        // ============================================================
        // Delegate to core
        // ============================================================
        (ParentState::Core(core_state), ParentEvent::Core(core_event)) => {
            let core_result = transition_core(core_state, context, core_event)?;
            Ok(core_result.into_parent_result())
        }

        // Invalid: parent-only events in non-matching states
        (state, event) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

// ============================================================================
// transition_sub_agent — sub-agent-specific transitions, delegates core
// ============================================================================

/// Sub-agent transition function. Handles sub-agent-only states and events,
/// intercepts core events with sub-agent-specific behavior, delegates the
/// rest to `transition_core`.
///
/// # Errors
///
/// Returns [`TransitionError`] when the sub-agent event is not valid for the
/// current sub-agent state.
///
/// # Panics
///
/// Panics if internal invariants are violated — e.g. a per-tool result count
/// mismatch, or `is_terminal_tool` disagreeing with the terminal-tool match.
/// These reflect reducer bugs, not reachable inputs.
#[allow(clippy::too_many_lines)]
pub fn transition_sub_agent(
    state: &SubAgentState,
    context: &ConvContext,
    event: SubAgentEvent,
) -> Result<SubAgentTransitionResult, TransitionError> {
    use crate::state::SubAgentOutcome;

    if matches!(
        &event,
        SubAgentEvent::Core(CoreEvent::ToolComplete {
            result: ToolRoundResult::PendingSelfGoal { .. },
            ..
        })
    ) {
        return Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: "ToolRoundComplete",
        });
    }
    if let (SubAgentState::Core(core), SubAgentEvent::Core(event)) = (state, &event) {
        if let Some(partial) = cancel_ordinary_sibling(core, event, "Cancelled by parent") {
            return partial.map(|partial| SubAgentTransitionResult {
                new_state: SubAgentState::Core(partial.new_state),
                effects: partial.effects,
            });
        }
    }
    match (state, event) {
        // ============================================================
        // Terminal state absorption (Completed / Failed)
        // ============================================================
        // A first request and a request resumed after credential recovery both
        // start the child's own turn at attempt 1 and dispatch only the request.
        (
            SubAgentState::Core(CoreState::Idle),
            SubAgentEvent::SubAgent(SubAgentOnlyEvent::PersistedBootstrap),
        )
        | (
            SubAgentState::AwaitingRecovery { .. },
            SubAgentEvent::SubAgent(SubAgentOnlyEvent::CredentialBecameAvailable),
        ) => Ok(
            SubAgentTransitionResult::new(SubAgentState::Core(CoreState::LlmRequesting {
                attempt: 1,
            }))
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change())
            .with_effect(Effect::RequestLlm),
        ),
        (_, SubAgentEvent::SubAgent(SubAgentOnlyEvent::PersistedBootstrap)) => {
            Err(TransitionError::InvalidTransition {
                state: state.variant_name(),
                event: "PersistedSubAgentBootstrap",
            })
        }

        // ============================================================
        // Terminal state absorption (Completed / Failed)
        // ============================================================
        (SubAgentState::Completed { .. } | SubAgentState::Failed { .. }, _event) => {
            Ok(SubAgentTransitionResult::new(state.clone()))
        }

        // ============================================================
        // Grace Turn Exhausted (REQ-BED-026)
        // ============================================================
        (_, SubAgentEvent::SubAgent(SubAgentOnlyEvent::GraceTurnExhausted { result })) => {
            let (state, outcome) = sub_agent_budget_exhausted(result);
            Ok(SubAgentTransitionResult::new(state)
                .with_effect(Effect::PersistState)
                .with_effect(Effect::NotifyParent { outcome }))
        }

        // ============================================================
        // Sub-agent UserCancel during ToolExecuting -> CancellingTool + AbortTool
        // ============================================================
        // A sub-agent's in-flight tool (bash/patch) mutates the worktree it
        // shares with its parent. The sub-agent must abort the tool AND defer
        // notifying the parent until that tool has actually settled — otherwise
        // the parent is told the sub-agent stopped while the tool task is still
        // mid-flight, then resumes and reads/writes the shared worktree
        // concurrently. Route through `CancellingTool` (mirroring the parent's
        // `ToolExecuting + UserCancel` path) and only settle to Failed +
        // NotifyParent once the tool's `ToolAborted`/`ToolComplete` arrives.
        // (A sub-agent cannot itself spawn sub-agents, so `pending_sub_agents`
        // is always empty here; carry it through verbatim for shape parity.)
        (
            SubAgentState::Core(CoreState::ToolExecuting {
                current_tool,
                remaining_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            }),
            SubAgentEvent::Core(CoreEvent::UserCancel { reason: _, cause }),
        ) => Ok(
            SubAgentTransitionResult::new(SubAgentState::Core(CoreState::CancellingTool {
                tool_use_id: current_tool.id.clone(),
                cause,
                skipped_tools: remaining_tools.clone(),
                completed_results: completed_results.clone(),
                assistant_message: assistant_message.clone(),
                pending_sub_agents: pending_sub_agents.clone(),
            }))
            .with_effect(Effect::AbortTool {
                tool_use_id: current_tool.id.clone(),
            })
            .with_effect(Effect::PersistState),
        ),

        // ============================================================
        // Sub-agent CancellingTool + ToolAborted/ToolComplete -> Failed
        // ============================================================
        // Partial sibling receipts are handled before this terminal arm.
        (
            SubAgentState::Core(CoreState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                ..
            }),
            SubAgentEvent::Core(
                ref settled @ (CoreEvent::ToolAborted {
                    tool_use_id: ref settled_id,
                }
                | CoreEvent::ToolCancellationRetired {
                    tool_use_id: ref settled_id,
                }
                | CoreEvent::ToolComplete {
                    tool_use_id: ref settled_id,
                    ..
                }),
            ),
        ) if tool_use_id == settled_id => {
            let (error, error_kind, outcome) = match cause {
                CancelCause::Timeout => (
                    "Sub-agent timed out".to_string(),
                    ErrorKind::TimedOut,
                    SubAgentOutcome::TimedOut,
                ),
                CancelCause::UserRequested
                | CancelCause::RuntimeToolCycleCap
                | CancelCause::OwnerRuntimeStop { .. }
                | CancelCause::OwnerStop { .. } => {
                    let error = "Cancelled by parent".to_string();
                    (
                        error.clone(),
                        ErrorKind::Cancelled,
                        SubAgentOutcome::Failure {
                            error,
                            error_kind: ErrorKind::Cancelled,
                        },
                    )
                }
            };
            let tail: Vec<ToolRoundResult> = match settled {
                CoreEvent::ToolComplete { result, .. } => vec![settle_cancelled_receipt(
                    result.clone(),
                    "Cancelled by parent",
                )],
                CoreEvent::ToolAborted { .. } | CoreEvent::ToolCancellationRetired { .. } => {
                    build_cancellation_results(tool_use_id, "Cancelled by parent", skipped_tools)
                        .into_iter()
                        .map(Into::into)
                        .collect()
                }
                CoreEvent::UserMessage { .. }
                | CoreEvent::AuthoritativeUserMessage { .. }
                | CoreEvent::UserCancel { .. }
                | CoreEvent::LlmResponse { .. }
                | CoreEvent::LlmError { .. }
                | CoreEvent::ServerOverloaded { .. }
                | CoreEvent::ContinuationServerOverloaded { .. }
                | CoreEvent::OverloadRetryDeadlineExpired
                | CoreEvent::RetryTimeout { .. }
                | CoreEvent::SpawnAgentsComplete { .. }
                | CoreEvent::SubAgentResult { .. }
                | CoreEvent::ContinuationResponse { .. }
                | CoreEvent::ContinuationFailed { .. }
                | CoreEvent::ContinuationError { .. }
                | CoreEvent::UserTriggerContinuation { .. }
                | CoreEvent::SteerDrainedUserMessages { .. } => {
                    unreachable!("terminal cancellation receipt matched above")
                }
            };
            let checkpoint =
                source_order_checkpoint(assistant_message, completed_results.clone(), tail)?;
            Ok(
                SubAgentTransitionResult::new(SubAgentState::Failed { error, error_kind })
                    .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::NotifyParent { outcome }),
            )
        }

        // ============================================================
        // Sub-agent UserCancel while already CancellingTool -> absorb
        // ============================================================
        // A second UserCancel can arrive (the per-agent timeout and the parent
        // cancel are independent senders) before the aborting tool settles. Stay
        // in CancellingTool and do NOT notify the parent: notifying now would let
        // the parent resume while the tool task is still aborting, recreating the
        // write-after-cancel race this state exists to prevent. The eventual
        // ToolAborted/ToolComplete settles the round (arm above).
        (
            cancelling @ SubAgentState::Core(CoreState::CancellingTool { .. }),
            SubAgentEvent::Core(CoreEvent::UserCancel { reason: _, .. }),
        ) => Ok(SubAgentTransitionResult::new(cancelling.clone())),

        // ============================================================
        // Sub-agent UserCancel -> Failed (from any other non-terminal core state)
        // ============================================================
        (SubAgentState::Core(_), SubAgentEvent::Core(CoreEvent::UserCancel { reason, cause })) => {
            Ok(sub_agent_cancelled(reason, cause))
        }

        // Overload retry exhaustion is terminal for sub-agents. Core state uses
        // Error for ordinary conversations; translate that terminal result into
        // Failed and notify the parent so fan-in cannot remain stranded.
        (
            SubAgentState::Core(
                core_state @ (CoreState::LlmRequesting { .. }
                | CoreState::ServerOverloadRetrying { .. }),
            ),
            SubAgentEvent::Core(
                core_event @ (CoreEvent::ServerOverloaded { .. }
                | CoreEvent::ContinuationServerOverloaded { .. }
                | CoreEvent::OverloadRetryDeadlineExpired
                | CoreEvent::RetryTimeout { .. }),
            ),
        ) => {
            let core_result = transition_core(core_state, context, core_event)?;
            if let CoreState::Error {
                message,
                error_kind,
                ..
            } = &core_result.new_state
            {
                return Ok(SubAgentTransitionResult::new(SubAgentState::Failed {
                    error: message.clone(),
                    error_kind: error_kind.clone(),
                })
                .with_effect(Effect::PersistState)
                .with_effect(Effect::NotifyParent {
                    outcome: SubAgentOutcome::Failure {
                        error: message.clone(),
                        error_kind: error_kind.clone(),
                    },
                }));
            }
            Ok(core_result.into_sub_agent_result())
        }

        // ============================================================
        // Sub-agent credential recovery: wait, then resume the same request
        // ============================================================
        // A credential source that is actively recovering holds the child in
        // `AwaitingRecovery`; the history is untouched, so resuming re-issues
        // only the pending request and re-runs no tool. A source that is not
        // recovering (including one that explicitly requires a human sign-in)
        // never reaches this arm: its error carries `recovery_in_progress:
        // false` and fails the child immediately below.
        (
            SubAgentState::Core(CoreState::LlmRequesting { .. }),
            SubAgentEvent::Core(CoreEvent::LlmError {
                message,
                error_kind: ErrorKind::Auth,
                recovery_in_progress: true,
                ..
            }),
        ) => Ok(
            SubAgentTransitionResult::new(SubAgentState::AwaitingRecovery {
                message,
                error_kind: ErrorKind::Auth,
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::notify_state_change()),
        ),

        (
            SubAgentState::AwaitingRecovery { error_kind, .. },
            SubAgentEvent::SubAgent(SubAgentOnlyEvent::CredentialHelperFailed { message, cause }),
        ) => {
            let error_kind = credential_failure_kind(error_kind, cause);
            Ok(SubAgentTransitionResult::new(SubAgentState::Failed {
                error: message.clone(),
                error_kind: error_kind.clone(),
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::NotifyParent {
                outcome: SubAgentOutcome::Failure {
                    error: message,
                    error_kind,
                },
            }))
        }

        (
            SubAgentState::AwaitingRecovery { .. },
            SubAgentEvent::SubAgent(SubAgentOnlyEvent::CredentialRecoveryExpired { bound }),
        ) => {
            let error = format!(
                "Credential recovery did not finish within {}; the sub-agent stopped waiting",
                describe_wait_bound(bound)
            );
            Ok(SubAgentTransitionResult::new(SubAgentState::Failed {
                error: error.clone(),
                error_kind: ErrorKind::TimedOut,
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::NotifyParent {
                outcome: SubAgentOutcome::Failure {
                    error,
                    error_kind: ErrorKind::TimedOut,
                },
            }))
        }

        (
            SubAgentState::AwaitingRecovery { .. },
            SubAgentEvent::Core(CoreEvent::UserCancel { reason, cause }),
        ) => Ok(sub_agent_cancelled(reason, cause)),

        (SubAgentState::AwaitingRecovery { .. }, event) => {
            Err(TransitionError::InvalidTransition {
                state: state.variant_name(),
                event: event.variant_name(),
            })
        }

        // ============================================================
        // Sub-agent LLM error handling (non-retryable or exhausted -> Failed)
        // ============================================================
        (
            SubAgentState::Core(CoreState::LlmRequesting { attempt }),
            SubAgentEvent::Core(CoreEvent::LlmError {
                message,
                error_kind,
                observation,
                ..
            }),
        ) if retry_policy(&error_kind, observation.as_ref())
            .is_none_or(|policy| *attempt >= policy.max_attempts()) =>
        {
            let error_message =
                retry_terminal_message(&error_kind, *attempt, &message, observation.as_ref());
            Ok(SubAgentTransitionResult::new(SubAgentState::Failed {
                error: error_message.clone(),
                error_kind: error_kind.clone(),
            })
            .with_effect(Effect::PersistState)
            .with_effect(Effect::NotifyParent {
                outcome: SubAgentOutcome::Failure {
                    error: error_message,
                    error_kind,
                },
            }))
        }

        // ============================================================
        // Sub-agent LLM response handling (combined to avoid
        // borrow-after-move issues with guards)
        // ============================================================
        (
            SubAgentState::Core(CoreState::LlmRequesting { attempt }),
            SubAgentEvent::Core(CoreEvent::LlmResponse {
                content,
                tool_calls,
                usage: usage_data,
                request_id,
                ..
            }),
        ) => {
            let final_attempt = *attempt;
            // Context exhaustion check first (sub-agent fails immediately)
            if should_trigger_continuation(&usage_data, context) {
                let tr = handle_context_exhaustion(
                    context,
                    content,
                    tool_calls,
                    usage_data,
                    request_id,
                    final_attempt,
                    None,
                );
                return Ok(SubAgentTransitionResult {
                    new_state: SubAgentState::try_from(tr.new_state)
                        .expect("sub-agent context exhaustion returns Failed"),
                    effects: tr.effects,
                });
            }

            if tool_calls.is_empty() {
                let result_text = extract_text_from_content(&content);
                let (state, outcome) = if context.sub_agent_grace {
                    sub_agent_budget_exhausted(Some(result_text))
                } else {
                    (
                        SubAgentState::Completed {
                            result: result_text.clone(),
                        },
                        SubAgentOutcome::ImplicitCompletion {
                            result: result_text,
                        },
                    )
                };
                let mut tr = SubAgentTransitionResult::new(state);
                if !content.is_empty() {
                    tr = tr.with_effect(Effect::persist_agent_message(
                        content,
                        Some(usage_data),
                        context.execution_environment.working_dir(),
                        request_id,
                        final_attempt,
                    ));
                }
                return Ok(tr
                    .with_effect(Effect::PersistState)
                    .with_effect(Effect::NotifyParent { outcome }));
            }

            let stale_partial = !context.sub_agent_grace
                && tool_calls
                    .iter()
                    .any(|tool| tool.input.tool_name() == "submit_partial");
            let terminal_tool = tool_calls.iter().find(|tool| tool.input.is_terminal_tool());
            if stale_partial || terminal_tool.is_some() && tool_calls.len() > 1 {
                let msg = if stale_partial {
                    "submit_partial is only available on the turn-limit grace request"
                } else {
                    "A sub-agent submission must be the only tool in its response"
                };
                let display_data = context
                    .execution_environment
                    .working_dir()
                    .and_then(|cwd| compute_bash_display_data(&content, cwd));
                let assistant_message = AssistantMessage::new(
                    request_id.clone(),
                    content,
                    Some(usage_data),
                    display_data,
                );
                let error_results: Vec<ToolResult> = tool_calls
                    .iter()
                    .map(|t| ToolResult::error(t.id.clone(), msg.to_owned()))
                    .collect();
                let checkpoint = CheckpointData::tool_round(assistant_message, error_results)?;
                return Ok(SubAgentTransitionResult::new(SubAgentState::Core(
                    CoreState::LlmRequesting { attempt: 1 },
                ))
                .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestLlm));
            }

            if let Some(terminal_tool) = terminal_tool {
                return match &terminal_tool.input {
                    ToolInput::SubmitResult(input) => {
                        Ok(SubAgentTransitionResult::new(SubAgentState::Completed {
                            result: input.result.clone(),
                        })
                        .with_effect(Effect::persist_agent_message(
                            content,
                            Some(usage_data),
                            context.execution_environment.working_dir(),
                            request_id,
                            final_attempt,
                        ))
                        .with_effect(Effect::PersistState)
                        .with_effect(Effect::NotifyParent {
                            outcome: SubAgentOutcome::Success {
                                result: input.result.clone(),
                            },
                        }))
                    }
                    ToolInput::SubmitError(input) => {
                        Ok(SubAgentTransitionResult::new(SubAgentState::Failed {
                            error: input.error.clone(),
                            error_kind: ErrorKind::SubAgentError,
                        })
                        .with_effect(Effect::persist_agent_message(
                            content,
                            Some(usage_data),
                            context.execution_environment.working_dir(),
                            request_id,
                            final_attempt,
                        ))
                        .with_effect(Effect::PersistState)
                        .with_effect(Effect::NotifyParent {
                            outcome: SubAgentOutcome::Failure {
                                error: input.error.clone(),
                                error_kind: ErrorKind::SubAgentError,
                            },
                        }))
                    }
                    ToolInput::SubmitPartial(input) => {
                        let (state, outcome) =
                            sub_agent_budget_exhausted(Some(input.report().to_owned()));
                        Ok(SubAgentTransitionResult::new(state)
                            .with_effect(Effect::persist_agent_message(
                                content,
                                Some(usage_data),
                                context.execution_environment.working_dir(),
                                request_id,
                                final_attempt,
                            ))
                            .with_effect(Effect::PersistState)
                            .with_effect(Effect::NotifyParent { outcome }))
                    }
                    ToolInput::Bash(_)
                    | ToolInput::Think(_)
                    | ToolInput::Patch(_)
                    | ToolInput::KeywordSearch(_)
                    | ToolInput::ReadImage(_)
                    | ToolInput::PresentSvg(_)
                    | ToolInput::CoordinatorPresentSvg(_)
                    | ToolInput::SpawnAgents(_)
                    | ToolInput::ContinueSubagent(_)
                    | ToolInput::ProposeTask(_)
                    | ToolInput::AskUserQuestion(_)
                    | ToolInput::Unknown { .. }
                    | ToolInput::Malformed { .. } => {
                        unreachable!("is_terminal_tool returned true for non-terminal tool")
                    }
                };
            }

            // REQ-PROJ-008 / REQ-PROJ-036 (SubAgentProposeTaskRejected): a
            // sub-agent never gets `propose_task` in its registry, so a sole
            // `propose_task` call here is a stale/replayed payload. Reject it in
            // the state machine — task management belongs to the parent — rather
            // than routing it through the executor's unreachable `run()`
            // fallback. The context-exhaustion check above wins at the
            // threshold, so an over-budget sub-agent fails instead of looping on
            // rejected propose_task errors.
            if tool_calls.len() == 1 && matches!(tool_calls[0].input, ToolInput::ProposeTask(_)) {
                let err_msg =
                    "propose_task is not available to sub-agents — task management is the \
                     parent conversation's job."
                        .to_string();
                let display_data = context
                    .execution_environment
                    .working_dir()
                    .and_then(|cwd| compute_bash_display_data(&content, cwd));
                let assistant_message = AssistantMessage::new(
                    request_id.clone(),
                    content,
                    Some(usage_data),
                    display_data,
                );
                let tool_result = ToolResult::error(tool_calls[0].id.clone(), err_msg);
                let checkpoint = CheckpointData::tool_round(assistant_message, vec![tool_result])?;
                return Ok(SubAgentTransitionResult::new(SubAgentState::Core(
                    CoreState::LlmRequesting { attempt: 1 },
                ))
                .with_effect(Effect::PersistCheckpoint { data: checkpoint })
                .with_effect(Effect::PersistState)
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestLlm));
            }

            // Normal tool execution -> delegate to core
            let core_event = CoreEvent::LlmResponse {
                content,
                tool_calls,
                end_turn: false,
                usage: usage_data,
                request_id,
            };
            let SubAgentState::Core(core_state) = state else {
                unreachable!()
            };
            let core_result = transition_core(core_state, context, core_event)?;
            Ok(core_result.into_sub_agent_result())
        }

        // ============================================================
        // Delegate to core for everything else
        // ============================================================
        (SubAgentState::Core(core_state), SubAgentEvent::Core(core_event)) => {
            let core_result = transition_core(core_state, context, core_event)?;
            Ok(core_result.into_sub_agent_result())
        }

        // Recovery notifications are meaningful only while awaiting recovery.
        (
            SubAgentState::Core(_),
            event @ SubAgentEvent::SubAgent(
                SubAgentOnlyEvent::CredentialBecameAvailable
                | SubAgentOnlyEvent::CredentialHelperFailed { .. }
                | SubAgentOnlyEvent::CredentialRecoveryExpired { .. },
            ),
        ) => Err(TransitionError::InvalidTransition {
            state: state.variant_name(),
            event: event.variant_name(),
        }),
    }
}

/// A sub-agent stopped by its parent: the REQ-SA-006 deadline reports
/// `TimedOut`, any other cancel reports `Cancelled`.
fn sub_agent_cancelled(reason: Option<String>, cause: CancelCause) -> SubAgentTransitionResult {
    if cause == CancelCause::Timeout {
        return SubAgentTransitionResult::new(SubAgentState::Failed {
            error: "Sub-agent timed out".to_string(),
            error_kind: ErrorKind::TimedOut,
        })
        .with_effect(Effect::AbortLlm)
        .with_effect(Effect::PersistState)
        .with_effect(Effect::NotifyParent {
            outcome: SubAgentOutcome::TimedOut,
        });
    }
    let error = reason.unwrap_or_else(|| "Cancelled by parent".to_string());
    SubAgentTransitionResult::new(SubAgentState::Failed {
        error: error.clone(),
        error_kind: ErrorKind::Cancelled,
    })
    .with_effect(Effect::AbortLlm)
    .with_effect(Effect::PersistState)
    .with_effect(Effect::NotifyParent {
        outcome: SubAgentOutcome::Failure {
            error,
            error_kind: ErrorKind::Cancelled,
        },
    })
}

/// Render a credential-recovery wait bound for a failure message
/// ("15 minutes", "30 seconds", "250 ms").
fn describe_wait_bound(bound: std::time::Duration) -> String {
    let secs = bound.as_secs();
    if bound.subsec_nanos() != 0 {
        return format!("{} ms", bound.as_millis());
    }
    let (count, singular, plural) = if secs >= 60 && secs.is_multiple_of(60) {
        (secs / 60, "minute", "minutes")
    } else {
        (secs, "second", "seconds")
    };
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn sub_agent_budget_exhausted(report: Option<String>) -> (SubAgentState, SubAgentOutcome) {
    let report = report.filter(|report| !report.trim().is_empty());
    (
        SubAgentState::Failed {
            error: report.clone().unwrap_or_default(),
            error_kind: ErrorKind::TurnLimitExhausted,
        },
        SubAgentOutcome::BudgetExhausted { report },
    )
}

// ============================================================================
// handle_outcome — second pure entry point for executor-produced outcomes
// ============================================================================

/// Entry point 2: Executor outcomes (from background tasks via typed channels).
///
/// This is the second layer of defense. Even with typed channels constraining
/// what CAN arrive, this function rejects outcomes that are invalid for the
/// current state. The executor logs and discards `Err` — state unchanged.
///
/// REQ-BED-001: Pure function — given the same inputs, always the same outputs.
///
/// # Errors
///
/// Returns [`InvalidOutcome`] when the outcome is not valid for the current
/// state; the executor logs and discards it, leaving state unchanged.
pub fn handle_outcome(
    state: &ConvState,
    context: &ConvContext,
    outcome: EffectOutcome,
) -> Result<TransitionResult, InvalidOutcome> {
    let event = match outcome {
        EffectOutcome::Llm(llm) => return handle_llm_outcome(state, context, llm, None),
        EffectOutcome::Tool(tool) => tool_outcome_to_event(tool),
        EffectOutcome::SubAgent { agent_id, outcome } => {
            Event::SubAgentResult { agent_id, outcome }
        }
        EffectOutcome::Persist(persist) => {
            return handle_persist_outcome(state, persist);
        }
        EffectOutcome::RetryTimeout { attempt } => Event::RetryTimeout { attempt },
    };

    transition(state, context, event).map_err(|e| InvalidOutcome {
        reason: e.to_string(),
    })
}

/// [`handle_outcome`] for an LLM outcome, with the failed attempt's timing
/// when the executor observed it.
///
/// # Errors
///
/// Returns [`InvalidOutcome`] when the outcome is not valid for the current
/// state.
pub fn handle_llm_outcome(
    state: &ConvState,
    context: &ConvContext,
    outcome: LlmOutcome,
    observation: Option<LlmFailureObservation>,
) -> Result<TransitionResult, InvalidOutcome> {
    let event = llm_outcome_to_event(outcome.reject_invalid_tool_calls(), state, observation);
    transition(state, context, event).map_err(|e| InvalidOutcome {
        reason: e.to_string(),
    })
}

/// Convert `LlmOutcome` to the equivalent `Event` for delegation to `transition()`.
#[allow(clippy::too_many_lines)] // Pure-data dispatch over a wide LlmOutcome enum
#[must_use]
pub fn llm_outcome_to_event(
    outcome: LlmOutcome,
    state: &ConvState,
    observation: Option<LlmFailureObservation>,
) -> Event {
    let observed_at = phoenix_time::utc_now();
    match outcome {
        LlmOutcome::Response {
            content,
            tool_calls,
            end_turn,
            usage,
            request_id,
            provider_replay: _,
        } => Event::LlmResponse {
            content,
            tool_calls,
            end_turn,
            usage,
            request_id,
        },
        LlmOutcome::RateLimited {
            retry_after: _,
            resets_at,
        } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message: "Rate limited".to_string(),
                error_kind: ErrorKind::RateLimit,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at,
                observation,
            }
        }
        LlmOutcome::UsageLimitReached { details, message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::UsageLimitReached,
                attempt,
                recovery_in_progress: false,
                observed_at,
                // Carry the quota-window reset time through to
                // `ConvState::Error.resets_at` so the auto-clear sweep returns
                // the conversation to Idle once the window passes. Not used for
                // retry — usage-limit is non-retryable and never reaches
                // `Effect::ScheduleRetry`.
                resets_at: details.resets_at,
                observation: None,
            }
        }
        LlmOutcome::ServerError { status, body } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message: format!("Server error {status}: {body}"),
                error_kind: ErrorKind::ServerError,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation,
            }
        }
        LlmOutcome::InvalidResponse { message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::InvalidResponse,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation,
            }
        }
        LlmOutcome::ServerOverloaded {
            message,
            detected_at,
            guidance,
            logical_request_id,
            model_id,
        } => Event::ServerOverloaded {
            message,
            detected_at,
            guidance,
            logical_request_id,
            model_id,
        },
        LlmOutcome::NetworkError { message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::Network,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation,
            }
        }
        LlmOutcome::TimedOut { message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::TimedOut,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation,
            }
        }
        LlmOutcome::TokenBudgetExceeded => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message: "Token budget exceeded".to_string(),
                error_kind: ErrorKind::ContextExhausted,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation: None,
            }
        }
        LlmOutcome::AuthError {
            message,
            recovery_in_progress,
        } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::Auth,
                attempt,
                recovery_in_progress,
                observed_at,
                resets_at: None,
                observation: None,
            }
        }
        LlmOutcome::RequestRejected { message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::InvalidRequest,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation: None,
            }
        }
        LlmOutcome::ContentFiltered { message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::ContentFilter,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation: None,
            }
        }
        LlmOutcome::PromptRejected { message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::PromptRejected,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation: None,
            }
        }
        LlmOutcome::OutputTokensExhausted { message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::OutputTokensExhausted,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation: None,
            }
        }
        LlmOutcome::ConnectivityUnavailable { message } => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message,
                error_kind: ErrorKind::ConnectivityUnavailable,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation: None,
            }
        }
        LlmOutcome::Cancelled => {
            let attempt = current_attempt(state);
            Event::LlmError {
                message: "Request cancelled".to_string(),
                error_kind: ErrorKind::Cancelled,
                attempt,
                recovery_in_progress: false,
                observed_at,
                resets_at: None,
                observation: None,
            }
        }
    }
}

/// Convert `ToolExecOutcome` to the equivalent `Event` for delegation to `transition()`.
fn tool_outcome_to_event(outcome: ToolExecOutcome) -> Event {
    match outcome {
        ToolExecOutcome::Completed(result) => Event::ToolComplete {
            tool_use_id: result.tool_use_id.clone(),
            result,
        },
        ToolExecOutcome::Aborted {
            tool_use_id,
            reason: _,
        } => Event::ToolAborted { tool_use_id },
        ToolExecOutcome::Failed { tool_use_id, error } => Event::ToolComplete {
            tool_use_id: tool_use_id.clone(),
            result: ToolResult::error(tool_use_id, error),
        },
    }
}

/// Handle `PersistOutcome` directly — no Event equivalent exists.
/// Persistence failures are logged but don't change state.
fn handle_persist_outcome(
    state: &ConvState,
    outcome: PersistOutcome,
) -> Result<TransitionResult, InvalidOutcome> {
    match outcome {
        PersistOutcome::Ok => Ok(TransitionResult::new(state.clone())),
        PersistOutcome::Failed { error } => Err(InvalidOutcome {
            reason: format!("Persistence failed: {error}"),
        }),
    }
}

/// Extract the current attempt number from state (for LLM error conversion).
fn current_attempt(state: &ConvState) -> u32 {
    match state {
        ConvState::LlmRequesting { attempt } | ConvState::SeededLlmRequesting { attempt, .. } => {
            *attempt
        }
        ConvState::AwaitingContinuation { request } => request.attempt,
        ConvState::ServerOverloadRetrying { retry } => retry.attempt,
        ConvState::RecoverableContinuationFailure { failure } => failure.request.attempt,
        ConvState::Idle
        | ConvState::ToolExecuting { .. }
        | ConvState::CancellingTool { .. }
        | ConvState::AwaitingSubAgents { .. }
        | ConvState::CancellingSubAgents { .. }
        | ConvState::Completed { .. }
        | ConvState::Failed { .. }
        | ConvState::Error { .. }
        | ConvState::AwaitingRecovery { .. }
        | ConvState::AwaitingTaskApproval { .. }
        | ConvState::AwaitingUserResponse { .. }
        | ConvState::Provisioning { .. }
        | ConvState::CreationFailed { .. }
        | ConvState::CreationCancelled { .. }
        | ConvState::ContextExhausted { .. }
        | ConvState::HandedOff { .. }
        | ConvState::Terminal => 1,
    }
}

// Helper functions

/// Check if context usage has reached the continuation threshold (REQ-BED-019).
///
/// This is the sole trigger for a *completed* response (text-only, or a
/// terminal `submit_result`/`submit_error`/`propose_task`/`ask_user_question`
/// tool call): REQ-BED-019 is independent of the model's output-token
/// budget. A declared output budget is reserved before *dispatch* — see
/// `ConvContext::output_budget` and REQ-LLM-004f in `specs/llm/requirements.md`
/// — not by lowering this post-response threshold, which would otherwise
/// fail a successful response whose own usage is far below it.
fn should_trigger_continuation(usage: &UsageData, context: &ConvContext) -> bool {
    context.context_exhausted_by(usage.context_window_used())
}

/// Handle context exhaustion based on conversation type (REQ-BED-019, REQ-BED-024)
fn handle_context_exhaustion(
    ctx: &ConvContext,
    blocks: Vec<phoenix_core::domain::llm_types::ContentBlock>,
    tool_calls: Vec<ToolCall>,
    usage_data: UsageData,
    request_id: String,
    final_attempt: u32,
    overload_retry: Option<&ServerOverloadRetry>,
) -> TransitionResult {
    use crate::state::SubAgentOutcome;

    match ctx.context_exhaustion_behavior {
        ContextExhaustionBehavior::ThresholdBasedContinuation { .. } => {
            let continuation_attempt =
                overload_retry.map_or(1, |retry| (retry.attempt + 1).min(OVERLOAD_MAX_ATTEMPTS));
            let request = ContinuationSummaryRequest {
                operation_id: request_id.clone(),
                rejected_tool_calls: tool_calls,
                attempt: continuation_attempt,
            };
            let begin_continuation = Effect::begin_continuation(
                request.clone(),
                blocks,
                usage_data,
                ctx.execution_environment.working_dir(),
                request_id,
                final_attempt,
            );
            if overload_retry.is_some_and(|retry| retry.attempt >= OVERLOAD_MAX_ATTEMPTS) {
                return TransitionResult::new(ConvState::RecoverableContinuationFailure {
                    failure: RecoverableContinuationFailure {
                        request,
                        error_kind: ErrorKind::ServerOverloaded,
                        message: "Automatic overload retry attempts exhausted before continuation"
                            .to_string(),
                    },
                })
                .with_effect(begin_continuation)
                .with_effect(Effect::notify_state_change());
            }
            let continuation_state = overload_retry.map_or_else(
                || ConvState::AwaitingContinuation {
                    request: request.clone(),
                },
                |retry| {
                    let mut retry = retry.clone();
                    retry.target = ServerOverloadTarget::Continuation {
                        operation_id: request.operation_id.clone(),
                        rejected_tool_calls: request.rejected_tool_calls.clone(),
                    };
                    retry.attempt = continuation_attempt;
                    ConvState::ServerOverloadRetrying { retry }
                },
            );
            TransitionResult::new(continuation_state)
                .with_effect(begin_continuation)
                .with_effect(Effect::notify_state_change())
                .with_effect(Effect::RequestContinuation { request })
        }
        ContextExhaustionBehavior::IntentionallyUnhandled => {
            // REQ-BED-024: Sub-agent fails immediately
            TransitionResult::new(ConvState::Failed {
                error: "Context window exhausted before result submission".to_string(),
                error_kind: ErrorKind::ContextExhausted,
            })
            .with_effect(Effect::persist_agent_message(
                blocks,
                Some(usage_data),
                ctx.execution_environment.working_dir(),
                request_id,
                final_attempt,
            ))
            .with_effect(Effect::PersistState)
            .with_effect(Effect::NotifyParent {
                outcome: SubAgentOutcome::Failure {
                    error: "Context window exhausted before result submission".to_string(),
                    error_kind: ErrorKind::ContextExhausted,
                },
            })
        }
    }
}

/// Extract concatenated text from content blocks for implicit sub-agent completion.
fn extract_text_from_content(blocks: &[phoenix_core::domain::llm_types::ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            phoenix_core::domain::llm_types::ContentBlock::Text { text } => Some(text.as_str()),
            phoenix_core::domain::llm_types::ContentBlock::Image { .. }
            | phoenix_core::domain::llm_types::ContentBlock::ToolUse { .. }
            | phoenix_core::domain::llm_types::ContentBlock::ToolResult { .. }
            | phoenix_core::domain::llm_types::ContentBlock::ServerToolUse { .. }
            | phoenix_core::domain::llm_types::ContentBlock::ToolSearchToolResult { .. }
            | phoenix_core::domain::llm_types::ContentBlock::WebSearchToolResult { .. }
            | phoenix_core::domain::llm_types::ContentBlock::WebFetchToolResult { .. }
            | phoenix_core::domain::llm_types::ContentBlock::CodeExecutionToolResult { .. }
            | phoenix_core::domain::llm_types::ContentBlock::BashCodeExecutionToolResult {
                ..
            }
            | phoenix_core::domain::llm_types::ContentBlock::TextEditorCodeExecutionToolResult {
                ..
            }
            | phoenix_core::domain::llm_types::ContentBlock::McpToolUse { .. }
            | phoenix_core::domain::llm_types::ContentBlock::McpToolResult { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RetryPolicy {
    kind: AutoRetryPolicy,
}

impl RetryPolicy {
    fn max_attempts(self) -> u32 {
        self.kind
            .max_attempts()
            .expect("retry policy always has an attempt bound")
    }
}

fn retry_policy(
    kind: &ErrorKind,
    observation: Option<&LlmFailureObservation>,
) -> Option<RetryPolicy> {
    let policy = kind.auto_retry_policy_after(observation);
    policy
        .allows_auto_retry()
        .then_some(RetryPolicy { kind: policy })
}

/// Terminal text for an LLM error that ends automatic retry. Kinds without an
/// automatic retry policy keep the provider message verbatim.
fn retry_terminal_message(
    error_kind: &ErrorKind,
    attempt: u32,
    message: &str,
    observation: Option<&LlmFailureObservation>,
) -> String {
    if !error_kind.is_auto_retryable() {
        return message.to_owned();
    }
    let attempts = plural(attempt, "attempt", "attempts");
    let Some(observation) = observation else {
        return format!("Failed after {attempt} {attempts}: {message}");
    };
    let episode = observation.episode;
    let events = plural(
        episode.provider_event_count,
        "provider event",
        "provider events",
    );
    let suffix = if error_kind.is_silent_stall_failure(&observation.attempt) {
        format!(
            " Automatic retry skipped: the last attempt received no provider events for {}, \
             so an identical request is likely to stall again.",
            format_elapsed_ms(observation.attempt.elapsed_ms)
        )
    } else {
        String::new()
    };
    format!(
        "Failed after {attempt} {attempts} ({} elapsed, {} {events}): {message}{suffix}",
        format_elapsed_ms(episode.elapsed_ms),
        episode.provider_event_count,
    )
}

fn plural(count: u32, singular: &'static str, plural: &'static str) -> &'static str {
    if count == 1 {
        singular
    } else {
        plural
    }
}

/// `42s` below a minute, `15m 04s` below an hour, otherwise `1h 02m`.
fn format_elapsed_ms(elapsed_ms: u64) -> String {
    let secs = elapsed_ms / 1_000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3_600, (secs % 3_600) / 60)
    }
}

fn retry_delay(policy: RetryPolicy, attempt: u32, conversation_id: &str) -> Duration {
    match policy.kind {
        AutoRetryPolicy::Generic { .. } => Duration::from_secs(1 << (attempt - 1)),
        AutoRetryPolicy::ServerOverloaded { .. } => {
            let base_ms = 4_000_u64 << (attempt - 2);
            let hash = conversation_id
                .bytes()
                .fold(u64::from(attempt), |acc, byte| {
                    acc.wrapping_mul(1_099_511_628_211)
                        .wrapping_add(u64::from(byte))
                });
            let jitter_percent = 75 + hash % 51;
            Duration::from_millis(base_ms * jitter_percent / 100)
        }
        AutoRetryPolicy::NoAutoRetry => unreachable!("excluded policy cannot schedule a retry"),
    }
}

#[cfg(test)]
fn overload_retry_delays(conversation_id: &str) -> Vec<Duration> {
    let policy = RetryPolicy {
        kind: AutoRetryPolicy::ServerOverloaded {
            max_attempts: MAX_OVERLOAD_ATTEMPTS,
        },
    };
    (2..=MAX_OVERLOAD_ATTEMPTS)
        .map(|attempt| retry_delay(policy, attempt, conversation_id))
        .collect()
}

#[allow(dead_code)] // Conversion utility
#[must_use]
pub fn llm_error_to_db_error(
    kind: phoenix_core::domain::llm_error_kind::LlmErrorKind,
) -> ErrorKind {
    // Explicit match arms — no catch-all. The compiler enforces exhaustiveness.
    match kind {
        phoenix_core::domain::llm_error_kind::LlmErrorKind::Auth => ErrorKind::Auth,
        phoenix_core::domain::llm_error_kind::LlmErrorKind::RateLimit => ErrorKind::RateLimit,
        phoenix_core::domain::llm_error_kind::LlmErrorKind::UsageLimitReached => {
            ErrorKind::UsageLimitReached
        }
        phoenix_core::domain::llm_error_kind::LlmErrorKind::Network => ErrorKind::Network,
        phoenix_core::domain::llm_error_kind::LlmErrorKind::TimedOut => ErrorKind::TimedOut,
        phoenix_core::domain::llm_error_kind::LlmErrorKind::InvalidRequest => {
            ErrorKind::InvalidRequest
        }
        phoenix_core::domain::llm_error_kind::LlmErrorKind::PromptRejected => {
            ErrorKind::PromptRejected
        }
        phoenix_core::domain::llm_error_kind::LlmErrorKind::InvalidResponse => {
            ErrorKind::InvalidResponse
        }
        phoenix_core::domain::llm_error_kind::LlmErrorKind::ServerError => ErrorKind::ServerError,
        phoenix_core::domain::llm_error_kind::LlmErrorKind::ServerOverloaded => {
            ErrorKind::ServerOverloaded
        }
        phoenix_core::domain::llm_error_kind::LlmErrorKind::ContentFilter => {
            ErrorKind::ContentFilter
        }
        phoenix_core::domain::llm_error_kind::LlmErrorKind::ContextWindowExceeded => {
            ErrorKind::ContextExhausted
        }
        phoenix_core::domain::llm_error_kind::LlmErrorKind::OutputTokensExhausted => {
            ErrorKind::OutputTokensExhausted
        }
        phoenix_core::domain::llm_error_kind::LlmErrorKind::ConnectivityUnavailable => {
            ErrorKind::ConnectivityUnavailable
        }
    }
}

// ErrorKind::is_auto_retryable() is now defined in db/schema.rs

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_core::domain::db_schema::ToolOutcome;
    use phoenix_core::domain::llm_types::ContentBlock;
    use std::path::PathBuf;

    fn test_context() -> ConvContext {
        ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        )
    }

    fn pending_self_goal(id: &str) -> ToolRoundResult {
        use phoenix_core::domain::conversation_goal::{
            GoalExecution, GoalReportCall, GoalText, PendingSelfGoal, SelfGoalOperation,
        };
        ToolRoundResult::PendingSelfGoal {
            pending: PendingSelfGoal {
                owner: phoenix_core::domain::product_conversation::ProductConversationId::parse(
                    "test-conv",
                )
                .unwrap(),
                execution: GoalExecution::parse(7, 13).unwrap(),
                generation: 11,
                call: GoalReportCall {
                    transcript_id: GoalText::parse("test-conv").unwrap(),
                    message_id: GoalText::parse("assistant").unwrap(),
                    tool_use_id: GoalText::parse(id).unwrap(),
                },
                operation: SelfGoalOperation::EnableAutoContinuation,
            },
            duration_ms: Some(3),
        }
    }

    // This regression follows one pending result through success, cancellation, and recovery.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn pending_self_goal_is_carried_until_the_whole_round_checkpoint() {
        let ctx = test_context();
        let tool = |id: &str| {
            ToolCall::new(
                id,
                ToolInput::Think(crate::state::ThinkInput {
                    thoughts: "test".into(),
                }),
            )
        };
        let assistant = AssistantMessage::new(
            "assistant".into(),
            vec![
                ContentBlock::tool_use("goal", "enable_auto_continuation", serde_json::json!({})),
                ContentBlock::tool_use("other", "think", serde_json::json!({"thoughts":"test"})),
            ],
            None,
            None,
        );
        let state = ConvState::ToolExecuting {
            current_tool: tool("goal"),
            remaining_tools: vec![tool("other")],
            completed_results: vec![],
            assistant_message: assistant,
            pending_sub_agents: vec![],
        };
        let pending = pending_self_goal("goal");
        let first = transition(
            &state,
            &ctx,
            Event::ToolRoundComplete {
                tool_use_id: "goal".into(),
                result: pending.clone(),
            },
        )
        .unwrap();
        let ConvState::ToolExecuting {
            completed_results, ..
        } = &first.new_state
        else {
            panic!("expected next tool");
        };
        assert_eq!(completed_results, std::slice::from_ref(&pending));
        assert!(!first
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistCheckpoint { .. })));
        let restored: ConvState =
            serde_json::from_str(&serde_json::to_string(&first.new_state).unwrap()).unwrap();
        assert_eq!(restored, first.new_state);
        let cancelling = transition(
            &restored,
            &ctx,
            Event::UserCancel {
                reason: None,
                cause: CancelCause::UserRequested,
            },
        )
        .unwrap();
        let aborted = transition(
            &cancelling.new_state,
            &ctx,
            Event::ToolAborted {
                tool_use_id: "other".into(),
            },
        )
        .unwrap();
        let terminal_round = aborted
            .effects
            .iter()
            .find_map(|effect| {
                let Effect::PersistCheckpoint {
                    data: CheckpointData::ToolRound(round),
                } = effect
                else {
                    return None;
                };
                Some(round)
            })
            .unwrap();
        assert_eq!(terminal_round.results()[0], pending);
        assert_eq!(
            terminal_round.results()[1].finalized().unwrap(),
            &ToolResult::cancelled("other".into(), "Cancelled by user")
        );
        let second = transition(
            &restored,
            &ctx,
            Event::ToolComplete {
                tool_use_id: "other".into(),
                result: ToolResult {
                    tool_use_id: "other".into(),
                    outcome: ToolOutcome::TrustedInstructions {
                        output: "trusted".into(),
                    },
                    duration_ms: None,
                },
            },
        )
        .unwrap();
        let round = second
            .effects
            .iter()
            .find_map(|effect| {
                let Effect::PersistCheckpoint {
                    data: CheckpointData::ToolRound(round),
                } = effect
                else {
                    return None;
                };
                Some(round)
            })
            .unwrap();
        assert_eq!(round.results()[0], pending);
        assert!(round.results()[1].finalized().is_some());
        assert!(matches!(second.new_state, ConvState::LlmRequesting { .. }));
    }

    #[test]
    fn pending_self_goal_cannot_cross_invocation_or_subagent_boundary() {
        let pending = pending_self_goal("goal");
        assert!(SubAgentEvent::try_from(Event::ToolRoundComplete {
            tool_use_id: "goal".into(),
            result: pending.clone()
        })
        .is_err());
        assert!(transition(
            &ConvState::Idle,
            &test_context(),
            Event::ToolRoundComplete {
                tool_use_id: "different".into(),
                result: pending
            }
        )
        .is_err());
    }

    #[test]
    fn malformed_response_identities_fail_before_parent_and_terminal_interceptions() {
        use crate::state::{ProposeTaskInput, SubmitResultInput};
        let cases = [
            (
                false,
                ToolInput::ProposeTask(ProposeTaskInput {
                    task_file: "tasks/example.md".into(),
                }),
            ),
            (false, make_ask_user_question_tool_call("call").input),
            (
                true,
                ToolInput::SubmitResult(SubmitResultInput {
                    result: "must not be accepted".into(),
                }),
            ),
        ];
        for (is_sub_agent, input) in cases {
            for fault in ["duplicate", "unknown", "content_only", "schedule_only"] {
                let mut ctx = test_context();
                ctx.is_sub_agent = is_sub_agent;
                let call = ToolCall::new("call", input.clone());
                let mut content = vec![ContentBlock::tool_use(
                    "call",
                    call.name(),
                    serde_json::json!({}),
                )];
                let mut tool_calls = vec![call.clone()];
                match fault {
                    "duplicate" => {
                        content.push(content[0].clone());
                        tool_calls.push(call);
                    }
                    "unknown" => tool_calls[0].id = "unknown".into(),
                    "content_only" => tool_calls.clear(),
                    "schedule_only" => content.clear(),
                    _ => unreachable!(),
                }
                let outcome = || {
                    EffectOutcome::Llm(LlmOutcome::Response {
                        content: content.clone(),
                        tool_calls: tool_calls.clone(),
                        provider_replay: None,
                        end_turn: false,
                        usage: UsageData::default(),
                        request_id: "malformed".into(),
                    })
                };
                let retry =
                    handle_outcome(&ConvState::LlmRequesting { attempt: 1 }, &ctx, outcome())
                        .unwrap();
                assert!(matches!(
                    retry.new_state,
                    ConvState::LlmRequesting { attempt: 2 }
                ));
                assert!(retry
                    .effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::ScheduleRetry { .. })));
                let terminal = handle_outcome(
                    &ConvState::LlmRequesting {
                        attempt: GENERIC_MAX_ATTEMPTS,
                    },
                    &ctx,
                    outcome(),
                )
                .unwrap();
                assert!(matches!(
                    terminal.new_state,
                    ConvState::Error {
                        error_kind: ErrorKind::InvalidResponse,
                        ..
                    } | ConvState::Failed {
                        error_kind: ErrorKind::InvalidResponse,
                        ..
                    }
                ));
                assert!(terminal.effects.iter().all(|effect| !matches!(
                    effect,
                    Effect::ExecuteTool { .. }
                        | Effect::PersistCheckpoint { .. }
                        | Effect::BroadcastAssistantMessage { .. }
                        | Effect::RequestLlm
                )));
            }
        }
    }

    fn assert_child_rejection_without_directory(tool_calls: &[ToolCall], expected: &str) {
        let ctx = ConvContext::sub_agent_with_environment(
            "research-child",
            crate::state::ConversationExecutionEnvironment::NoFilesystem,
            "test-model",
            200_000,
            16_384,
            "coordinator",
            Some("anthropic".into()),
        );
        let content = tool_calls
            .iter()
            .map(|call| ContentBlock::tool_use(&call.id, call.name(), call.input.to_value()))
            .collect();
        let result = handle_outcome(
            &ConvState::LlmRequesting { attempt: 1 },
            &ctx,
            EffectOutcome::Llm(LlmOutcome::Response {
                content,
                tool_calls: tool_calls.to_vec(),
                provider_replay: None,
                end_turn: false,
                usage: UsageData::default(),
                request_id: "rejected-child-response".into(),
            }),
        )
        .unwrap();
        assert_eq!(result.new_state, ConvState::LlmRequesting { attempt: 1 });
        assert!(result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::RequestLlm)));
        assert!(result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistState)));
        assert!(!result.effects.iter().any(|effect| matches!(
            effect,
            Effect::ExecuteTool { .. } | Effect::NotifyParent { .. }
        )));
        let round = result
            .effects
            .iter()
            .find_map(|effect| {
                if let Effect::PersistCheckpoint {
                    data: CheckpointData::ToolRound(round),
                } = effect
                {
                    Some(round)
                } else {
                    None
                }
            })
            .expect("rejected round must retain its assistant calls and error results");
        assert!(round.assistant_message().display_data.is_none());
        assert_eq!(round.results().len(), tool_calls.len());
        for (error, call) in round.results().iter().zip(tool_calls) {
            let error = error
                .finalized()
                .expect("rejected tool result is finalized");
            assert_eq!(error.tool_use_id, call.id);
            assert!(error.is_error());
            assert!(error.output().contains(expected), "{}", error.output());
        }
    }

    #[test]
    fn coordinator_child_rejects_mixed_terminal_tools_without_directory() {
        for (name, input) in [
            ("submit_result", serde_json::json!({"result":"premature"})),
            ("submit_error", serde_json::json!({"error":"premature"})),
        ] {
            assert_child_rejection_without_directory(
                &[
                    ToolCall::new("terminal", ToolInput::from_name_and_value(name, input)),
                    ToolCall::new(
                        "think",
                        ToolInput::Think(crate::state::ThinkInput {
                            thoughts: "still reasoning".into(),
                        }),
                    ),
                ],
                "must be the only tool",
            );
        }
    }

    #[test]
    fn coordinator_child_rejects_task_proposal_without_directory() {
        assert_child_rejection_without_directory(
            &[ToolCall::new(
                "proposal",
                ToolInput::ProposeTask(crate::state::ProposeTaskInput {
                    task_file: "tasks/example.md".into(),
                }),
            )],
            "propose_task is not available to sub-agents",
        );
    }

    #[test]
    fn mismatched_completion_result_becomes_error_for_the_expected_invocation() {
        let state = ConvState::ToolExecuting {
            current_tool: ToolCall::new(
                "expected",
                ToolInput::Think(crate::state::ThinkInput {
                    thoughts: "reason".into(),
                }),
            ),
            remaining_tools: vec![],
            completed_results: vec![],
            pending_sub_agents: vec![],
            assistant_message: AssistantMessage::new(
                "round".into(),
                vec![ContentBlock::tool_use(
                    "expected",
                    "think",
                    serde_json::json!({}),
                )],
                None,
                None,
            ),
        };
        let result = transition(
            &state,
            &test_context(),
            Event::ToolComplete {
                tool_use_id: "expected".into(),
                result: ToolResult::success("wrong".into(), "unowned output".into()),
            },
        )
        .unwrap();
        let round = result
            .effects
            .iter()
            .find_map(|effect| {
                if let Effect::PersistCheckpoint {
                    data: CheckpointData::ToolRound(round),
                } = effect
                {
                    Some(round)
                } else {
                    None
                }
            })
            .unwrap();
        let error = round.results()[0]
            .finalized()
            .expect("mismatched completion is finalized as an error");
        assert_eq!(error.tool_use_id, "expected");
        assert!(error.is_error());
        assert!(error.output().contains("different invocation"));
        assert!(!error.output().contains("unowned"));
        assert!(matches!(result.new_state, ConvState::LlmRequesting { .. }));
    }

    #[test]
    fn overload_admission_distinguishes_ordinary_and_continuation_targets() {
        let now = phoenix_time::utc_now();
        let retry = |target| ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target,
                phase: ServerOverloadPhase::InFlight,
                attempt: 2,
                started_at: now,
                deadline_at: now + chrono::Duration::seconds(120),
                logical_request_id: "admission-request".into(),
                model_id: "test-model".into(),
            },
        };
        let event = Event::UserMessage {
            text: "follow up".into(),
            llm_text: None,
            images: vec![],
            files: vec![],
            message_id: "admission-message".into(),
            user_agent: None,
            skill_invocation: None,
        };
        let ordinary = retry(ServerOverloadTarget::Ordinary);
        assert!(matches!(
            check_user_message_acceptable(&ordinary),
            Err(TransitionError::AgentBusy)
        ));

        let continuation = retry(ServerOverloadTarget::Continuation {
            operation_id: "summary-op".into(),
            rejected_tool_calls: vec![],
        });
        assert!(matches!(
            check_user_message_acceptable(&continuation),
            Err(TransitionError::ContextExhausted)
        ));
        assert!(matches!(
            transition(&continuation, &test_context(), event),
            Err(TransitionError::ContextExhausted)
        ));
    }

    fn test_tool_call(id: &str) -> ToolCall {
        ToolCall::new(
            id,
            ToolInput::Think(crate::state::ThinkInput {
                thoughts: "inspect".to_string(),
            }),
        )
    }

    fn overload_event(at: chrono::DateTime<chrono::Utc>) -> Event {
        Event::ServerOverloaded {
            message: "capacity".to_string(),
            detected_at: at,
            guidance: None,

            logical_request_id: "logical-request".to_string(),
            model_id: "test-model".to_string(),
        }
    }

    #[test]
    fn overload_delay_is_deterministic_and_guidance_is_a_floor() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let first = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            overload_event(at),
        )
        .unwrap();
        let second = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            overload_event(at),
        )
        .unwrap();
        assert_eq!(first.new_state, second.new_state);
        let Event::ServerOverloaded {
            message,
            detected_at,
            ..
        } = overload_event(at)
        else {
            unreachable!()
        };
        let guided = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::ServerOverloaded {
                message,
                detected_at,
                guidance: Some(OverloadRetryGuidance::WithinLimit(Duration::from_secs(20))),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        )
        .unwrap();
        assert!(
            matches!(guided.effects.as_slice(), [Effect::PersistState, Effect::ScheduleRetry { delay, attempt: 2, max_attempts: 5, .. }, Effect::NotifyStateChange] if *delay == Duration::from_secs(20))
        );
    }

    #[test]
    fn overload_incident_persists_request_and_resolved_model_identity() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let scheduled = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::ServerOverloaded {
                message: "capacity".to_string(),
                detected_at: at,
                guidance: None,
                logical_request_id: "request-a".to_string(),
                model_id: "resolved-model-a".to_string(),
            },
        )
        .unwrap();
        let ConvState::ServerOverloadRetrying { retry } = &scheduled.new_state else {
            panic!("overload must persist its incident")
        };
        assert_eq!(retry.logical_request_id, "request-a");
        assert_eq!(retry.model_id, "resolved-model-a");

        let restored: ConvState =
            serde_json::from_str(&serde_json::to_string(&scheduled.new_state).unwrap()).unwrap();
        assert_eq!(restored, scheduled.new_state);
        assert_eq!(
            overload_retry_delay(2, "request-a"),
            overload_retry_delay(2, "request-a")
        );
        assert_ne!(
            overload_retry_delay(2, "request-a"),
            overload_retry_delay(2, "request-b")
        );
    }

    #[test]
    fn initial_overload_stop_preserves_provider_duration_and_distinguishes_exhaustion() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let duration = Duration::from_secs(47);
        let provider_stop = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::ServerOverloaded {
                message: "capacity".to_string(),
                detected_at: at,
                guidance: Some(OverloadRetryGuidance::ExceedsLimit(duration)),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(
            provider_stop.new_state,
            ConvState::Error { message, error_kind: ErrorKind::ServerOverloaded, .. }
                if message.contains("47s")
                    && message.contains("Retry-After")
                    && !message.contains("attempts exhausted")
        ));

        let retrying = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Ordinary,
                phase: ServerOverloadPhase::InFlight,
                attempt: OVERLOAD_MAX_ATTEMPTS,
                started_at: at,
                deadline_at: at + chrono::Duration::seconds(120),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };
        let exhausted = transition(
            &retrying,
            &test_context(),
            overload_event(at + chrono::Duration::seconds(1)),
        )
        .unwrap();
        assert!(matches!(
            exhausted.new_state,
            ConvState::Error { message, error_kind: ErrorKind::ServerOverloaded, .. }
                if message.contains("attempts exhausted") && !message.contains("Retry-After")
        ));
    }

    #[test]
    #[allow(clippy::wildcard_enum_match_arm)]
    fn overload_deadline_expiry_is_not_provider_guidance() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        for target in [
            ServerOverloadTarget::Ordinary,
            ServerOverloadTarget::Continuation {
                operation_id: "deadline-op".to_string(),
                rejected_tool_calls: vec![],
            },
        ] {
            let state = ConvState::ServerOverloadRetrying {
                retry: ServerOverloadRetry {
                    target,
                    phase: ServerOverloadPhase::Waiting { retry_at: at },
                    attempt: 3,
                    started_at: at - chrono::Duration::seconds(120),
                    deadline_at: at,

                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            };
            let result =
                transition(&state, &test_context(), Event::OverloadRetryDeadlineExpired).unwrap();
            let message = match result.new_state {
                ConvState::Error { message, .. } => message,
                ConvState::RecoverableContinuationFailure { failure } => failure.message,
                other => panic!("unexpected deadline terminal state: {other:?}"),
            };
            assert!(message.contains("deadline elapsed"));
            assert!(!message.contains("Retry-After"));
        }
    }

    #[test]
    fn overload_retry_waits_dispatches_and_exhausts_ordinary() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let scheduled = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            overload_event(at),
        )
        .unwrap();
        let ConvState::ServerOverloadRetrying { retry } = &scheduled.new_state else {
            panic!("expected overload retry")
        };
        assert_eq!(retry.attempt, 2);
        let dispatched = transition(
            &scheduled.new_state,
            &test_context(),
            Event::RetryTimeout { attempt: 2 },
        )
        .unwrap();
        assert!(matches!(
            dispatched.new_state,
            ConvState::ServerOverloadRetrying {
                retry: ServerOverloadRetry {
                    phase: ServerOverloadPhase::InFlight,
                    ..
                }
            }
        ));
        assert!(matches!(
            dispatched.effects.as_slice(),
            [
                Effect::PersistState,
                Effect::NotifyStateChange,
                Effect::RequestLlm
            ]
        ));
        let mut state = dispatched.new_state;
        for attempt in 3..=5 {
            let next = transition(
                &state,
                &test_context(),
                overload_event(at + chrono::Duration::seconds(i64::from(attempt))),
            )
            .unwrap();
            assert!(
                matches!(&next.new_state, ConvState::ServerOverloadRetrying { retry } if retry.attempt == attempt)
            );
            state = transition(
                &next.new_state,
                &test_context(),
                Event::RetryTimeout { attempt },
            )
            .unwrap()
            .new_state;
        }
        let exhausted = transition(
            &state,
            &test_context(),
            overload_event(at + chrono::Duration::seconds(10)),
        )
        .unwrap();
        assert!(matches!(
            exhausted.new_state,
            ConvState::Error {
                error_kind: ErrorKind::ServerOverloaded,
                ..
            }
        ));
    }

    #[test]
    fn overload_success_uses_parent_and_sub_agent_response_policies() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let retrying = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Ordinary,
                phase: ServerOverloadPhase::InFlight,
                attempt: 2,
                started_at: at,
                deadline_at: at + chrono::Duration::seconds(120),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };
        let response = || Event::LlmResponse {
            content: vec![phoenix_core::domain::llm_types::ContentBlock::text("done")],
            tool_calls: vec![],
            end_turn: true,
            usage: phoenix_core::domain::llm_types::Usage {
                input_tokens: 10,
                output_tokens: 1,
                reasoning_tokens: None,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
            request_id: "retry-success".to_string(),
        };

        let parent = transition(&retrying, &test_context(), response()).unwrap();
        assert!(matches!(parent.new_state, ConvState::Idle));
        assert!(parent
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistMessage { .. })));

        let sub_agent = transition(&retrying, &sub_agent_context(), response()).unwrap();
        assert!(
            matches!(sub_agent.new_state, ConvState::Completed { ref result } if result == "done")
        );
        assert!(sub_agent.effects.iter().any(|effect| matches!(effect,
            Effect::NotifyParent { outcome: SubAgentOutcome::ImplicitCompletion { result } } if result == "done"
        )));
    }

    #[test]
    fn overload_success_crossing_context_threshold_keeps_incident_for_continuation() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let original = ServerOverloadRetry {
            target: ServerOverloadTarget::Ordinary,
            phase: ServerOverloadPhase::InFlight,
            attempt: 2,
            started_at: at,
            deadline_at: at + chrono::Duration::seconds(120),

            logical_request_id: "logical-request".to_string(),
            model_id: "test-model".to_string(),
        };
        let result = transition(
            &ConvState::ServerOverloadRetrying {
                retry: original.clone(),
            },
            &test_context(),
            Event::LlmResponse {
                content: vec![
                    ContentBlock::text("near limit"),
                    ContentBlock::tool_use("rejected", "think", serde_json::json!({})),
                ],
                tool_calls: vec![test_tool_call("rejected")],
                end_turn: true,
                usage: phoenix_core::domain::llm_types::Usage {
                    input_tokens: 190_000,
                    output_tokens: 1,
                    reasoning_tokens: None,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
                request_id: "overload-continuation".to_string(),
            },
        )
        .unwrap();

        let ConvState::ServerOverloadRetrying { retry } = &result.new_state else {
            panic!("continuation must remain in the overload incident")
        };
        assert_eq!(retry.attempt, original.attempt + 1);
        assert_eq!(retry.started_at, original.started_at);
        assert_eq!(retry.deadline_at, original.deadline_at);
        assert_eq!(retry.phase, ServerOverloadPhase::InFlight);
        assert!(matches!(
            &retry.target,
            ServerOverloadTarget::Continuation {
                operation_id,
                rejected_tool_calls,
            } if operation_id == "overload-continuation" && rejected_tool_calls.len() == 1
        ));
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::RequestContinuation { request }
                if request.operation_id == "overload-continuation" && request.attempt == 3
        )));
    }

    #[test]
    fn overload_continuation_opening_at_attempt_cap_does_not_dispatch() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let result = transition(
            &ConvState::ServerOverloadRetrying {
                retry: ServerOverloadRetry {
                    target: ServerOverloadTarget::Ordinary,
                    phase: ServerOverloadPhase::InFlight,
                    attempt: OVERLOAD_MAX_ATTEMPTS,
                    started_at: at,
                    deadline_at: at + chrono::Duration::seconds(120),

                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            },
            &test_context(),
            Event::LlmResponse {
                content: vec![phoenix_core::domain::llm_types::ContentBlock::text(
                    "near limit",
                )],
                tool_calls: vec![],
                end_turn: true,
                usage: phoenix_core::domain::llm_types::Usage {
                    input_tokens: 190_000,
                    output_tokens: 1,
                    reasoning_tokens: None,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
                request_id: "capped-overload-continuation".to_string(),
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::RecoverableContinuationFailure { failure }
                if failure.request.operation_id == "capped-overload-continuation"
                    && failure.request.attempt == OVERLOAD_MAX_ATTEMPTS
                    && failure.error_kind == ErrorKind::ServerOverloaded
        ));
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::BeginContinuation { request, .. }
                if request.operation_id == "capped-overload-continuation"
                    && request.attempt == OVERLOAD_MAX_ATTEMPTS
        )));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::RequestContinuation { .. })));
    }

    #[test]
    #[allow(clippy::wildcard_enum_match_arm)]
    fn mixed_transient_failure_stays_in_original_overload_incident() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let observed_at = at + chrono::Duration::seconds(37);
        for target in [
            ServerOverloadTarget::Ordinary,
            ServerOverloadTarget::Continuation {
                operation_id: "mixed-op".to_string(),
                rejected_tool_calls: vec![],
            },
        ] {
            let state = ConvState::ServerOverloadRetrying {
                retry: ServerOverloadRetry {
                    target: target.clone(),
                    phase: ServerOverloadPhase::InFlight,
                    attempt: 3,
                    started_at: at,
                    deadline_at: at + chrono::Duration::seconds(120),

                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            };
            let event = match target {
                ServerOverloadTarget::Ordinary => Event::LlmError {
                    message: "connection reset".to_string(),
                    error_kind: ErrorKind::Network,
                    attempt: 3,
                    recovery_in_progress: false,
                    observed_at,
                    resets_at: None,
                    observation: None,
                },
                ServerOverloadTarget::Continuation { operation_id, .. } => {
                    Event::ContinuationError {
                        operation_id,
                        message: "upstream 500".to_string(),
                        error_kind: ErrorKind::ServerError,
                        observed_at,
                        resets_at: None,
                    }
                }
            };
            let result = transition(&state, &test_context(), event).unwrap();
            let ConvState::ServerOverloadRetrying { retry } = &result.new_state else {
                panic!("mixed transient must remain in overload incident")
            };
            assert_eq!(retry.started_at, at);
            assert_eq!(retry.deadline_at, at + chrono::Duration::seconds(120));
            assert_eq!(retry.attempt, 4);
            let ServerOverloadPhase::Waiting { retry_at } = &retry.phase else {
                panic!("mixed transient must wait before redispatch")
            };
            let delay = result
                .effects
                .iter()
                .find_map(|effect| match effect {
                    Effect::ScheduleRetry {
                        delay,
                        attempt: 4,
                        max_attempts: 5,
                        reason: LlmAttemptReason::ServerOverloaded,
                        ..
                    } => Some(*delay),
                    _ => None,
                })
                .expect("mixed transient schedules the next overload attempt");
            assert_eq!(
                *retry_at,
                observed_at + chrono::Duration::from_std(delay).unwrap()
            );
            let restored: ConvState =
                serde_json::from_str(&serde_json::to_string(&result.new_state).unwrap()).unwrap();
            assert_eq!(restored, result.new_state);
        }
    }

    #[test]
    #[allow(clippy::wildcard_enum_match_arm)]
    fn mixed_transient_exhaustion_terminalizes_the_overload_incident() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        for target in [
            ServerOverloadTarget::Ordinary,
            ServerOverloadTarget::Continuation {
                operation_id: "mixed-exhausted-op".to_string(),
                rejected_tool_calls: vec![],
            },
        ] {
            let state = ConvState::ServerOverloadRetrying {
                retry: ServerOverloadRetry {
                    target: target.clone(),
                    phase: ServerOverloadPhase::InFlight,
                    attempt: OVERLOAD_MAX_ATTEMPTS,
                    started_at: at,
                    deadline_at: at + chrono::Duration::seconds(120),

                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            };
            let event = match target {
                ServerOverloadTarget::Ordinary => Event::LlmError {
                    message: "connection reset".to_string(),
                    error_kind: ErrorKind::Network,
                    attempt: OVERLOAD_MAX_ATTEMPTS,
                    recovery_in_progress: false,
                    observed_at: at + chrono::Duration::seconds(1),
                    resets_at: None,
                    observation: None,
                },
                ServerOverloadTarget::Continuation { operation_id, .. } => {
                    Event::ContinuationError {
                        operation_id,
                        message: "upstream 500".to_string(),
                        error_kind: ErrorKind::ServerError,
                        observed_at: at + chrono::Duration::seconds(1),
                        resets_at: None,
                    }
                }
            };

            let result = transition(&state, &test_context(), event).unwrap();
            match result.new_state {
                ConvState::Error {
                    message,
                    error_kind: ErrorKind::ServerOverloaded,
                    ..
                } => {
                    assert!(message.contains("connection reset"));
                    assert!(message.contains("attempts exhausted"));
                }
                ConvState::RecoverableContinuationFailure { failure } => {
                    assert_eq!(failure.error_kind, ErrorKind::ServerOverloaded);
                    assert!(failure.message.contains("upstream 500"));
                    assert!(failure.message.contains("attempts exhausted"));
                }
                other => panic!("unexpected mixed-failure terminal state: {other:?}"),
            }
        }
    }

    #[test]
    fn sub_agent_mixed_transient_exhaustion_notifies_parent() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let result = transition(
            &ConvState::ServerOverloadRetrying {
                retry: ServerOverloadRetry {
                    target: ServerOverloadTarget::Ordinary,
                    phase: ServerOverloadPhase::InFlight,
                    attempt: OVERLOAD_MAX_ATTEMPTS,
                    started_at: at,
                    deadline_at: at + chrono::Duration::seconds(120),

                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            },
            &sub_agent_context(),
            Event::LlmError {
                message: "connection reset".to_string(),
                error_kind: ErrorKind::Network,
                attempt: OVERLOAD_MAX_ATTEMPTS,
                recovery_in_progress: false,
                observed_at: at + chrono::Duration::seconds(1),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            &result.new_state,
            ConvState::Failed {
                error,
                error_kind: ErrorKind::ServerOverloaded,
            } if error == "connection reset Automatic overload retry attempts exhausted."
        ));
        assert!(matches!(
            result.effects.as_slice(),
            [
                Effect::PersistState,
                Effect::NotifyParent {
                    outcome: SubAgentOutcome::Failure {
                        error,
                        error_kind: ErrorKind::ServerOverloaded,
                    },
                },
            ] if error == "connection reset Automatic overload retry attempts exhausted."
        ));
    }

    #[test]
    #[allow(clippy::wildcard_enum_match_arm)]
    fn continuation_overload_in_flight_failures_preserve_resume_target() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let rejected_tool_calls = vec![test_tool_call("rejected")];
        let state = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Continuation {
                    operation_id: "continuation-auth".to_string(),
                    rejected_tool_calls: rejected_tool_calls.clone(),
                },
                phase: ServerOverloadPhase::InFlight,
                attempt: 3,
                started_at: at,
                deadline_at: at + chrono::Duration::seconds(120),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };

        let recovered = transition(
            &state,
            &test_context(),
            Event::LlmError {
                message: "refreshing credentials".to_string(),
                error_kind: ErrorKind::Auth,
                attempt: 3,
                recovery_in_progress: true,
                observed_at: at + chrono::Duration::seconds(9),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();
        let ConvState::AwaitingRecovery {
            resume: RecoveryResumeTarget::ServerOverloadRetry { retry },
            ..
        } = &recovered.new_state
        else {
            panic!("overload credential recovery must retain its incident")
        };
        assert_eq!(
            retry,
            match &state {
                ConvState::ServerOverloadRetrying { retry } => retry,
                _ => unreachable!(),
            }
        );
        let restored: ConvState =
            serde_json::from_str(&serde_json::to_string(&recovered.new_state).unwrap()).unwrap();
        assert_eq!(restored, recovered.new_state);
        let resumed = transition(
            &restored,
            &test_context(),
            Event::CredentialBecameAvailable {
                observed_at: at + chrono::Duration::seconds(10),
            },
        )
        .unwrap();
        assert!(matches!(
            &resumed.new_state,
            ConvState::ServerOverloadRetrying { retry }
                if retry.attempt == 4 && retry.phase == ServerOverloadPhase::InFlight
        ));
        assert!(resumed.effects.iter().any(|effect| matches!(
            effect,
            Effect::RequestContinuation { request }
                if request.operation_id == "continuation-auth"
                    && request.attempt == 4
                    && request.rejected_tool_calls == rejected_tool_calls
        )));

        let failed = transition(
            &state,
            &test_context(),
            Event::ContinuationError {
                operation_id: "continuation-auth".to_string(),
                message: "rejected".to_string(),
                error_kind: ErrorKind::InvalidRequest,
                observed_at: at + chrono::Duration::seconds(10),
                resets_at: None,
            },
        )
        .unwrap();
        assert!(matches!(
            failed.new_state,
            ConvState::RecoverableContinuationFailure { failure }
                if failure.request.operation_id == "continuation-auth"
                    && failure.request.attempt == 3
                    && failure.request.rejected_tool_calls == rejected_tool_calls
        ));
    }

    #[test]
    fn overload_credential_recovery_enforces_attempt_cap() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let state = ConvState::AwaitingRecovery {
            message: "refreshing credentials".to_string(),
            error_kind: ErrorKind::Auth,
            recovery_kind: RecoveryKind::Credential,
            resume: RecoveryResumeTarget::ServerOverloadRetry {
                retry: ServerOverloadRetry {
                    target: ServerOverloadTarget::Ordinary,
                    phase: ServerOverloadPhase::InFlight,
                    attempt: OVERLOAD_MAX_ATTEMPTS,
                    started_at: at,
                    deadline_at: at + chrono::Duration::seconds(120),
                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            },
        };

        let result = transition(
            &state,
            &test_context(),
            Event::CredentialBecameAvailable {
                observed_at: at + chrono::Duration::seconds(10),
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::Error {
                error_kind: ErrorKind::ServerOverloaded,
                ..
            }
        ));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::RequestLlm)));
    }

    #[test]
    fn overload_credential_recovery_enforces_deadline_on_success() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let operation_id = "credential-deadline".to_string();
        let state = ConvState::AwaitingRecovery {
            message: "refreshing credentials".to_string(),
            error_kind: ErrorKind::Auth,
            recovery_kind: RecoveryKind::Credential,
            resume: RecoveryResumeTarget::ServerOverloadRetry {
                retry: ServerOverloadRetry {
                    target: ServerOverloadTarget::Continuation {
                        operation_id: operation_id.clone(),
                        rejected_tool_calls: vec![],
                    },
                    phase: ServerOverloadPhase::InFlight,
                    attempt: 2,
                    started_at: at,
                    deadline_at: at + chrono::Duration::seconds(120),
                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            },
        };

        let result = transition(
            &state,
            &test_context(),
            Event::CredentialBecameAvailable {
                observed_at: at + chrono::Duration::seconds(120),
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::RecoverableContinuationFailure { failure }
                if failure.request.operation_id == operation_id
                    && failure.error_kind == ErrorKind::ServerOverloaded
        ));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::RequestContinuation { .. })));
    }

    #[test]
    fn overload_deadline_expires_while_credential_helper_is_running() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let state = ConvState::AwaitingRecovery {
            message: "refreshing credentials".to_string(),
            error_kind: ErrorKind::Auth,
            recovery_kind: RecoveryKind::Credential,
            resume: RecoveryResumeTarget::ServerOverloadRetry {
                retry: ServerOverloadRetry {
                    target: ServerOverloadTarget::Ordinary,
                    phase: ServerOverloadPhase::InFlight,
                    attempt: 2,
                    started_at: at,
                    deadline_at: at + chrono::Duration::seconds(120),
                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            },
        };
        let restored: ConvState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();

        let result = transition(
            &restored,
            &test_context(),
            Event::OverloadRetryDeadlineExpired,
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::Error {
                error_kind: ErrorKind::ServerOverloaded,
                ref message,
                ..
            } if message.contains("deadline elapsed")
        ));
        assert!(result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistState)));
        assert!(result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::NotifyStateChange)));
    }

    #[test]
    fn sub_agent_initial_overload_terminal_notifies_parent() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &sub_agent_context(),
            Event::ServerOverloaded {
                message: "capacity".to_string(),
                detected_at: at,
                guidance: Some(OverloadRetryGuidance::ExceedsLimit(Duration::from_secs(31))),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(
            &result.new_state,
            ConvState::Failed { error, error_kind: ErrorKind::ServerOverloaded }
                if error == "capacity Retry-After was 31s, beyond the automatic retry limit."
        ));
        assert!(matches!(
            result.effects.as_slice(),
            [
                Effect::PersistState,
                Effect::NotifyParent {
                    outcome: SubAgentOutcome::Failure {
                        error,
                        error_kind: ErrorKind::ServerOverloaded,
                    }
                }
            ] if error == "capacity Retry-After was 31s, beyond the automatic retry limit."
        ));
    }

    #[test]
    fn sub_agent_overload_exhaustion_and_later_terminal_error_notify_parent() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let retrying = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Ordinary,
                phase: ServerOverloadPhase::InFlight,
                attempt: 5,
                started_at: at,
                deadline_at: at + chrono::Duration::seconds(120),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };

        for (event, expected_kind, expected_message) in [
            (
                overload_event(at + chrono::Duration::seconds(1)),
                ErrorKind::ServerOverloaded,
                "capacity Automatic overload retry attempts exhausted.",
            ),
            (
                Event::LlmError {
                    message: "request rejected".to_string(),
                    error_kind: ErrorKind::InvalidRequest,
                    attempt: 5,
                    recovery_in_progress: false,
                    observed_at: phoenix_time::utc_now(),
                    resets_at: None,
                    observation: None,
                },
                ErrorKind::InvalidRequest,
                "request rejected",
            ),
        ] {
            let result = transition(&retrying, &sub_agent_context(), event).unwrap();
            assert!(matches!(
                &result.new_state,
                ConvState::Failed { error, error_kind }
                    if error == expected_message && error_kind == &expected_kind
            ));
            assert!(matches!(
                result.effects.as_slice(),
                [
                    Effect::PersistState,
                    Effect::NotifyParent {
                        outcome: SubAgentOutcome::Failure { error, error_kind }
                    }
                ] if error == expected_message && error_kind == &expected_kind
            ));
        }
    }

    #[test]
    fn expired_continuation_overload_preserves_wrapper_identity_and_absorbs_late_results() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let operation_id = "stable-continuation-operation".to_string();
        let retrying = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Continuation {
                    operation_id: operation_id.clone(),
                    rejected_tool_calls: vec![],
                },
                phase: ServerOverloadPhase::Waiting { retry_at: at },
                attempt: 4,
                started_at: at - chrono::Duration::seconds(120),
                deadline_at: at,

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };
        let expired = transition(
            &retrying,
            &test_context(),
            Event::ContinuationServerOverloaded {
                operation_id: operation_id.clone(),
                message: "continuation overload deadline elapsed".to_string(),
                detected_at: at,
                guidance: Some(OverloadRetryGuidance::ExceedsLimit(Duration::from_secs(31))),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        )
        .unwrap();
        let ConvState::RecoverableContinuationFailure { failure } = &expired.new_state else {
            panic!("expiry must become a recoverable continuation failure")
        };
        assert_eq!(failure.request.operation_id, operation_id);
        assert_eq!(failure.request.attempt, 4);
        assert!(matches!(
            expired.effects.as_slice(),
            [Effect::PersistState, Effect::NotifyStateChange]
        ));

        for late in [
            Event::ContinuationServerOverloaded {
                operation_id: operation_id.clone(),
                message: "duplicate expiry".to_string(),
                detected_at: at + chrono::Duration::seconds(1),
                guidance: Some(OverloadRetryGuidance::ExceedsLimit(Duration::from_secs(31))),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
            Event::ContinuationResponse {
                operation_id: operation_id.clone(),
                summary: "late summary".to_string(),
            },
        ] {
            let absorbed = transition(&expired.new_state, &test_context(), late).unwrap();
            assert_eq!(absorbed.new_state, expired.new_state);
            assert!(absorbed.effects.is_empty());
        }
    }

    #[test]
    fn continuation_overload_rejects_stale_operation_outcomes() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let state = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Continuation {
                    operation_id: "current-op".to_string(),
                    rejected_tool_calls: vec![],
                },
                phase: ServerOverloadPhase::InFlight,
                attempt: 2,
                started_at: at,
                deadline_at: at + chrono::Duration::seconds(120),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };
        for stale in [
            Event::ContinuationServerOverloaded {
                operation_id: "stale-op".to_string(),
                message: "capacity".to_string(),
                detected_at: at,
                guidance: None,

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
            Event::ContinuationResponse {
                operation_id: "stale-op".to_string(),
                summary: "stale".to_string(),
            },
            Event::ContinuationError {
                operation_id: "stale-op".to_string(),
                message: "network".to_string(),
                error_kind: ErrorKind::Network,
                observed_at: at,
                resets_at: None,
            },
        ] {
            let result = transition(&state, &test_context(), stale).unwrap();
            assert_eq!(result.new_state, state);
            assert!(result.effects.is_empty());
        }
    }

    #[test]
    fn continuation_deadline_stop_retains_last_dispatched_attempt() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let state = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Continuation {
                    operation_id: "deadline-op".to_string(),
                    rejected_tool_calls: vec![],
                },
                phase: ServerOverloadPhase::InFlight,
                attempt: 3,
                started_at: at,
                deadline_at: at + chrono::Duration::seconds(5),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };
        let result = transition(
            &state,
            &test_context(),
            Event::ContinuationServerOverloaded {
                operation_id: "deadline-op".to_string(),
                message: "capacity".to_string(),
                detected_at: at + chrono::Duration::seconds(4),
                guidance: None,

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        )
        .unwrap();
        assert!(matches!(result.new_state,
            ConvState::RecoverableContinuationFailure { failure }
                if failure.request.attempt == 3 && failure.request.operation_id == "deadline-op"
        ));
    }

    #[test]
    fn overload_retry_continuation_dispatches_and_serde_round_trips() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let request = ContinuationSummaryRequest {
            operation_id: "op-1".to_string(),
            rejected_tool_calls: vec![],
            attempt: 1,
        };
        let scheduled = transition(
            &ConvState::AwaitingContinuation { request },
            &test_context(),
            Event::ContinuationServerOverloaded {
                operation_id: "op-1".to_string(),
                message: "capacity".to_string(),
                detected_at: at,
                guidance: None,

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        )
        .unwrap();
        let json = serde_json::to_string(&scheduled.new_state).unwrap();
        let restored: ConvState = serde_json::from_str(&json).unwrap();
        assert_eq!(scheduled.new_state, restored);
        let dispatched = transition(
            &restored,
            &test_context(),
            Event::RetryTimeout { attempt: 2 },
        )
        .unwrap();
        assert!(matches!(
            dispatched.effects.as_slice(),
            [
                Effect::PersistState,
                Effect::NotifyStateChange,
                Effect::RequestContinuation { request },
            ] if request.operation_id == "op-1" && request.attempt == 2
        ));
    }

    fn delegated_fixture() -> (
        ConvState,
        phoenix_core::domain::task_approval::ProposalGuard,
        phoenix_core::domain::task_approval::TaskDecisionSource,
    ) {
        use phoenix_core::domain::task_approval::{
            ProposalGuard, ProposalOccurrence, ReviewedProposal, TaskDecisionSource,
        };
        let task_source = phoenix_core::task_source::TaskSource::detect("plan.md").unwrap();
        let reviewed = ReviewedProposal::capture(
            ProposalOccurrence::capture("assistant-1", "tool-1").unwrap(),
            &task_source,
            "Check the result",
        );
        let guard = ProposalGuard {
            occurrence: reviewed.occurrence.clone(),
            body_sha256: reviewed.body_sha256.clone(),
        };
        let state = ConvState::AwaitingTaskApproval {
            task_file: "plan.md".to_string(),
            title: "Review".to_string(),
            priority: phoenix_core::task_source::Priority::P1,
            plan: "Check the result".to_string(),
            reviewed_proposal: Some(reviewed),
        };
        let source = TaskDecisionSource::new(
            "decision-1".to_string(),
            phoenix_core::domain::db_schema::InputOrigin::InternalConversation {
                product_conversation_id:
                    phoenix_core::domain::product_conversation::ProductConversationId::new(),
                transcript_id: "coordinator".to_string(),
                source_call: None,
            },
        )
        .unwrap();
        (state, guard, source)
    }

    fn delegated(
        state: &ConvState,
        guard: &phoenix_core::domain::task_approval::ProposalGuard,
        source: &phoenix_core::domain::task_approval::TaskDecisionSource,
        choice: phoenix_core::domain::task_approval::DelegatedChoice,
    ) -> Result<TransitionResult, TransitionError> {
        transition(
            state,
            &test_context(),
            Event::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::Delegated(
                    phoenix_core::domain::task_approval::DelegatedTaskDecision {
                        guard: guard.clone(),
                        source: source.clone(),
                        choice,
                    },
                ),
            },
        )
    }

    #[test]
    fn delegated_request_changes_is_attributed_to_the_coordinator_not_the_user() {
        use phoenix_core::domain::task_approval::DelegatedChoice;
        let (state, guard, source) = delegated_fixture();
        let result = delegated(
            &state,
            &guard,
            &source,
            DelegatedChoice::RequestChanges {
                feedback: "Add tests".to_string(),
            },
        )
        .expect("matching guard transitions");
        assert!(matches!(
            result.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        let input = result
            .effects
            .iter()
            .find_map(|effect| {
                if let Effect::PersistUserInputMessage {
                    origin, message_id, ..
                } = effect
                {
                    Some((origin, message_id))
                } else {
                    None
                }
            })
            .expect("feedback is persisted as an input message");
        assert_eq!(input.0, source.origin());
        assert_ne!(
            *input.0,
            phoenix_core::domain::db_schema::InputOrigin::UserApi
        );
        assert_eq!(input.1, "decision-1");
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::PersistMessage { content, .. }
                if format!("{content:?}").contains("not the user")
        )));
    }

    #[test]
    fn delegated_reject_and_approve_carry_the_decision_identity() {
        use phoenix_core::domain::task_approval::DelegatedChoice;
        let (state, guard, source) = delegated_fixture();
        let rejected = delegated(&state, &guard, &source, DelegatedChoice::Reject)
            .expect("matching guard rejects");
        assert!(matches!(rejected.new_state, ConvState::Idle));
        assert!(rejected.effects.iter().any(|effect| matches!(
            effect,
            Effect::PersistMessage { message_id, content, .. }
                if message_id == "decision-1" && format!("{content:?}").contains("by a Coordinator")
        )));
        let approved = delegated(&state, &guard, &source, DelegatedChoice::Approve)
            .expect("matching guard approves");
        assert!(matches!(
            approved.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        assert!(matches!(
            approved.effects.first(),
            Some(Effect::ApproveTask { approved_by: Some(by), .. }) if by == &source
        ));
    }

    #[test]
    fn rejection_origin_is_the_coordinator_when_delegated_and_the_system_when_human() {
        use phoenix_core::domain::db_schema::InputOrigin;
        use phoenix_core::domain::task_approval::DelegatedChoice;
        let origin_of = |result: &TransitionResult| {
            result
                .effects
                .iter()
                .find_map(|effect| {
                    if let Effect::PersistMessage {
                        origin, idempotent, ..
                    } = effect
                    {
                        Some((origin.clone(), *idempotent))
                    } else {
                        None
                    }
                })
                .expect("a rejection persists its notice")
        };
        let (state, guard, source) = delegated_fixture();
        let delegated_result = delegated(&state, &guard, &source, DelegatedChoice::Reject)
            .expect("matching guard rejects");
        assert_eq!(
            origin_of(&delegated_result),
            (source.origin().clone(), true),
            "a delegated rejection keeps the Coordinator's origin and replays idempotently"
        );
        let human = transition(
            &state,
            &test_context(),
            Event::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::Rejected,
            },
        )
        .expect("a human rejection transitions");
        assert_eq!(origin_of(&human), (InputOrigin::SystemGenerated, false));
    }

    #[test]
    fn delegated_decision_with_the_wrong_occurrence_or_digest_changes_nothing() {
        use phoenix_core::domain::task_approval::{DelegatedChoice, ProposalOccurrence};
        let (state, guard, source) = delegated_fixture();
        let mut other_occurrence = guard.clone();
        other_occurrence.occurrence = ProposalOccurrence::capture("assistant-2", "tool-1").unwrap();
        let mut other_digest = guard.clone();
        other_digest.body_sha256 = "0".repeat(64);
        for wrong in [other_occurrence, other_digest] {
            for choice in [
                DelegatedChoice::Approve,
                DelegatedChoice::Reject,
                DelegatedChoice::RequestChanges {
                    feedback: "x".to_string(),
                },
            ] {
                assert!(matches!(
                    delegated(&state, &wrong, &source, choice),
                    Err(TransitionError::InvalidTransition { .. })
                ));
            }
        }
    }

    #[test]
    fn delegated_decision_is_refused_for_legacy_pending_and_other_states() {
        use phoenix_core::domain::task_approval::DelegatedChoice;
        let (_, guard, source) = delegated_fixture();
        let legacy = ConvState::AwaitingTaskApproval {
            task_file: "plan.md".to_string(),
            title: "Review".to_string(),
            priority: phoenix_core::task_source::Priority::P1,
            plan: "Check the result".to_string(),
            reviewed_proposal: None,
        };
        assert!(delegated(&legacy, &guard, &source, DelegatedChoice::Reject).is_err());
        // A human decision against a stale state is absorbed; a delegated one
        // is an error, because the caller must learn it did not apply.
        assert!(delegated(&ConvState::Idle, &guard, &source, DelegatedChoice::Reject).is_err());
    }

    #[test]
    fn same_conversation_approval_has_one_atomic_state_owner() {
        let state = ConvState::AwaitingTaskApproval {
            task_file: "tasks/12345-p1-ready--review.md".to_string(),
            title: "Review".to_string(),
            priority: phoenix_core::task_source::Priority::P1,
            plan: "Check the result".to_string(),
            reviewed_proposal: None,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::Approved {
                    handoff: TaskApprovalHandoff::ContinueInCurrentConversation,
                },
            },
        )
        .expect("task approval transitions");

        assert!(matches!(
            result.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        assert!(matches!(
            result.effects.first(),
            Some(Effect::ApproveTask { .. })
        ));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistState)));
        assert!(matches!(result.effects.last(), Some(Effect::RequestLlm)));
    }

    #[test]
    fn rejecting_task_approval_broadcasts_idle_before_agent_done() {
        let state = ConvState::AwaitingTaskApproval {
            task_file: "tasks/12345-p1-ready--review.md".to_string(),
            title: "Review".to_string(),
            priority: phoenix_core::task_source::Priority::P1,
            plan: "Check the result".to_string(),
            reviewed_proposal: None,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::Rejected,
            },
        )
        .expect("task rejection transitions");

        assert!(matches!(result.new_state, ConvState::Idle));
        let state_change = result
            .effects
            .iter()
            .position(|effect| matches!(effect, Effect::NotifyStateChange))
            .expect("idle state is broadcast");
        let agent_done = result
            .effects
            .iter()
            .position(|effect| matches!(effect, Effect::NotifyAgentDone))
            .expect("turn completion is broadcast");
        assert!(state_change < agent_done);
    }

    #[test]
    fn compact_and_continue_approval_requests_a_continuation_without_a_model_turn() {
        let state = ConvState::AwaitingTaskApproval {
            task_file: "tasks/12345-p1-ready--review.md".to_string(),
            title: "Review".to_string(),
            priority: phoenix_core::task_source::Priority::P1,
            plan: "Check the result".to_string(),
            reviewed_proposal: None,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::TaskApprovalDecided {
                outcome: TaskApprovalOutcome::Approved {
                    handoff: TaskApprovalHandoff::CompactAndContinue,
                },
            },
        )
        .expect("task approval transitions");

        let ConvState::AwaitingContinuation { request } = &result.new_state else {
            panic!("expected a continuation, got {:?}", result.new_state);
        };
        assert!(matches!(
            result.effects.first(),
            Some(Effect::ApproveTask { .. })
        ));
        assert!(matches!(
            result.effects.last(),
            Some(Effect::RequestContinuation { request: dispatched }) if dispatched == request
        ));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistState | Effect::RequestLlm)));
    }

    #[test]
    fn grace_turn_exhausted_without_result_preserves_turn_limit_cause() {
        let result = transition_sub_agent(
            &SubAgentState::Core(CoreState::LlmRequesting { attempt: 0 }),
            &test_context(),
            SubAgentEvent::SubAgent(SubAgentOnlyEvent::GraceTurnExhausted { result: None }),
        )
        .expect("transition succeeds");

        assert_eq!(
            result.new_state,
            SubAgentState::Failed {
                error: String::new(),
                error_kind: ErrorKind::TurnLimitExhausted,
            }
        );
        assert!(result.effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::NotifyParent {
                    outcome: SubAgentOutcome::BudgetExhausted { report: None }
                }
            )
        }));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn continuation_keeps_its_tool_slot_until_its_exact_run_settles() {
        use crate::state::{ContinueSubagentInput, PendingSubAgent, SubAgentMode, ThinkInput};

        let ctx = test_context();
        let input = ContinueSubagentInput {
            child_id: "child".into(),
            after_run_id: "prior-run".into(),
            additional_turns: 5,
            instruction: None,
        };
        let continuation = ToolCall::new("continue", ToolInput::ContinueSubagent(input.clone()));
        let sibling = ToolCall::new(
            "sibling",
            ToolInput::Think(ThinkInput {
                thoughts: "after continuation".into(),
            }),
        );
        let previous = PendingSubAgent {
            agent_id: "other-run".into(),
            child_id: None,
            task: "Earlier spawn".into(),
            mode: SubAgentMode::Explore,
        };
        let assistant = AssistantMessage::new(
            "assistant".into(),
            vec![
                ContentBlock::tool_use(
                    &continuation.id,
                    continuation.name(),
                    serde_json::to_value(input).unwrap(),
                ),
                ContentBlock::tool_use(&sibling.id, sibling.name(), serde_json::json!({})),
            ],
            None,
            None,
        );
        let run = PendingSubAgent {
            agent_id: continued_child_run_id(&assistant.message_id, &continuation.id),
            child_id: Some("child".into()),
            task: "Continue".into(),
            mode: SubAgentMode::Explore,
        };
        let state = ConvState::ToolExecuting {
            current_tool: continuation.clone(),
            remaining_tools: vec![sibling.clone()],
            completed_results: vec![],
            assistant_message: assistant,
            pending_sub_agents: vec![previous.clone()],
        };
        let outcome = SubAgentOutcome::Success {
            result: "Done".into(),
        };
        let deliver = |state: &ConvState, agent: &PendingSubAgent| {
            transition(
                state,
                &ctx,
                Event::SubAgentResult {
                    agent_id: agent.agent_id.clone(),
                    outcome: outcome.clone(),
                },
            )
        };
        assert!(deliver(&state, &previous).is_err());
        let admission = transition(
            &state,
            &ctx,
            Event::SpawnAgentsComplete {
                tool_use_id: continuation.id.clone(),
                result: ToolResult::success(continuation.id.clone(), "Admitted".into()),
                spawned: vec![run.clone()],
            },
        )
        .unwrap();
        assert!(matches!(
            &admission.new_state,
            ConvState::ToolExecuting {
                current_tool, remaining_tools, completed_results, pending_sub_agents, ..
            } if current_tool == &continuation
                && remaining_tools.as_slice() == std::slice::from_ref(&sibling)
                && completed_results.is_empty()
                && pending_sub_agents == &[previous.clone(), run.clone()]
        ));
        assert!(matches!(
            admission.effects.as_slice(),
            [Effect::PersistState, Effect::NotifyStateChange]
        ));
        assert!(deliver(&admission.new_state, &previous).is_err());
        assert!(transition(
            &admission.new_state,
            &ctx,
            Event::ToolComplete {
                tool_use_id: sibling.id.clone(),
                result: ToolResult::success(sibling.id.clone(), "Too soon".into()),
            },
        )
        .is_err());

        let settled = deliver(&admission.new_state, &run).unwrap();
        let expected: ToolRoundResult =
            continued_child_result(continuation.id.clone(), "child", &run.agent_id, &outcome)
                .into();
        assert!(matches!(
            settled.new_state,
            ConvState::ToolExecuting {
                current_tool, remaining_tools, completed_results, pending_sub_agents, ..
            } if current_tool == sibling
                && remaining_tools.is_empty()
                && completed_results.as_slice() == std::slice::from_ref(&expected)
                && pending_sub_agents.as_slice() == std::slice::from_ref(&previous)
        ));
        assert!(matches!(
            settled.effects.as_slice(),
            [Effect::PersistState, Effect::NotifyStateChange, Effect::ExecuteTool { tool }]
                if tool == &sibling
        ));

        for admitted_after_cancel in [false, true] {
            let before_cancel = if admitted_after_cancel {
                &state
            } else {
                &admission.new_state
            };
            let cancelled = transition(
                before_cancel,
                &ctx,
                Event::UserCancel {
                    reason: None,
                    cause: CancelCause::Timeout,
                },
            )
            .unwrap();
            let mut cancelling = cancelled.new_state;
            if admitted_after_cancel {
                let ConvState::CancellingTool {
                    pending_sub_agents, ..
                } = &mut cancelling
                else {
                    panic!("expected late admission to retain the cancelling owner");
                };
                pending_sub_agents.push(run.clone());
            }
            let aborted = transition(
                &cancelling,
                &ctx,
                Event::ToolAborted {
                    tool_use_id: continuation.id.clone(),
                },
            )
            .unwrap();
            assert_eq!(aborted.new_state, cancelling);
            assert!(aborted.effects.is_empty());
            assert!(deliver(&cancelling, &previous).is_err());

            let settled = deliver(&cancelling, &run).unwrap();
            assert!(matches!(
                settled.new_state,
                ConvState::CancellingSubAgents { pending, cause: CancelCause::Timeout, .. }
                    if pending.as_slice() == std::slice::from_ref(&previous)
            ));
            let skipped: ToolRoundResult =
                ToolResult::cancelled(sibling.id.clone(), "Skipped due to cancellation").into();
            assert!(matches!(
                settled.effects.as_slice(),
                [
                    Effect::PersistCheckpoint { data: CheckpointData::ToolRound(round) },
                    Effect::PersistState,
                ] if round.results() == [expected.clone(), skipped]
            ));
        }
    }

    #[test]
    fn continued_child_result_keeps_exact_run_and_live_transcript_identities() {
        use crate::state::{PendingSubAgent, SubAgentMode};

        let child = PendingSubAgent {
            agent_id: "run-2".into(),
            child_id: Some("child-1".into()),
            task: "Verify".into(),
            mode: SubAgentMode::Explore,
        };
        let still_running = PendingSubAgent {
            agent_id: "other-child".into(),
            child_id: None,
            task: "Research".into(),
            mode: SubAgentMode::Explore,
        };
        let transition = transition(
            &ConvState::AwaitingSubAgents {
                pending: vec![child, still_running.clone()],
                completed_results: Vec::new(),
                spawn_tool_id: None,
            },
            &test_context(),
            Event::SubAgentResult {
                agent_id: "run-2".into(),
                outcome: SubAgentOutcome::Success {
                    result: "Pass".into(),
                },
            },
        )
        .expect("known run settles");
        assert!(matches!(
            transition.new_state,
            ConvState::AwaitingSubAgents { pending, completed_results, .. }
                if pending == [still_running]
                    && completed_results[0].agent_id == "run-2"
                    && completed_results[0].child_id.as_deref() == Some("child-1")
        ));
    }

    #[test]
    fn grace_partial_and_text_keep_the_assistant_message_and_pause_the_run() {
        use phoenix_core::domain::db_schema::MessageContent;

        let mut context = sub_agent_context();
        context.sub_agent_grace = true;
        let report = "Applied the patch; verification is pending.";
        let submission = ToolCall::new(
            "partial",
            ToolInput::from_name_and_value(
                "submit_partial",
                serde_json::json!({ "report": report }),
            ),
        );
        let submitted_tool = ContentBlock::tool_use(
            &submission.id,
            submission.name(),
            submission.input.to_value(),
        );
        for (content, tool_calls) in [
            (vec![submitted_tool], vec![submission]),
            (vec![ContentBlock::text(report)], vec![]),
        ] {
            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &context,
                Event::LlmResponse {
                    content: content.clone(),
                    tool_calls,
                    end_turn: true,
                    usage: UsageData::default(),
                    request_id: "grace-request".into(),
                },
            )
            .expect("valid grace response");
            assert_eq!(
                result.new_state,
                ConvState::Failed {
                    error: report.into(),
                    error_kind: ErrorKind::TurnLimitExhausted,
                }
            );
            assert!(matches!(
                result.effects.as_slice(),
                [
                    Effect::PersistMessage { content: MessageContent::Agent(saved), .. },
                    Effect::PersistState,
                    Effect::NotifyParent {
                        outcome: SubAgentOutcome::BudgetExhausted { report: Some(reported) }
                    }
                ] if *saved == content && reported == report
            ));
        }
    }

    #[test]
    fn stale_partial_submission_answers_the_call_without_ending_work() {
        let call = ToolCall::new(
            "stale-partial",
            ToolInput::from_name_and_value(
                "submit_partial",
                serde_json::json!({ "report": "Still working" }),
            ),
        );
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &sub_agent_context(),
            Event::LlmResponse {
                content: vec![ContentBlock::tool_use(
                    &call.id,
                    call.name(),
                    call.input.to_value(),
                )],
                tool_calls: vec![call],
                end_turn: true,
                usage: UsageData::default(),
                request_id: "regular-request".into(),
            },
        )
        .expect("stale call is answered");
        assert!(matches!(result.new_state, ConvState::LlmRequesting { .. }));
        assert!(matches!(
            result.effects.as_slice(),
            [
                Effect::PersistCheckpoint { data: CheckpointData::ToolRound(round) },
                Effect::PersistState,
                Effect::NotifyStateChange,
                Effect::RequestLlm
            ] if round.results().first().and_then(|result| result.finalized()).is_some_and(|result| {
                result.tool_use_id == "stale-partial" && matches!(result.outcome, ToolOutcome::Error { .. })
            })
        ));
    }

    // A usage-limit 429's `resets_at` must survive the outcome→event
    // conversion. It was previously hardcoded to None here (only retry
    // scheduling consumed it, and usage-limit is non-retryable); the
    // auto-clear sweep is the second consumer that depends on it.
    #[test]
    fn usage_limit_outcome_threads_resets_at_into_event() {
        let resets = chrono::DateTime::<chrono::Utc>::from_timestamp(1_700_000_000, 0).unwrap();
        let details = phoenix_core::domain::quota_details::QuotaDetails {
            plan_type: Some("plus".to_string()),
            resets_at: Some(resets),
            limit_id: None,
            limit_name: None,
            primary: None,
            secondary: None,
            additional_limits: Vec::new(),
            credits: None,
            individual_limit: None,
            promo_message: None,
            rate_limit_reached_type: None,
        };
        let event = llm_outcome_to_event(
            LlmOutcome::UsageLimitReached {
                details,
                message: "You've hit your usage limit.".to_string(),
            },
            &ConvState::LlmRequesting { attempt: 1 },
            None,
        );
        assert!(
            matches!(
                event,
                Event::LlmError {
                    error_kind: ErrorKind::UsageLimitReached,
                    resets_at: Some(t),
                    ..
                } if t == resets
            ),
            "usage-limit outcome must carry resets_at into the event"
        );
    }

    // The reset time must land in the persisted Error state so the sweep can
    // read it later.
    #[test]
    fn usage_limit_error_persists_resets_at_in_error_state() {
        let resets = chrono::DateTime::<chrono::Utc>::from_timestamp(1_700_000_000, 0).unwrap();
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::LlmError {
                message: "You've hit your usage limit.".to_string(),
                error_kind: ErrorKind::UsageLimitReached,
                attempt: 1,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: Some(resets),
                observation: None,
            },
        )
        .expect("usage-limit LlmError must transition to Error");
        assert!(
            matches!(
                result.new_state,
                ConvState::Error {
                    error_kind: ErrorKind::UsageLimitReached,
                    resets_at: Some(t),
                    ..
                } if t == resets
            ),
            "usage-limit Error must persist resets_at, got {:?}",
            result.new_state
        );
    }

    #[test]
    fn ordinary_llm_auth_recovery_resumes_main_turn() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::LlmError {
                message: "Waiting for authentication".to_string(),
                error_kind: ErrorKind::Auth,
                attempt: 1,
                recovery_in_progress: true,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::AwaitingRecovery {
                resume: RecoveryResumeTarget::ConversationTurn,
                ..
            }
        ));

        let resumed = transition(
            &result.new_state,
            &test_context(),
            Event::CredentialBecameAvailable {
                observed_at: phoenix_time::utc_now(),
            },
        )
        .unwrap();

        assert!(matches!(
            resumed.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        assert!(resumed
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::RequestLlm)));
    }

    #[test]
    fn continuation_auth_error_enters_recovery_with_continuation_target() {
        let rejected_tool_calls = vec![test_tool_call("tool-1")];
        let result = transition(
            &ConvState::AwaitingContinuation {
                request: ContinuationSummaryRequest {
                    operation_id: "continuation-auth-op".to_string(),
                    rejected_tool_calls: rejected_tool_calls.clone(),
                    attempt: 1,
                },
            },
            &test_context(),
            Event::LlmError {
                message: "Waiting for authentication".to_string(),
                error_kind: ErrorKind::Auth,
                attempt: 1,
                recovery_in_progress: true,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        match result.new_state {
            ConvState::AwaitingRecovery {
                resume:
                    RecoveryResumeTarget::ContinuationSummary {
                        request:
                            ContinuationSummaryRequest {
                                rejected_tool_calls: carried,
                                attempt: carried_attempt,
                                ..
                            },
                    },
                ..
            } => {
                assert_eq!(carried, rejected_tool_calls);
                assert_eq!(carried_attempt, 1);
            }
            other @ (ConvState::Idle
            | ConvState::LlmRequesting { .. }
            | ConvState::ServerOverloadRetrying { .. }
            | ConvState::SeededLlmRequesting { .. }
            | ConvState::Provisioning { .. }
            | ConvState::ToolExecuting { .. }
            | ConvState::CancellingTool { .. }
            | ConvState::AwaitingSubAgents { .. }
            | ConvState::CancellingSubAgents { .. }
            | ConvState::Completed { .. }
            | ConvState::Failed { .. }
            | ConvState::CreationFailed { .. }
            | ConvState::Error { .. }
            | ConvState::CreationCancelled { .. }
            | ConvState::AwaitingRecovery { .. }
            | ConvState::AwaitingContinuation { .. }
            | ConvState::RecoverableContinuationFailure { .. }
            | ConvState::AwaitingTaskApproval { .. }
            | ConvState::AwaitingUserResponse { .. }
            | ConvState::ContextExhausted { .. }
            | ConvState::HandedOff { .. }
            | ConvState::Terminal) => {
                panic!("expected continuation recovery target, got {other:?}")
            }
        }
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::NotifyContextExhausted { .. })));
        assert!(!result.effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::PersistMessage {
                    content: phoenix_core::domain::db_schema::MessageContent::Continuation { .. },
                    ..
                }
            )
        }));
    }

    #[test]
    fn credential_success_from_continuation_recovery_retries_continuation() {
        let rejected_tool_calls = vec![test_tool_call("tool-1")];
        let state = ConvState::AwaitingRecovery {
            message: "Waiting for authentication".to_string(),
            error_kind: ErrorKind::Auth,
            recovery_kind: RecoveryKind::Credential,
            resume: RecoveryResumeTarget::ContinuationSummary {
                request: ContinuationSummaryRequest {
                    operation_id: "continuation-auth-op".to_string(),
                    rejected_tool_calls: rejected_tool_calls.clone(),
                    attempt: 2,
                },
            },
        };

        let result = transition(
            &state,
            &test_context(),
            Event::CredentialBecameAvailable {
                observed_at: phoenix_time::utc_now(),
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::AwaitingContinuation { request } if request.attempt == 2
        ));
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::RequestContinuation {
                request: ContinuationSummaryRequest {
                    rejected_tool_calls: carried,
                    attempt: 2,
                    ..
                }
            } if *carried == rejected_tool_calls
        )));
    }

    fn credential_failure_recovery_state(resume: RecoveryResumeTarget) -> ConvState {
        ConvState::AwaitingRecovery {
            message: "Waiting for authentication".to_string(),
            error_kind: ErrorKind::Auth,
            recovery_kind: RecoveryKind::Credential,
            resume,
        }
    }

    fn credential_failure_resume_targets() -> Vec<RecoveryResumeTarget> {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        vec![
            RecoveryResumeTarget::ConversationTurn,
            RecoveryResumeTarget::ContinuationSummary {
                request: ContinuationSummaryRequest {
                    operation_id: "continuation-auth-op".to_string(),
                    rejected_tool_calls: vec![],
                    attempt: 1,
                },
            },
            RecoveryResumeTarget::ServerOverloadRetry {
                retry: ServerOverloadRetry {
                    target: ServerOverloadTarget::Ordinary,
                    phase: ServerOverloadPhase::InFlight,
                    attempt: 2,
                    started_at: at,
                    deadline_at: at + chrono::Duration::seconds(120),
                    logical_request_id: "logical-request".to_string(),
                    model_id: "test-model".to_string(),
                },
            },
        ]
    }

    #[allow(clippy::wildcard_enum_match_arm)]
    fn terminal_error_kind(state: &ConvState) -> (ErrorKind, String) {
        match state {
            ConvState::Error {
                error_kind,
                message,
                ..
            } => (error_kind.clone(), message.clone()),
            ConvState::RecoverableContinuationFailure { failure } => {
                (failure.error_kind.clone(), failure.message.clone())
            }
            other => panic!("expected a terminal failure state, got {other:?}"),
        }
    }

    #[test]
    fn credential_helper_failure_cause_selects_terminal_error_kind() {
        let cases = [
            (CredentialFailureCause::HelperFailed, ErrorKind::Auth),
            (
                CredentialFailureCause::ConnectivityUnavailable,
                ErrorKind::ConnectivityUnavailable,
            ),
        ];
        for resume in credential_failure_resume_targets() {
            let expect_continuation_failure =
                matches!(resume, RecoveryResumeTarget::ContinuationSummary { .. });
            for (cause, expected_kind) in &cases {
                let result = transition(
                    &credential_failure_recovery_state(resume.clone()),
                    &test_context(),
                    Event::CredentialHelperFailed {
                        message: "helper failed".to_string(),
                        cause: *cause,
                    },
                )
                .unwrap();
                assert_eq!(
                    matches!(
                        result.new_state,
                        ConvState::RecoverableContinuationFailure { .. }
                    ),
                    expect_continuation_failure,
                    "resume {resume:?} cause {cause:?} gave {:?}",
                    result.new_state
                );
                let (kind, message) = terminal_error_kind(&result.new_state);
                assert_eq!(kind, *expected_kind, "resume {resume:?} cause {cause:?}");
                assert_eq!(message, "helper failed");
                assert!(result
                    .effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::PersistState)));
            }
        }
    }

    #[test]
    fn credential_failure_from_continuation_recovery_does_not_persist_fallback_summary() {
        let state = ConvState::AwaitingRecovery {
            message: "Waiting for authentication".to_string(),
            error_kind: ErrorKind::Auth,
            recovery_kind: RecoveryKind::Credential,
            resume: RecoveryResumeTarget::ContinuationSummary {
                request: ContinuationSummaryRequest {
                    operation_id: "continuation-auth-op".to_string(),
                    rejected_tool_calls: vec![test_tool_call("tool-1")],
                    attempt: 1,
                },
            },
        };

        let result = transition(
            &state,
            &test_context(),
            Event::CredentialHelperFailed {
                message: "sign-in failed".to_string(),
                cause: CredentialFailureCause::HelperFailed,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::RecoverableContinuationFailure { failure }
                if failure.message == "sign-in failed"
                    && failure.error_kind == ErrorKind::Auth
                    && failure.request.operation_id == "continuation-auth-op"
        ));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::NotifyContextExhausted { .. })));
        assert!(!result.effects.iter().any(|effect| {
            matches!(
                effect,
                Effect::PersistMessage {
                    content: phoenix_core::domain::db_schema::MessageContent::Continuation { .. },
                    ..
                }
            )
        }));
    }

    #[test]
    fn non_auth_continuation_failure_remains_recoverable() {
        let result = transition(
            &ConvState::AwaitingContinuation {
                request: ContinuationSummaryRequest {
                    operation_id: "terminal-continuation-op".to_string(),
                    rejected_tool_calls: vec![],
                    attempt: MAX_RETRY_ATTEMPTS,
                },
            },
            &test_context(),
            Event::LlmError {
                message: "invalid continuation request".to_string(),
                error_kind: ErrorKind::InvalidRequest,
                attempt: MAX_RETRY_ATTEMPTS,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::RecoverableContinuationFailure { failure }
                if failure.request.operation_id == "terminal-continuation-op"
                    && failure.error_kind == ErrorKind::InvalidRequest
        ));
        assert!(result.effects.iter().all(|effect| !matches!(
            effect,
            Effect::NotifyContextExhausted { .. } | Effect::ContinuationCommit { .. }
        )));
    }

    #[test]
    fn connectivity_unavailable_turn_failure_goes_straight_to_error_without_retry() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::LlmError {
                message: "Access plan 'gateway' can't be reached.".to_string(),
                error_kind: ErrorKind::ConnectivityUnavailable,
                attempt: 1,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::Error {
                error_kind: ErrorKind::ConnectivityUnavailable,
                ..
            }
        ));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::ScheduleRetry { .. })));
        assert!(ErrorKind::ConnectivityUnavailable.is_user_resumable());
    }

    #[test]
    fn connectivity_unavailable_continuation_failure_is_recoverable_without_retry() {
        let result = transition(
            &ConvState::AwaitingContinuation {
                request: ContinuationSummaryRequest {
                    operation_id: "connectivity-continuation-op".to_string(),
                    rejected_tool_calls: vec![],
                    attempt: 1,
                },
            },
            &test_context(),
            Event::LlmError {
                message: "Access plan 'gateway' can't be reached.".to_string(),
                error_kind: ErrorKind::ConnectivityUnavailable,
                attempt: 1,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::RecoverableContinuationFailure { failure }
                if failure.request.operation_id == "connectivity-continuation-op"
                    && failure.error_kind == ErrorKind::ConnectivityUnavailable
        ));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::ScheduleRetry { .. })));
    }

    #[test]
    fn overload_backoff_is_deterministic_jittered_exponential_and_bounded() {
        let first = overload_retry_delays("conversation-a");
        assert_eq!(first, overload_retry_delays("conversation-a"));
        assert_ne!(first, overload_retry_delays("conversation-b"));
        for (delay, base_secs) in first.iter().zip([4_u64, 8, 16, 32]) {
            let millis = u64::try_from(delay.as_millis()).unwrap();
            assert!((base_secs * 750..=base_secs * 1_250).contains(&millis));
        }
        assert!(first.iter().sum::<Duration>() <= Duration::from_secs(75));
    }

    fn silent_stall_observation(attempt_ms: u64, attempt_events: u32) -> LlmFailureObservation {
        LlmFailureObservation {
            attempt: phoenix_core::domain::retry_policy::LlmAttemptTiming {
                elapsed_ms: attempt_ms,
                provider_event_count: attempt_events,
            },
            episode: phoenix_core::domain::retry_policy::LlmAttemptTiming {
                elapsed_ms: attempt_ms + 400,
                provider_event_count: attempt_events,
            },
        }
    }

    fn observed_llm_error(
        error_kind: ErrorKind,
        attempt: u32,
        message: &str,
        observation: Option<LlmFailureObservation>,
    ) -> Event {
        Event::LlmError {
            message: message.to_string(),
            error_kind,
            attempt,
            recovery_in_progress: false,
            observed_at: phoenix_time::utc_now(),
            resets_at: None,
            observation,
        }
    }

    fn schedules_retry(result: &TransitionResult) -> bool {
        result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::ScheduleRetry { .. }))
    }

    const SILENT_STALL_SUFFIX: &str = " Automatic retry skipped: the last attempt received no \
        provider events for 5m 01s, so an identical request is likely to stall again.";

    #[test]
    fn silent_stall_terminalizes_server_network_and_timeout_without_retry() {
        for kind in [
            ErrorKind::ServerError,
            ErrorKind::Network,
            ErrorKind::TimedOut,
        ] {
            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &test_context(),
                observed_llm_error(
                    kind.clone(),
                    1,
                    "idle cutoff",
                    Some(silent_stall_observation(301_000, 0)),
                ),
            )
            .unwrap();
            assert!(!schedules_retry(&result), "{kind:?} scheduled a retry");
            let ConvState::Error {
                message,
                error_kind,
                ..
            } = &result.new_state
            else {
                panic!("{kind:?} did not terminalize: {:?}", result.new_state);
            };
            assert_eq!(error_kind, &kind);
            assert!(error_kind.is_user_resumable());
            assert_eq!(
                message,
                &format!(
                    "Failed after 1 attempt (5m 01s elapsed, 0 provider events): idle cutoff{SILENT_STALL_SUFFIX}"
                )
            );
        }
    }

    #[test]
    fn silent_stall_threshold_boundary_and_events_decide_retry() {
        for (elapsed_ms, events, retries) in
            [(119_999, 0, true), (120_000, 0, false), (600_000, 1, true)]
        {
            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &test_context(),
                observed_llm_error(
                    ErrorKind::ServerError,
                    1,
                    "Server error 500: x",
                    Some(silent_stall_observation(elapsed_ms, events)),
                ),
            )
            .unwrap();
            assert_eq!(
                schedules_retry(&result),
                retries,
                "elapsed {elapsed_ms}ms, {events} events"
            );
            assert_eq!(
                matches!(result.new_state, ConvState::LlmRequesting { attempt: 2 }),
                retries
            );
        }
    }

    #[test]
    fn missing_observation_keeps_generic_retry_and_failure_text() {
        let retry = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            observed_llm_error(ErrorKind::Network, 1, "reset", None),
        )
        .unwrap();
        assert!(schedules_retry(&retry));
        let exhausted = transition(
            &ConvState::LlmRequesting {
                attempt: MAX_RETRY_ATTEMPTS,
            },
            &test_context(),
            observed_llm_error(ErrorKind::Network, MAX_RETRY_ATTEMPTS, "reset", None),
        )
        .unwrap();
        assert!(matches!(
            &exhausted.new_state,
            ConvState::Error { message, .. } if message == "Failed after 3 attempts: reset"
        ));
    }

    #[test]
    fn exhausted_retry_reports_episode_telemetry() {
        let observation = LlmFailureObservation {
            attempt: phoenix_core::domain::retry_policy::LlmAttemptTiming {
                elapsed_ms: 2_000,
                provider_event_count: 0,
            },
            episode: phoenix_core::domain::retry_policy::LlmAttemptTiming {
                elapsed_ms: 904_500,
                provider_event_count: 7,
            },
        };
        let result = transition(
            &ConvState::LlmRequesting {
                attempt: MAX_RETRY_ATTEMPTS,
            },
            &test_context(),
            observed_llm_error(
                ErrorKind::ServerError,
                MAX_RETRY_ATTEMPTS,
                "Server error 500: boom",
                Some(observation),
            ),
        )
        .unwrap();
        assert!(matches!(
            &result.new_state,
            ConvState::Error { message, error_kind: ErrorKind::ServerError, .. }
                if message == "Failed after 3 attempts (15m 04s elapsed, 7 provider events): Server error 500: boom"
        ));
    }

    #[test]
    fn silent_stall_observation_does_not_change_other_retry_policies() {
        let stalled = silent_stall_observation(301_000, 0);
        for kind in [
            ErrorKind::RateLimit,
            ErrorKind::InvalidResponse,
            ErrorKind::ServerOverloaded,
            ErrorKind::Auth,
        ] {
            for attempt in [1, MAX_RETRY_ATTEMPTS] {
                let state = ConvState::LlmRequesting { attempt };
                let with = transition(
                    &state,
                    &test_context(),
                    observed_llm_error(kind.clone(), attempt, "m", Some(stalled)),
                );
                let without = transition(
                    &state,
                    &test_context(),
                    observed_llm_error(kind.clone(), attempt, "m", None),
                );
                let decisions = |r: &Result<TransitionResult, TransitionError>| {
                    r.as_ref()
                        .map(|r| (format!("{:?}", r.new_state), schedules_retry(r)))
                        .map_err(ToString::to_string)
                };
                if matches!(kind, ErrorKind::RateLimit | ErrorKind::InvalidResponse) {
                    assert_eq!(schedules_retry(with.as_ref().unwrap()), attempt == 1);
                }
                if attempt == MAX_RETRY_ATTEMPTS && kind.is_generic_auto_retryable() {
                    // Exhaustion text gains telemetry; the decision does not change.
                    assert_eq!(
                        decisions(&with).map(|(_, retry)| retry),
                        decisions(&without).map(|(_, retry)| retry)
                    );
                } else {
                    assert_eq!(decisions(&with), decisions(&without), "{kind:?} {attempt}");
                }
            }
        }
    }

    #[test]
    fn sub_agent_silent_stall_fails_and_notifies_parent_with_enriched_text() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &sub_agent_context(),
            observed_llm_error(
                ErrorKind::Network,
                1,
                "stream closed",
                Some(silent_stall_observation(301_000, 0)),
            ),
        )
        .unwrap();
        let expected = format!(
            "Failed after 1 attempt (5m 01s elapsed, 0 provider events): stream closed{SILENT_STALL_SUFFIX}"
        );
        assert!(!schedules_retry(&result));
        assert!(matches!(
            &result.new_state,
            ConvState::Failed { error, error_kind: ErrorKind::Network } if *error == expected
        ));
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::NotifyParent {
                outcome: SubAgentOutcome::Failure { error, error_kind: ErrorKind::Network },
            } if *error == expected
        )));
    }

    #[test]
    fn sub_agent_fast_failure_still_retries_with_observation() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &sub_agent_context(),
            observed_llm_error(
                ErrorKind::Network,
                1,
                "reset",
                Some(silent_stall_observation(100, 0)),
            ),
        )
        .unwrap();
        assert!(schedules_retry(&result));
    }

    #[test]
    fn continuation_errors_keep_generic_retry() {
        let result = transition(
            &ConvState::AwaitingContinuation {
                request: ContinuationSummaryRequest {
                    operation_id: "continuation-op".to_string(),
                    rejected_tool_calls: vec![],
                    attempt: 1,
                },
            },
            &test_context(),
            Event::ContinuationError {
                operation_id: "continuation-op".to_string(),
                message: "upstream 500".to_string(),
                error_kind: ErrorKind::ServerError,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
            },
        )
        .unwrap();
        assert!(schedules_retry(&result));
    }

    #[test]
    fn mixed_transient_silent_stall_terminalizes_overload_incident() {
        let at = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let state = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Ordinary,
                phase: ServerOverloadPhase::InFlight,
                attempt: 2,
                started_at: at,
                deadline_at: at + chrono::Duration::seconds(120),
                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };
        let event = || {
            observed_llm_error(
                ErrorKind::ServerError,
                2,
                "Server error 500: idle",
                Some(silent_stall_observation(301_000, 0)),
            )
        };
        let expected = format!(
            "Failed after 2 attempts (5m 01s elapsed, 0 provider events): Server error 500: idle{SILENT_STALL_SUFFIX}"
        );

        let parent = transition(&state, &test_context(), event()).unwrap();
        assert!(!schedules_retry(&parent));
        assert!(matches!(
            &parent.new_state,
            ConvState::Error { message, error_kind: ErrorKind::ServerError, .. } if *message == expected
        ));

        let child = transition(&state, &sub_agent_context(), event()).unwrap();
        assert!(!schedules_retry(&child));
        assert!(matches!(
            &child.new_state,
            ConvState::Failed { error, error_kind: ErrorKind::ServerError } if *error == expected
        ));
        assert!(child.effects.iter().any(|effect| matches!(
            effect,
            Effect::NotifyParent {
                outcome: SubAgentOutcome::Failure { error, .. },
            } if *error == expected
        )));
    }

    #[test]
    fn fast_failures_keep_generic_waits_and_attempt_bound_with_observation() {
        for (attempt, expected) in [(1, Duration::from_secs(2)), (2, Duration::from_secs(4))] {
            let result = transition(
                &ConvState::LlmRequesting { attempt },
                &test_context(),
                observed_llm_error(
                    ErrorKind::ServerError,
                    attempt,
                    "Server error 500: x",
                    Some(silent_stall_observation(1_500, 0)),
                ),
            )
            .unwrap();
            assert!(result.effects.iter().any(|effect| matches!(
                effect,
                Effect::ScheduleRetry {
                    delay,
                    attempt: scheduled,
                    max_attempts: MAX_RETRY_ATTEMPTS,
                    ..
                } if *scheduled == attempt + 1 && *delay == expected
            )));
        }
    }

    #[test]
    fn llm_outcome_observation_reaches_generic_retryable_errors_only() {
        let observation = silent_stall_observation(301_000, 0);
        let state = ConvState::LlmRequesting { attempt: 1 };
        let observed = |outcome| {
            let Event::LlmError { observation, .. } =
                llm_outcome_to_event(outcome, &state, Some(observation))
            else {
                panic!("expected LlmError");
            };
            observation
        };
        for outcome in [
            LlmOutcome::RateLimited {
                retry_after: None,
                resets_at: None,
            },
            LlmOutcome::ServerError {
                status: 500,
                body: "x".into(),
            },
            LlmOutcome::InvalidResponse {
                message: "x".into(),
            },
            LlmOutcome::NetworkError {
                message: "x".into(),
            },
            LlmOutcome::TimedOut {
                message: "x".into(),
            },
        ] {
            assert_eq!(observed(outcome), Some(observation));
        }
        for outcome in [
            LlmOutcome::AuthError {
                message: "x".into(),
                recovery_in_progress: false,
            },
            LlmOutcome::RequestRejected {
                message: "x".into(),
            },
            LlmOutcome::Cancelled,
        ] {
            assert_eq!(observed(outcome), None);
        }
    }

    #[test]
    fn retry_terminal_message_formats_durations_and_counts() {
        assert_eq!(format_elapsed_ms(42_999), "42s");
        assert_eq!(format_elapsed_ms(60_000), "1m 00s");
        assert_eq!(format_elapsed_ms(904_000), "15m 04s");
        assert_eq!(format_elapsed_ms(3_720_000), "1h 02m");
        let one_event = LlmFailureObservation {
            attempt: phoenix_core::domain::retry_policy::LlmAttemptTiming {
                elapsed_ms: 42_000,
                provider_event_count: 1,
            },
            episode: phoenix_core::domain::retry_policy::LlmAttemptTiming {
                elapsed_ms: 42_000,
                provider_event_count: 1,
            },
        };
        assert_eq!(
            retry_terminal_message(&ErrorKind::Network, 1, "reset", Some(&one_event)),
            "Failed after 1 attempt (42s elapsed, 1 provider event): reset"
        );
        assert_eq!(
            retry_terminal_message(&ErrorKind::Auth, 1, "denied", Some(&one_event)),
            "denied"
        );
        assert_eq!(
            retry_terminal_message(&ErrorKind::RateLimit, 3, "Rate limited", None),
            "Failed after 3 attempts: Rate limited"
        );
    }

    #[test]
    fn generic_retry_delays_remain_two_then_four_seconds() {
        let context = test_context();
        for (attempt, expected) in [(1, Duration::from_secs(2)), (2, Duration::from_secs(4))] {
            let result = transition(
                &ConvState::LlmRequesting { attempt },
                &context,
                Event::LlmError {
                    message: "network".to_string(),
                    error_kind: ErrorKind::Network,
                    attempt,
                    recovery_in_progress: false,
                    observed_at: phoenix_time::utc_now(),
                    resets_at: None,
                    observation: None,
                },
            )
            .unwrap();
            assert!(result.effects.iter().any(|effect| matches!(
                effect,
                Effect::ScheduleRetry {
                    delay,
                    attempt: scheduled,
                    max_attempts: MAX_RETRY_ATTEMPTS,
                    reason: LlmAttemptReason::Network,
                    ..
                } if *scheduled == attempt + 1 && *delay == expected
            )));
        }
    }

    #[test]
    fn generic_overload_error_cannot_synthesize_a_wall_clock_retry_incident() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::LlmError {
                message: "selected model is at capacity".to_string(),
                error_kind: ErrorKind::ServerOverloaded,
                attempt: 1,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        );
        assert!(matches!(
            result,
            Err(TransitionError::InvalidTransition { .. })
        ));
    }

    #[test]
    fn exhausted_continuation_overload_is_recoverable_and_reuses_operation() {
        let request = ContinuationSummaryRequest {
            operation_id: "capacity-op".to_string(),
            rejected_tool_calls: vec![test_tool_call("tool-1")],
            attempt: MAX_OVERLOAD_ATTEMPTS,
        };
        let failed = transition(
            &ConvState::AwaitingContinuation {
                request: request.clone(),
            },
            &test_context(),
            Event::ContinuationServerOverloaded {
                operation_id: request.operation_id.clone(),
                message: "selected model is at capacity".to_string(),
                detected_at: chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
                    .unwrap()
                    .with_timezone(&chrono::Utc),
                guidance: None,

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        )
        .expect("capacity failure should remain recoverable");
        assert!(matches!(
            failed.new_state,
            ConvState::RecoverableContinuationFailure { ref failure }
                if failure.request == request
                    && failure.error_kind == ErrorKind::ServerOverloaded
        ));

        let retried = transition(
            &failed.new_state,
            &test_context(),
            Event::UserTriggerContinuation {
                operation_id: request.operation_id.clone(),
            },
        )
        .expect("explicit retry should resume the same operation");
        assert!(matches!(
            retried.new_state,
            ConvState::AwaitingContinuation { ref request }
                if request.operation_id == "capacity-op"
                    && request.attempt == MAX_OVERLOAD_ATTEMPTS + 1
        ));
        assert!(retried.effects.iter().any(|effect| matches!(
            effect,
            Effect::RequestContinuation { request }
                if request.operation_id == "capacity-op"
        )));
    }

    #[test]
    fn stale_continuation_result_cannot_commit() {
        let state = ConvState::AwaitingContinuation {
            request: ContinuationSummaryRequest {
                operation_id: "current-op".to_string(),
                rejected_tool_calls: vec![],
                attempt: 1,
            },
        };
        let result = transition(
            &state,
            &test_context(),
            Event::ContinuationResponse {
                operation_id: "stale-op".to_string(),
                summary: "stale summary".to_string(),
            },
        )
        .expect("stale result should be absorbed");
        assert_eq!(result.new_state, state);
        assert!(result.effects.is_empty());
    }

    #[test]
    fn parent_cancel_during_continuation_is_invalid_and_does_not_abort_llm() {
        let state = ConvState::AwaitingContinuation {
            request: ContinuationSummaryRequest {
                operation_id: "cancel-continuation-op".to_string(),
                rejected_tool_calls: vec![],
                attempt: 1,
            },
        };

        let err = transition(
            &state,
            &test_context(),
            Event::UserCancel {
                reason: None,
                cause: CancelCause::UserRequested,
            },
        )
        .expect_err("continuation generation is not user-cancellable");

        assert!(matches!(
            err,
            TransitionError::InvalidTransition {
                state: "AwaitingContinuation",
                event: "UserCancel"
            }
        ));
    }

    #[test]
    fn parent_context_exhausted_llm_error_requests_real_handoff_without_fake_message() {
        for (message, error_kind) in [
            ("context_length_exceeded", ErrorKind::ContextExhausted),
            ("local planned pressure", ErrorKind::PlannedContextPressure),
        ] {
            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &test_context(),
                Event::LlmError {
                    message: message.to_string(),
                    error_kind,
                    attempt: 1,
                    recovery_in_progress: false,
                    observed_at: phoenix_time::utc_now(),
                    resets_at: None,
                    observation: None,
                },
            )
            .unwrap();
            let ConvState::AwaitingContinuation { request } = &result.new_state else {
                panic!("context pressure must enter durable summary generation");
            };
            assert_eq!(request.attempt, 1);
            assert!(request.rejected_tool_calls.is_empty());
            assert!(matches!(result.effects.first(), Some(Effect::PersistState)));
            assert!(result.effects.iter().any(|effect| matches!(effect, Effect::RequestContinuation { request: dispatched } if dispatched == request)));
            assert!(!result.effects.iter().any(|effect| matches!(
                effect,
                Effect::PersistMessage { .. }
                    | Effect::ContinuationCommit { .. }
                    | Effect::NotifyContextExhausted { .. }
                    | Effect::ScheduleRetry { .. }
            )));
        }
    }

    // The interception is scoped to ContextExhausted only — other
    // non-retryable kinds must still reach Error so this fix does not
    // silently swallow auth/invalid-request failures.
    #[test]
    fn parent_other_non_retryable_llm_error_still_routes_to_error() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::LlmError {
                message: "bad request".to_string(),
                error_kind: ErrorKind::InvalidRequest,
                attempt: 1,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::Error {
                error_kind: ErrorKind::InvalidRequest,
                ..
            }
        ));
    }

    // Retries are exhausted in one step for ContextExhausted because it is
    // non-retryable; assert the attempt counter is irrelevant (any attempt
    // value still converges on ContextExhausted, never Error).
    #[test]
    fn exhausted_parent_regenerates_summary_without_committing_a_notice() {
        let result = transition(
            &ConvState::ContextExhausted {
                summary: "legacy notice".to_string(),
            },
            &test_context(),
            Event::UserTriggerContinuation {
                operation_id: "recovery".to_string(),
            },
        )
        .unwrap();
        assert!(
            matches!(result.new_state, ConvState::AwaitingContinuation { request } if request.operation_id == "recovery")
        );
        assert!(result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::RequestContinuation { .. })));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::ContinuationCommit { .. })));
    }

    #[test]
    fn unchanged_capacity_conflict_cannot_retry_compaction() {
        let state = ConvState::RecoverableContinuationFailure {
            failure: RecoverableContinuationFailure {
                request: ContinuationSummaryRequest {
                    operation_id: "fixed-conflict".to_string(),
                    rejected_tool_calls: vec![],
                    attempt: 1,
                },
                error_kind: ErrorKind::ContextCapacityConflict,
                message: "Required input cannot fit".to_string(),
            },
        };
        let result = transition(
            &state,
            &test_context(),
            Event::UserTriggerContinuation {
                operation_id: "fixed-conflict".to_string(),
            },
        )
        .unwrap();
        assert_eq!(result.new_state, state);
        assert!(result.effects.is_empty());
    }

    #[test]
    fn authorized_model_replan_preserves_operation_and_advances_attempt() {
        let failure = RecoverableContinuationFailure {
            request: ContinuationSummaryRequest {
                operation_id: "fixed".to_string(),
                rejected_tool_calls: vec![],
                attempt: 2,
            },
            error_kind: ErrorKind::ContextCapacityConflict,
            message: "cannot fit".to_string(),
        };
        let result = replan_continuation_failure(&failure);
        assert!(
            matches!(result.new_state, CoreState::AwaitingContinuation { request } if request.operation_id == "fixed" && request.attempt == 3)
        );
        assert!(result.effects.iter().any(|effect| matches!(effect, Effect::RequestContinuation { request } if request.operation_id == "fixed" && request.attempt == 3)));
    }

    #[test]
    fn parent_context_exhausted_converges_regardless_of_attempt() {
        for attempt in 1..=MAX_RETRY_ATTEMPTS {
            let result = transition(
                &ConvState::LlmRequesting { attempt },
                &test_context(),
                Event::LlmError {
                    message: "ctx".to_string(),
                    error_kind: ErrorKind::ContextExhausted,
                    attempt,
                    recovery_in_progress: false,
                    observed_at: phoenix_time::utc_now(),
                    resets_at: None,
                    observation: None,
                },
            )
            .unwrap();
            assert!(
                matches!(result.new_state, ConvState::AwaitingContinuation { .. }),
                "attempt {attempt} should enter real handoff generation"
            );
        }
    }

    #[test]
    fn test_idle_to_llm_requesting() {
        let result = transition(
            &ConvState::Idle,
            &test_context(),
            Event::UserMessage {
                text: "Hello".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "test-message-id".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        assert!(!result.effects.is_empty());
    }

    #[test]
    fn authoritative_user_message_persists_distinct_effect_with_authority() {
        let payload = phoenix_core::domain::sm_event::PreparedDirectTurnPayload::from_parts(
            phoenix_core::domain::sm_event::SubmittedDirectTurnIdentity {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                text: "Hello".to_string(),
                images: vec![],
                files: vec![],
                message_id: "authoritative-message-id".to_string(),
                user_agent: Some("test-agent".to_string()),
                skill_invocation: None,
                expansion_policy: phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy::ExpandReferences,
            },
            phoenix_core::domain::sm_event::PreparedDirectTurnDelivery {
                text: "Hello".to_string(),
                llm_text: Some("Expanded hello".to_string()),
                images: vec![],
                files: vec![],
                user_agent: Some("test-agent".to_string()),
                skill_invocation: None,
            },
        );
        let authority =
            phoenix_core::domain::sm_event::DirectTurnAttemptAuthority::new(41, 7, 1, 9, 2, 3, 4);

        let result = transition(
            &ConvState::Idle,
            &test_context(),
            Event::AuthoritativeUserMessage {
                payload: payload.clone(),
                authority: authority.clone(),
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::PersistAuthoritativeUserMessage {
                payload: effect_payload,
                authority: effect_authority,
                idempotent: false,
            } if effect_payload.message_id() == payload.message_id()
                && effect_payload.delivery.llm_text == payload.delivery.llm_text
                && effect_authority == &authority
        )));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistMessage { .. })));
    }

    fn assert_creation_settles_before_request(effects: &[Effect]) {
        let completion_index = effects
            .iter()
            .position(|effect| matches!(effect, Effect::MaterializeCreation { .. }))
            .unwrap();
        let request_index = effects
            .iter()
            .position(|effect| matches!(effect, Effect::RequestLlm))
            .unwrap();
        assert!(completion_index < request_index);
        assert!(!effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistState)));
    }

    #[test]
    fn creation_provisioned_reuses_normal_initial_turn_transition() {
        let claim = phoenix_core::domain::creation_protocol::CreationClaim {
            worker_id: phoenix_core::domain::creation_protocol::CreationWorkerId("worker".into()),
            generation: 7,
            token: phoenix_core::domain::creation_protocol::CreationClaimToken("token".into()),
            lease_until: 100,
        };
        let message = phoenix_core::domain::sm_event::SteerEntry {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            text: "Hello".to_string(),
            llm_text: None,
            images: vec![],
            files: vec![],
            message_id: "creation-message-id".to_string(),
            user_agent: None,
            skill_invocation: None,
        };
        let from_provisioning = transition(
            &ConvState::Provisioning {
                job_id: "creation-job".to_string(),
                phase: phoenix_core::domain::db_schema::ConversationCreationPhase::Provisioning,
            },
            &test_context(),
            Event::CreationProvisioned {
                initial_message: message.clone(),
                job_id: "creation-job".to_string(),
                claim: claim.clone(),
            },
        )
        .unwrap();
        let from_idle = transition(
            &ConvState::Idle,
            &test_context(),
            Event::UserMessage {
                text: message.text,
                llm_text: message.llm_text,
                images: message.images,
                files: message.files,
                message_id: message.message_id,
                user_agent: message.user_agent,
                skill_invocation: message.skill_invocation,
            },
        )
        .unwrap();
        assert_eq!(from_provisioning.new_state, from_idle.new_state);
        let normal_provisioning_effects: Vec<_> = from_provisioning
            .effects
            .iter()
            .filter(|effect| !matches!(effect, Effect::MaterializeCreation { .. }))
            .collect();
        let normal_idle_effects: Vec<_> = from_idle
            .effects
            .iter()
            .filter(|effect| {
                !matches!(effect, Effect::PersistMessage { .. } | Effect::PersistState)
            })
            .collect();
        assert_eq!(normal_provisioning_effects.len(), normal_idle_effects.len());
        for (provisioning, idle) in normal_provisioning_effects.iter().zip(normal_idle_effects) {
            match (provisioning, idle) {
                (
                    Effect::PersistMessage {
                        idempotent: true, ..
                    },
                    Effect::PersistMessage {
                        idempotent: false, ..
                    },
                )
                | (
                    Effect::PersistAuthoritativeUserMessage {
                        idempotent: true, ..
                    },
                    Effect::PersistAuthoritativeUserMessage {
                        idempotent: false, ..
                    },
                ) => {}
                _ => assert_eq!(format!("{provisioning:?}"), format!("{idle:?}")),
            }
        }
        assert!(!from_provisioning.effects.iter().any(|effect| matches!(
            effect,
            Effect::PersistMessage { .. } | Effect::PersistAuthoritativeUserMessage { .. }
        )));
        assert!(from_provisioning.effects.iter().any(|effect| matches!(
            effect,
            Effect::MaterializeCreation {
                job_id,
                claim: effect_claim,
                message_id,
                ..
            } if job_id == "creation-job" && effect_claim == &claim && message_id == "creation-message-id"
        )));
        assert_creation_settles_before_request(&from_provisioning.effects);
    }

    fn creation_request_resume_event(generation: u64) -> Event {
        Event::CreationRequestResume {
            job_id: "creation-job".to_string(),
            claim: phoenix_core::domain::creation_protocol::CreationClaim {
                worker_id: phoenix_core::domain::creation_protocol::CreationWorkerId(
                    "worker".into(),
                ),
                generation,
                token: phoenix_core::domain::creation_protocol::CreationClaimToken("token".into()),
                lease_until: 100,
            },
        }
    }

    #[test]
    fn creation_request_resume_dispatches_persisted_initial_request() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            creation_request_resume_event(3),
        )
        .expect("creation request resumes");
        assert_eq!(result.new_state, ConvState::LlmRequesting { attempt: 1 });
        assert!(result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::RequestLlm)));
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::CompleteCreation { job_id, claim }
                if job_id == "creation-job" && claim.generation == 3
        )));
        assert!(matches!(
            result.effects.as_slice(),
            [Effect::CompleteCreation { .. }, Effect::RequestLlm]
        ));
    }

    #[test]
    fn creation_request_resume_is_rejected_outside_llm_requesting() {
        let result = transition(
            &ConvState::Idle,
            &test_context(),
            creation_request_resume_event(3),
        );
        assert!(matches!(
            result,
            Err(TransitionError::InvalidTransition {
                event: "CreationRequestResume",
                ..
            })
        ));
    }

    #[test]
    fn creation_provisioned_is_rejected_outside_provisioning() {
        let result = transition(
            &ConvState::Idle,
            &test_context(),
            Event::CreationProvisioned {
                job_id: "creation-job".to_string(),
                claim: phoenix_core::domain::creation_protocol::CreationClaim {
                    worker_id: phoenix_core::domain::creation_protocol::CreationWorkerId(
                        "worker".into(),
                    ),
                    generation: 1,
                    token: phoenix_core::domain::creation_protocol::CreationClaimToken(
                        "token".into(),
                    ),
                    lease_until: 100,
                },
                initial_message: phoenix_core::domain::sm_event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    text: "Hello".to_string(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: "creation-message-id".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
            },
        );
        assert!(matches!(
            result,
            Err(TransitionError::InvalidTransition {
                event: "CreationProvisioned",
                ..
            })
        ));
    }

    #[test]
    fn test_reject_message_while_busy() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::UserMessage {
                text: "Hello".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "test-message-id".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
        );

        assert!(matches!(result, Err(TransitionError::AgentBusy)));
    }

    #[test]
    fn test_error_recovery() {
        let result = transition(
            &ConvState::Error {
                message: "Previous error".to_string(),
                error_kind: ErrorKind::Network,
                resets_at: None,
            },
            &test_context(),
            Event::UserMessage {
                text: "Try again".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "test-message-id".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
    }

    #[test]
    fn test_cancellation_produces_synthetic_results() {
        use crate::state::{AssistantMessage, ToolCall, ToolInput};
        use phoenix_core::domain::llm_types::ContentBlock;

        // Build an AssistantMessage with 3 tool_use blocks matching the 3 tools
        let assistant_message = AssistantMessage::new(
            uuid::Uuid::new_v4().to_string(),
            vec![
                ContentBlock::tool_use(
                    "tool-1",
                    "bash",
                    serde_json::json!({"op": "run", "cmd": "echo 1"}),
                ),
                ContentBlock::tool_use(
                    "tool-2",
                    "bash",
                    serde_json::json!({"op": "run", "cmd": "echo 2"}),
                ),
                ContentBlock::tool_use(
                    "tool-3",
                    "bash",
                    serde_json::json!({"op": "run", "cmd": "echo 3"}),
                ),
            ],
            None,
            None,
        );

        let result = transition(
            &ConvState::ToolExecuting {
                current_tool: ToolCall::new(
                    "tool-1",
                    ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                        "echo 1",
                    )),
                ),
                remaining_tools: vec![
                    ToolCall::new(
                        "tool-2",
                        ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                            "echo 2",
                        )),
                    ),
                    ToolCall::new(
                        "tool-3",
                        ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                            "echo 3",
                        )),
                    ),
                ],
                completed_results: vec![],
                pending_sub_agents: vec![],
                assistant_message,
            },
            &test_context(),
            Event::UserCancel {
                reason: None,
                cause: CancelCause::UserRequested,
            },
        )
        .unwrap();

        // Phase 1: Should go to CancellingTool with AbortTool effect
        assert!(
            matches!(result.new_state, ConvState::CancellingTool { .. }),
            "Should transition to CancellingTool"
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::AbortTool { .. })),
            "Should have AbortTool effect"
        );

        // Phase 2: ToolAborted -> Idle with PersistCheckpoint (atomic)
        let result2 = transition(
            &result.new_state,
            &test_context(),
            Event::ToolAborted {
                tool_use_id: "tool-1".to_string(),
            },
        )
        .unwrap();

        assert!(matches!(
            result2.new_state,
            ConvState::CancellingTool { .. }
        ));
        let mut result2 = result2;
        for id in ["tool-2", "tool-3"] {
            result2 = transition(
                &result2.new_state,
                &test_context(),
                Event::ToolAborted {
                    tool_use_id: id.into(),
                },
            )
            .unwrap();
        }
        assert!(matches!(result2.new_state, ConvState::Idle));
        assert!(
            result2
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistCheckpoint { .. })),
            "Should have PersistCheckpoint effect instead of PersistToolResults"
        );
    }

    // ========================================================================
    // Context Exhaustion Tests (REQ-BED-019 through REQ-BED-024)
    // ========================================================================

    fn context_with_window(context_window: usize) -> ConvContext {
        ConvContext {
            context_window,
            ..test_context()
        }
    }

    fn usage_of(input_tokens: u64) -> UsageData {
        UsageData {
            input_tokens,
            output_tokens: 0,
            reasoning_tokens: None,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        }
    }

    #[test]
    fn configured_limit_lowers_the_threshold_but_never_raises_it() {
        let mut context = context_with_window(1_000_000);
        context.set_continuation_token_limit(Some(400_000));
        assert!(!should_trigger_continuation(&usage_of(399_999), &context));
        assert!(should_trigger_continuation(&usage_of(400_000), &context));

        context.set_continuation_token_limit(Some(950_000));
        assert!(!should_trigger_continuation(&usage_of(899_999), &context));
        assert!(should_trigger_continuation(&usage_of(900_000), &context));
    }

    #[test]
    fn sub_agent_ignores_the_configured_limit() {
        let mut context = ConvContext::sub_agent(
            "sub",
            PathBuf::from("/tmp"),
            "test-model",
            1_000_000,
            16_384,
            "root",
            None,
        );
        context.set_continuation_token_limit(Some(400_000));
        assert!(!should_trigger_continuation(&usage_of(899_999), &context));
        assert!(should_trigger_continuation(&usage_of(900_000), &context));
    }

    #[test]
    fn test_threshold_boundary_below() {
        // 89.9% should NOT trigger continuation
        let usage = UsageData {
            input_tokens: 89_900,
            output_tokens: 0,
            reasoning_tokens: None,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        };
        assert!(
            !should_trigger_continuation(&usage, &context_with_window(100_000)),
            "89.9% should not trigger continuation"
        );
    }

    #[test]
    fn context_threshold_ignores_output_budget_for_completed_response() {
        // PR #972 review finding 4363009774: a Codex-routed built-in with a
        // 272k context and 128k output budget must not fail a successful,
        // far-below-90% response as context-exhausted. REQ-BED-019's 90%
        // threshold is independent of the output budget; 144k of usage here
        // is ~53% of the 272k window — nowhere near the 90% bound — even
        // though `context_window - output_budget` (144k) would have
        // incorrectly fired under the superseded reservation-based check.
        let usage = UsageData {
            input_tokens: 144_000,
            output_tokens: 0,
            reasoning_tokens: None,
            cache_creation_tokens: 0,
            cache_read_tokens: 0,
        };

        assert!(!should_trigger_continuation(
            &usage,
            &context_with_window(272_000)
        ));
    }

    #[test]
    fn test_threshold_boundary_at() {
        // Exactly 90% SHOULD trigger continuation
        let usage = UsageData {
            input_tokens: 90_000,
            output_tokens: 0,
            reasoning_tokens: None,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        };
        assert!(
            should_trigger_continuation(&usage, &context_with_window(100_000)),
            "90% should trigger continuation"
        );
    }

    #[test]
    fn test_threshold_boundary_above() {
        // 90.1% should trigger continuation
        let usage = UsageData {
            input_tokens: 90_100,
            output_tokens: 0,
            reasoning_tokens: None,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        };
        assert!(
            should_trigger_continuation(&usage, &context_with_window(100_000)),
            "90.1% should trigger continuation"
        );
    }

    #[test]
    fn test_threshold_with_output_tokens() {
        // 45k input + 45k output = 90k total >= 90% of 100k
        let usage = UsageData {
            input_tokens: 45_000,
            output_tokens: 45_000,
            reasoning_tokens: None,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
        };
        assert!(
            should_trigger_continuation(&usage, &context_with_window(100_000)),
            "Combined tokens should count toward threshold"
        );
    }

    #[test]
    fn test_subagent_context_exhaustion_fails_immediately() {
        use crate::state::ContextExhaustionBehavior;
        use phoenix_core::domain::llm_types::ContentBlock;

        // Create a sub-agent context
        let subagent_ctx = ConvContext {
            mode_context: None,
            explore_bash: phoenix_core::domain::sm_state::ExploreBashCapability::Unavailable,
            conversation_id: "subagent-1".to_string(),
            root_conversation_id: "test-root".to_string(),
            execution_environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: PathBuf::from("/tmp"),
                },
            model_id: "test-model".to_string(),
            access_plan: Some("anthropic".to_string()),
            effort: None,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::ServiceTier::Standard,
            is_sub_agent: true,
            sub_agent_run_id: None,
            sub_agent_grace: false,
            context_window: 100_000,
            output_budget: 16_384,
            context_exhaustion_behavior: ContextExhaustionBehavior::IntentionallyUnhandled,
            max_turns: 0,
            mode: ModeKind::Managed,
            resource_scope: phoenix_core::work_scope::ResourceScopeKey::Work(
                phoenix_core::work_scope::WorkScopeId::new(),
            ),
            resource_authority: phoenix_core::work_scope::ResourceAuthority::Restricted,
            work_scope_worktree: None,
            tasks_dir_name: taskmd_core::constants::DEFAULT_TASKS_DIR_NAME.to_string(),
            llm_language: phoenix_core::llm_language::LlmLanguage::default(),
            persona: std::sync::Arc::new(None),
            profile: phoenix_core::domain::sm_state::RuntimeProfile::Ordinary,
        };

        let result = handle_context_exhaustion(
            &subagent_ctx,
            vec![ContentBlock::text("response")],
            vec![], // no tools
            UsageData {
                input_tokens: 95_000,
                output_tokens: 0,
                reasoning_tokens: None,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
            },
            "test-req-id".to_string(),
            1,
            None,
        );

        // Sub-agent should go to Failed, not AwaitingContinuation
        assert!(
            matches!(
                result.new_state,
                ConvState::Failed {
                    error_kind: ErrorKind::ContextExhausted,
                    ..
                }
            ),
            "Sub-agent should fail immediately, got {:?}",
            result.new_state
        );

        // Should notify parent
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "Sub-agent should notify parent of failure"
        );

        // Should NOT request continuation
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestContinuation { .. })),
            "Sub-agent should NOT request continuation"
        );
    }

    mod sub_agent_credential_recovery {
        use super::*;
        use crate::event::CredentialFailureCause;
        use crate::state::SubAgentOutcome;

        const GENERIC_FAILURE: &str =
            "Credential recovery failed: the credential helper exited without a credential";
        const SIGN_IN: &str = "Sign-in required — sign in from Phoenix to continue";

        fn awaiting() -> ConvState {
            ConvState::AwaitingRecovery {
                message: "Waiting for authentication".to_string(),
                error_kind: ErrorKind::Auth,
                recovery_kind: RecoveryKind::Credential,
                resume: RecoveryResumeTarget::ConversationTurn,
            }
        }

        fn auth_error(message: &str, recovery_in_progress: bool) -> Event {
            Event::LlmError {
                message: message.to_string(),
                error_kind: ErrorKind::Auth,
                attempt: 1,
                recovery_in_progress,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            }
        }

        fn notified(result: &TransitionResult) -> Option<&SubAgentOutcome> {
            result.effects.iter().find_map(|effect| {
                if let Effect::NotifyParent { outcome } = effect {
                    Some(outcome)
                } else {
                    None
                }
            })
        }

        #[test]
        fn recovering_auth_error_waits_instead_of_failing() {
            let result = transition(
                &ConvState::LlmRequesting { attempt: 2 },
                &sub_agent_context(),
                auth_error("Waiting for authentication", true),
            )
            .unwrap();
            assert_eq!(result.new_state, awaiting());
            assert!(notified(&result).is_none(), "the parent is not told");
            assert!(result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistState)));
        }

        #[test]
        fn auth_error_without_recovery_fails_immediately_with_its_message() {
            for message in ["Credential unavailable — check API key", SIGN_IN] {
                let result = transition(
                    &ConvState::LlmRequesting { attempt: 1 },
                    &sub_agent_context(),
                    auth_error(message, false),
                )
                .unwrap();
                assert!(matches!(
                    &result.new_state,
                    ConvState::Failed { error, error_kind: ErrorKind::Auth } if error == message
                ));
                assert!(matches!(
                    notified(&result),
                    Some(SubAgentOutcome::Failure {
                        error_kind: ErrorKind::Auth,
                        ..
                    })
                ));
            }
        }

        #[test]
        fn recovered_credential_resumes_only_the_pending_request() {
            let result = transition(
                &awaiting(),
                &sub_agent_context(),
                Event::CredentialBecameAvailable {
                    observed_at: phoenix_time::utc_now(),
                },
            )
            .unwrap();
            assert_eq!(result.new_state, ConvState::LlmRequesting { attempt: 1 });
            assert!(result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)));
            assert!(
                result.effects.iter().all(|e| matches!(
                    e,
                    Effect::RequestLlm | Effect::PersistState | Effect::NotifyStateChange
                )),
                "no tool or history effect on resume: {:?}",
                result.effects
            );
        }

        #[test]
        fn helper_failure_is_generic_and_never_asks_for_sign_in() {
            let result = transition(
                &awaiting(),
                &sub_agent_context(),
                Event::CredentialHelperFailed {
                    message: GENERIC_FAILURE.to_string(),
                    cause: CredentialFailureCause::HelperFailed,
                },
            )
            .unwrap();
            let ConvState::Failed { error, error_kind } = &result.new_state else {
                panic!("expected Failed, got {:?}", result.new_state);
            };
            assert_eq!(*error_kind, ErrorKind::Auth);
            assert!(!error.to_lowercase().contains("sign"), "{error}");
            assert!(matches!(
                notified(&result),
                Some(SubAgentOutcome::Failure {
                    error_kind: ErrorKind::Auth,
                    ..
                })
            ));
        }

        #[test]
        fn unreachable_plan_reports_connectivity() {
            let result = transition(
                &awaiting(),
                &sub_agent_context(),
                Event::CredentialHelperFailed {
                    message: "unreachable".to_string(),
                    cause: CredentialFailureCause::ConnectivityUnavailable,
                },
            )
            .unwrap();
            assert!(matches!(
                result.new_state,
                ConvState::Failed {
                    error_kind: ErrorKind::ConnectivityUnavailable,
                    ..
                }
            ));
        }

        #[test]
        fn expired_wait_is_a_timed_out_failure_not_the_agent_deadline() {
            let result = transition(
                &awaiting(),
                &sub_agent_context(),
                Event::CredentialRecoveryExpired {
                    bound: std::time::Duration::from_secs(600),
                },
            )
            .unwrap();
            let ConvState::Failed { error, error_kind } = &result.new_state else {
                panic!("expected Failed, got {:?}", result.new_state);
            };
            assert_eq!(*error_kind, ErrorKind::TimedOut);
            assert!(error.contains("10 minutes"), "{error}");
            assert!(!error.to_lowercase().contains("sign"), "{error}");
            assert!(matches!(
                notified(&result),
                Some(SubAgentOutcome::Failure {
                    error_kind: ErrorKind::TimedOut,
                    ..
                })
            ));
        }

        #[test]
        fn cancellation_and_agent_deadline_keep_their_outcomes() {
            let cancelled = transition(
                &awaiting(),
                &sub_agent_context(),
                Event::UserCancel {
                    reason: None,
                    cause: CancelCause::UserRequested,
                },
            )
            .unwrap();
            assert!(matches!(
                cancelled.new_state,
                ConvState::Failed {
                    error_kind: ErrorKind::Cancelled,
                    ..
                }
            ));
            assert!(matches!(
                notified(&cancelled),
                Some(SubAgentOutcome::Failure {
                    error_kind: ErrorKind::Cancelled,
                    ..
                })
            ));

            let timed_out = transition(
                &awaiting(),
                &sub_agent_context(),
                Event::UserCancel {
                    reason: None,
                    cause: CancelCause::Timeout,
                },
            )
            .unwrap();
            assert!(matches!(
                notified(&timed_out),
                Some(SubAgentOutcome::TimedOut)
            ));
        }

        #[test]
        fn recovery_notifications_outside_the_wait_are_rejected() {
            for event in [
                Event::CredentialBecameAvailable {
                    observed_at: phoenix_time::utc_now(),
                },
                Event::CredentialRecoveryExpired {
                    bound: std::time::Duration::from_secs(1),
                },
            ] {
                assert!(transition(
                    &ConvState::LlmRequesting { attempt: 1 },
                    &sub_agent_context(),
                    event,
                )
                .is_err());
            }
        }

        #[test]
        fn a_parent_only_resume_target_is_not_a_sub_agent_state() {
            let state = ConvState::AwaitingRecovery {
                message: "m".to_string(),
                error_kind: ErrorKind::Auth,
                recovery_kind: RecoveryKind::Credential,
                resume: RecoveryResumeTarget::ContinuationSummary {
                    request: ContinuationSummaryRequest {
                        operation_id: "op".to_string(),
                        rejected_tool_calls: vec![],
                        attempt: 1,
                    },
                },
            };
            assert!(SubAgentState::try_from(state).is_err());
        }

        #[test]
        fn foreground_recovery_is_unchanged() {
            let ctx = test_context();
            let recovering = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                auth_error("Waiting for authentication", true),
            )
            .unwrap();
            assert_eq!(recovering.new_state, awaiting());
            let resumed = transition(
                &recovering.new_state,
                &ctx,
                Event::CredentialBecameAvailable {
                    observed_at: phoenix_time::utc_now(),
                },
            )
            .unwrap();
            assert_eq!(resumed.new_state, ConvState::LlmRequesting { attempt: 1 });
            let failed = transition(
                &awaiting(),
                &ctx,
                Event::CredentialHelperFailed {
                    message: "x".to_string(),
                    cause: CredentialFailureCause::HelperFailed,
                },
            )
            .unwrap();
            assert!(matches!(failed.new_state, ConvState::Error { .. }));
            assert!(transition(
                &awaiting(),
                &ctx,
                Event::CredentialRecoveryExpired {
                    bound: std::time::Duration::from_secs(1)
                }
            )
            .is_err());
        }
    }

    /// Build a sub-agent `ConvContext` (`is_sub_agent: true`).
    fn sub_agent_context() -> ConvContext {
        use crate::state::ContextExhaustionBehavior;
        ConvContext {
            mode_context: None,
            explore_bash: phoenix_core::domain::sm_state::ExploreBashCapability::Unavailable,
            conversation_id: "subagent-cancel".to_string(),
            root_conversation_id: "test-root".to_string(),
            execution_environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: PathBuf::from("/tmp"),
                },
            model_id: "test-model".to_string(),
            access_plan: Some("anthropic".to_string()),
            effort: None,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::ServiceTier::Standard,
            is_sub_agent: true,
            sub_agent_run_id: None,
            sub_agent_grace: false,
            context_window: 100_000,
            output_budget: 16_384,
            context_exhaustion_behavior: ContextExhaustionBehavior::IntentionallyUnhandled,
            max_turns: 0,
            mode: ModeKind::Managed,
            resource_scope: phoenix_core::work_scope::ResourceScopeKey::Work(
                phoenix_core::work_scope::WorkScopeId::new(),
            ),
            resource_authority: phoenix_core::work_scope::ResourceAuthority::Restricted,
            work_scope_worktree: None,
            tasks_dir_name: taskmd_core::constants::DEFAULT_TASKS_DIR_NAME.to_string(),
            llm_language: phoenix_core::llm_language::LlmLanguage::default(),
            persona: std::sync::Arc::new(None),
            profile: phoenix_core::domain::sm_state::RuntimeProfile::Ordinary,
        }
    }

    /// A sub-agent cancelled mid-tool must abort the in-flight tool (its
    /// bash/patch keeps mutating the shared worktree otherwise) AND defer
    /// notifying the parent until the tool has settled. It routes through
    /// `CancellingTool` (mirroring the parent's `ToolExecuting + UserCancel`
    /// path) rather than failing immediately, so the parent is not told the
    /// sub-agent stopped while the tool task is still mid-flight.
    #[test]
    fn test_subagent_cancel_during_tool_execution_routes_through_cancelling_tool() {
        use crate::state::{AssistantMessage, ToolCall, ToolInput};
        use phoenix_core::domain::llm_types::ContentBlock;

        let assistant_message = AssistantMessage::new(
            uuid::Uuid::new_v4().to_string(),
            vec![ContentBlock::tool_use(
                "sa-tool-1",
                "bash",
                serde_json::json!({"op": "run", "cmd": "echo mutate"}),
            )],
            None,
            None,
        );

        let result = transition(
            &ConvState::ToolExecuting {
                current_tool: ToolCall::new(
                    "sa-tool-1",
                    ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                        "echo mutate",
                    )),
                ),
                remaining_tools: vec![],
                completed_results: vec![],
                pending_sub_agents: vec![],
                assistant_message,
            },
            &sub_agent_context(),
            Event::UserCancel {
                reason: None,
                cause: CancelCause::UserRequested,
            },
        )
        .expect("sub-agent ToolExecuting + UserCancel must transition");

        // Routes through CancellingTool (waits for the tool to settle), NOT
        // straight to Failed — so NotifyParent fires only after the tool stops.
        assert!(
            matches!(
                &result.new_state,
                ConvState::CancellingTool { tool_use_id, .. } if tool_use_id == "sa-tool-1"
            ),
            "sub-agent cancel should route through CancellingTool, got {:?}",
            result.new_state
        );

        // AbortTool for the in-flight tool so it stops mutating the worktree.
        let abort = result
            .effects
            .iter()
            .find_map(|e| {
                if let Effect::AbortTool { tool_use_id } = e {
                    Some(tool_use_id.clone())
                } else {
                    None
                }
            })
            .expect("sub-agent ToolExecuting cancel must emit AbortTool");
        assert_eq!(abort, "sa-tool-1", "AbortTool must target the current tool");

        // Crucially, the parent is NOT notified yet — that is deferred until the
        // tool settles. Notifying now would tell the parent the sub-agent
        // stopped while its tool task is still running.
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "NotifyParent must be deferred until the tool settles, not emitted on the cancel step"
        );
    }

    /// Once the aborted tool settles, the cancelled sub-agent fails terminally
    /// and notifies the parent (preserving fan-in). The parent's analogous arm
    /// goes to Idle to resume the user's turn — a sub-agent has no turn to
    /// resume, so it must end Failed instead.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn test_subagent_cancelling_tool_settles_to_failed_and_notifies_parent() {
        use crate::state::AssistantMessage;
        use phoenix_core::domain::llm_types::ContentBlock;

        let assistant_message = AssistantMessage::new(
            uuid::Uuid::new_v4().to_string(),
            vec![ContentBlock::tool_use(
                "sa-tool-1",
                "bash",
                serde_json::json!({"op": "run", "cmd": "echo mutate"}),
            )],
            None,
            None,
        );

        let cancelling = ConvState::CancellingTool {
            cause: CancelCause::UserRequested,
            tool_use_id: "sa-tool-1".to_string(),
            skipped_tools: vec![],
            completed_results: vec![],
            assistant_message,
            pending_sub_agents: vec![],
        };

        // ToolAborted (the cancel-branch outcome) settles the round.
        let result = transition(
            &cancelling,
            &sub_agent_context(),
            Event::ToolAborted {
                tool_use_id: "sa-tool-1".to_string(),
            },
        )
        .expect("sub-agent CancellingTool + ToolAborted must transition");

        assert!(
            matches!(
                result.new_state,
                ConvState::Failed {
                    error_kind: ErrorKind::Cancelled,
                    ..
                }
            ),
            "settled sub-agent cancel should fail terminally, got {:?}",
            result.new_state
        );
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::AbortTool { .. })),
            "the tool already settled, so no second AbortTool"
        );
        let notified = result
            .effects
            .iter()
            .any(|e| matches!(e, Effect::NotifyParent { .. }));
        assert!(
            notified,
            "settling the cancelled sub-agent must notify the parent for fan-in"
        );

        // A racing ToolComplete (process finished just as cancel landed) settles
        // identically: Failed + NotifyParent, result discarded.
        let result_complete = transition(
            &cancelling,
            &sub_agent_context(),
            Event::ToolComplete {
                tool_use_id: "sa-tool-1".to_string(),
                result: ToolResult::success("sa-tool-1".to_string(), "done".to_string()),
            },
        )
        .expect("sub-agent CancellingTool + ToolComplete must transition");
        assert!(
            matches!(
                result_complete.new_state,
                ConvState::Failed {
                    error_kind: ErrorKind::Cancelled,
                    ..
                }
            ),
            "racing ToolComplete must also settle to Failed, got {:?}",
            result_complete.new_state
        );
        assert!(
            result_complete
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "racing ToolComplete settle must also notify the parent"
        );

        // A SECOND UserCancel arriving before the tool settles must be absorbed:
        // stay in CancellingTool, do NOT notify the parent (else the parent
        // resumes while the tool is still aborting — the race this state prevents).
        let result_recancel = transition(
            &cancelling,
            &sub_agent_context(),
            Event::UserCancel {
                reason: Some("second cancel".to_string()),
                cause: CancelCause::UserRequested,
            },
        )
        .expect("sub-agent CancellingTool + UserCancel must be absorbed");
        assert!(
            matches!(result_recancel.new_state, ConvState::CancellingTool { .. }),
            "a repeated cancel must stay in CancellingTool, got {:?}",
            result_recancel.new_state
        );
        assert!(
            !result_recancel
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "a repeated cancel must NOT notify the parent before the tool settles"
        );
    }

    #[test]
    fn test_parent_cancelling_tool_absorbs_repeated_user_cancel() {
        let cancelling = ConvState::CancellingTool {
            tool_use_id: "tool-1".to_string(),
            cause: CancelCause::UserRequested,
            skipped_tools: vec![],
            completed_results: vec![],
            assistant_message: AssistantMessage::new(
                "msg-1".to_string(),
                vec![ContentBlock::tool_use(
                    "tool-1",
                    "bash",
                    serde_json::json!({"op": "run", "cmd": "sleep 5"}),
                )],
                None,
                None,
            ),
            pending_sub_agents: vec![],
        };

        let result = transition(
            &cancelling,
            &test_context(),
            Event::UserCancel {
                reason: Some("duplicate stop".to_string()),
                cause: CancelCause::UserRequested,
            },
        )
        .expect("parent CancellingTool + UserCancel must be absorbed");

        assert_eq!(result.new_state, cancelling);
        assert!(
            result.effects.is_empty(),
            "absorbing repeated UserCancel must emit no effects, got {:?}",
            result.effects
        );
    }

    /// Cancel from a non-tool sub-agent state (e.g. `LlmRequesting`) takes the
    /// general arm: Failed + `NotifyParent`, and crucially NO `AbortTool` (there
    /// is no tool to abort).
    #[test]
    fn test_subagent_cancel_outside_tool_execution_has_no_abort_tool() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &sub_agent_context(),
            Event::UserCancel {
                reason: None,
                cause: CancelCause::UserRequested,
            },
        )
        .expect("sub-agent LlmRequesting + UserCancel must transition");

        assert!(
            matches!(
                result.new_state,
                ConvState::Failed {
                    error_kind: ErrorKind::Cancelled,
                    ..
                }
            ),
            "sub-agent cancel should fail, got {:?}",
            result.new_state
        );
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::AbortTool { .. })),
            "no tool is running, so there must be no AbortTool effect"
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "sub-agent cancel must notify the parent"
        );
    }

    #[test]
    fn test_parent_context_exhaustion_triggers_continuation() {
        use crate::state::{ToolCall, ToolInput};
        use phoenix_core::domain::llm_types::ContentBlock;

        let parent_ctx = test_context(); // Uses ThresholdBasedContinuation

        let tool_calls = vec![ToolCall::new(
            "tool-1",
            ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                "echo test",
            )),
        )];

        let result = handle_context_exhaustion(
            &parent_ctx,
            vec![ContentBlock::text("response")],
            tool_calls.clone(),
            UsageData {
                input_tokens: 95_000,
                output_tokens: 0,
                reasoning_tokens: None,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
            },
            "test-req-id".to_string(),
            1,
            None,
        );

        // Parent should go to AwaitingContinuation
        assert!(
            matches!(result.new_state, ConvState::AwaitingContinuation { .. }),
            "Parent should enter AwaitingContinuation, got {:?}",
            result.new_state
        );

        // Should request continuation with rejected tools
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::BeginContinuation { request, message_id, .. }
                if request.operation_id == "test-req-id" && message_id == "test-req-id"
        )));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistMessage { .. } | Effect::PersistState)));

        assert!(
            result.effects.iter().any(|e| matches!(
                e,
                Effect::RequestContinuation { request }
                    if request.rejected_tool_calls.len() == 1
            )),
            "Parent should request continuation with rejected tools"
        );

        // Should NOT notify parent (it's not a sub-agent)
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "Parent conversation should NOT notify parent"
        );
    }

    #[test]
    fn test_subagent_text_only_response_is_implicit_completion() {
        use crate::state::ContextExhaustionBehavior;
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let subagent_ctx = ConvContext {
            mode_context: None,
            explore_bash: phoenix_core::domain::sm_state::ExploreBashCapability::Unavailable,
            conversation_id: "subagent-1".to_string(),
            root_conversation_id: "test-root".to_string(),
            execution_environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: PathBuf::from("/tmp"),
                },
            model_id: "test-model".to_string(),
            access_plan: Some("anthropic".to_string()),
            effort: None,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::ServiceTier::Standard,
            is_sub_agent: true,
            sub_agent_run_id: None,
            sub_agent_grace: false,
            context_window: 200_000,
            output_budget: 16_384,
            context_exhaustion_behavior: ContextExhaustionBehavior::IntentionallyUnhandled,
            max_turns: 0,
            mode: ModeKind::Managed,
            resource_scope: phoenix_core::work_scope::ResourceScopeKey::Work(
                phoenix_core::work_scope::WorkScopeId::new(),
            ),
            resource_authority: phoenix_core::work_scope::ResourceAuthority::Restricted,
            work_scope_worktree: None,
            tasks_dir_name: taskmd_core::constants::DEFAULT_TASKS_DIR_NAME.to_string(),
            llm_language: phoenix_core::llm_language::LlmLanguage::default(),
            persona: std::sync::Arc::new(None),
            profile: phoenix_core::domain::sm_state::RuntimeProfile::Ordinary,
        };

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &subagent_ctx,
            Event::LlmResponse {
                content: vec![ContentBlock::text("Here is my analysis of the codebase.")],
                tool_calls: vec![], // No tools — LLM didn't call submit_result
                end_turn: true,
                usage: Usage {
                    input_tokens: 5000,
                    output_tokens: 500,
                    reasoning_tokens: None,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
                request_id: "test-req-id".to_string(),
            },
        )
        .unwrap();

        // Should go to Completed, NOT Idle
        assert!(
            matches!(result.new_state, ConvState::Completed { .. }),
            "Sub-agent text-only response should go to Completed, got {:?}",
            result.new_state
        );

        // Should notify parent
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "Sub-agent should notify parent on implicit completion"
        );

        // Should NOT emit notify_agent_done (that's for parent conversations)
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyAgentDone)),
            "Sub-agent should NOT emit agent_done SSE event"
        );
    }

    #[test]
    fn coordinator_text_only_response_persists_without_filesystem() {
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let context = ConvContext::coordinator(
            "coordinator",
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &context,
            Event::LlmResponse {
                content: vec![ContentBlock::text("Global answer")],
                tool_calls: vec![],
                end_turn: true,
                usage: Usage::default(),
                request_id: "coordinator-response".into(),
            },
        )
        .expect("filesystem-free response");

        assert!(matches!(result.new_state, ConvState::Idle));
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::PersistMessage {
                display_data: None,
                ..
            }
        )));
    }

    #[test]
    fn coordinator_tool_response_checkpoints_without_filesystem() {
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let context = ConvContext::coordinator(
            "coordinator",
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &context,
            Event::LlmResponse {
                content: vec![
                    ContentBlock::text("I will inspect globally"),
                    ContentBlock::tool_use("think-1", "think", serde_json::json!({})),
                ],
                tool_calls: vec![test_tool_call("think-1")],
                end_turn: false,
                usage: Usage::default(),
                request_id: "coordinator-tool-response".into(),
            },
        )
        .expect("filesystem-free tool response");

        assert!(matches!(result.new_state, ConvState::ToolExecuting { .. }));
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::BroadcastAssistantMessage { message }
                if message.display_data.is_none()
        )));
    }

    #[test]
    fn coordinator_propose_task_is_a_normal_tool_call_without_filesystem() {
        use crate::state::{ProposeTaskInput, ToolInput};
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let context = ConvContext::coordinator(
            "coordinator",
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &context,
            Event::LlmResponse {
                content: vec![
                    ContentBlock::text("stale tool call"),
                    ContentBlock::tool_use(
                        "propose-1",
                        "propose_task",
                        serde_json::json!({"task_file": "tasks/12345-p1-ready--stale.md"}),
                    ),
                ],
                tool_calls: vec![ToolCall::new(
                    "propose-1",
                    ToolInput::ProposeTask(ProposeTaskInput {
                        task_file: "tasks/12345-p1-ready--stale.md".into(),
                    }),
                )],
                end_turn: false,
                usage: Usage::default(),
                request_id: "coordinator-propose".into(),
            },
        )
        .expect("filesystem-free stale tool response");

        assert!(matches!(result.new_state, ConvState::ToolExecuting { .. }));
    }

    #[test]
    fn test_parent_text_only_response_still_goes_idle() {
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let parent_ctx = test_context();

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &parent_ctx,
            Event::LlmResponse {
                content: vec![ContentBlock::text("Here is my response.")],
                tool_calls: vec![],
                end_turn: true,
                usage: Usage {
                    input_tokens: 5000,
                    output_tokens: 500,
                    reasoning_tokens: None,
                    cache_creation_tokens: 0,
                    cache_read_tokens: 0,
                },
                request_id: "test-req-id".to_string(),
            },
        )
        .unwrap();

        // Parent should still go to Idle
        assert!(
            matches!(result.new_state, ConvState::Idle),
            "Parent text-only response should go to Idle, got {:?}",
            result.new_state
        );

        // Should NOT notify parent (it IS the parent)
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "Parent should NOT have NotifyParent effect"
        );
    }

    #[test]
    fn test_subagent_llm_retries_exhausted_notifies_parent() {
        use crate::state::ContextExhaustionBehavior;

        let subagent_ctx = ConvContext {
            mode_context: None,
            explore_bash: phoenix_core::domain::sm_state::ExploreBashCapability::Unavailable,
            conversation_id: "subagent-1".to_string(),
            root_conversation_id: "test-root".to_string(),
            execution_environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: PathBuf::from("/tmp"),
                },
            model_id: "test-model".to_string(),
            access_plan: Some("anthropic".to_string()),
            effort: None,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::ServiceTier::Standard,
            is_sub_agent: true,
            sub_agent_run_id: None,
            sub_agent_grace: false,
            context_window: 200_000,
            output_budget: 16_384,
            context_exhaustion_behavior: ContextExhaustionBehavior::IntentionallyUnhandled,
            max_turns: 0,
            mode: ModeKind::Managed,
            resource_scope: phoenix_core::work_scope::ResourceScopeKey::Work(
                phoenix_core::work_scope::WorkScopeId::new(),
            ),
            resource_authority: phoenix_core::work_scope::ResourceAuthority::Restricted,
            work_scope_worktree: None,
            tasks_dir_name: taskmd_core::constants::DEFAULT_TASKS_DIR_NAME.to_string(),
            llm_language: phoenix_core::llm_language::LlmLanguage::default(),
            persona: std::sync::Arc::new(None),
            profile: phoenix_core::domain::sm_state::RuntimeProfile::Ordinary,
        };

        // attempt == MAX_RETRY_ATTEMPTS (3), retryable error → retries exhausted
        let result = transition(
            &ConvState::LlmRequesting { attempt: 3 },
            &subagent_ctx,
            Event::LlmError {
                message: "Request timeout".to_string(),
                error_kind: ErrorKind::Network, // retryable
                attempt: 3,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        // Sub-agent should go to Failed, NOT Error
        assert!(
            matches!(result.new_state, ConvState::Failed { .. }),
            "Sub-agent with exhausted retries should go to Failed, got {:?}",
            result.new_state
        );

        // Should notify parent
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "Sub-agent should notify parent when LLM retries are exhausted"
        );
    }

    #[test]
    fn test_subagent_llm_non_retryable_error_notifies_parent() {
        use crate::state::ContextExhaustionBehavior;

        let subagent_ctx = ConvContext {
            mode_context: None,
            explore_bash: phoenix_core::domain::sm_state::ExploreBashCapability::Unavailable,
            conversation_id: "subagent-1".to_string(),
            root_conversation_id: "test-root".to_string(),
            execution_environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: PathBuf::from("/tmp"),
                },
            model_id: "test-model".to_string(),
            access_plan: Some("anthropic".to_string()),
            effort: None,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::ServiceTier::Standard,
            is_sub_agent: true,
            sub_agent_run_id: None,
            sub_agent_grace: false,
            context_window: 200_000,
            output_budget: 16_384,
            context_exhaustion_behavior: ContextExhaustionBehavior::IntentionallyUnhandled,
            max_turns: 0,
            mode: ModeKind::Managed,
            resource_scope: phoenix_core::work_scope::ResourceScopeKey::Work(
                phoenix_core::work_scope::WorkScopeId::new(),
            ),
            resource_authority: phoenix_core::work_scope::ResourceAuthority::Restricted,
            work_scope_worktree: None,
            tasks_dir_name: taskmd_core::constants::DEFAULT_TASKS_DIR_NAME.to_string(),
            llm_language: phoenix_core::llm_language::LlmLanguage::default(),
            persona: std::sync::Arc::new(None),
            profile: phoenix_core::domain::sm_state::RuntimeProfile::Ordinary,
        };

        // Non-retryable error at attempt 1 → immediate failure
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &subagent_ctx,
            Event::LlmError {
                message: "Invalid API key".to_string(),
                error_kind: ErrorKind::Auth, // non-retryable
                attempt: 1,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        // Sub-agent should go to Failed, NOT Error
        assert!(
            matches!(result.new_state, ConvState::Failed { .. }),
            "Sub-agent with non-retryable error should go to Failed, got {:?}",
            result.new_state
        );

        // Should notify parent
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "Sub-agent should notify parent on non-retryable LLM error"
        );
    }

    /// REQ-PROJ-008 / REQ-PROJ-036 (SubAgentProposeTaskRejected): a sub-agent
    /// never has `propose_task` in its registry, but a stale/replayed sole
    /// `propose_task` call must be rejected in the state machine — surfaced as a
    /// tool error and the LLM re-requested — not stalled or routed to the
    /// executor's unreachable `run()` fallback.
    #[allow(clippy::too_many_lines)]
    #[test]
    fn test_subagent_sole_propose_task_rejected_not_stalled() {
        use crate::state::{ContextExhaustionBehavior, ProposeTaskInput, ToolInput};
        use phoenix_core::domain::db_schema::ToolOutcome;
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let subagent_ctx = ConvContext {
            mode_context: None,
            explore_bash: phoenix_core::domain::sm_state::ExploreBashCapability::Unavailable,
            conversation_id: "subagent-1".to_string(),
            root_conversation_id: "test-root".to_string(),
            execution_environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: PathBuf::from("/tmp"),
                },
            model_id: "test-model".to_string(),
            access_plan: Some("anthropic".to_string()),
            effort: None,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::ServiceTier::Standard,
            is_sub_agent: true,
            sub_agent_run_id: None,
            sub_agent_grace: false,
            context_window: 200_000,
            output_budget: 16_384,
            context_exhaustion_behavior: ContextExhaustionBehavior::IntentionallyUnhandled,
            max_turns: 0,
            mode: ModeKind::Managed,
            resource_scope: phoenix_core::work_scope::ResourceScopeKey::Work(
                phoenix_core::work_scope::WorkScopeId::new(),
            ),
            tasks_dir_name: taskmd_core::constants::DEFAULT_TASKS_DIR_NAME.to_string(),
            resource_authority: phoenix_core::work_scope::ResourceAuthority::Restricted,
            llm_language: phoenix_core::llm_language::LlmLanguage::default(),
            persona: std::sync::Arc::new(None),
            profile: phoenix_core::domain::sm_state::RuntimeProfile::Ordinary,
            work_scope_worktree: None,
        };

        let propose_tool = ToolCall::new(
            "tool-propose-1",
            ToolInput::ProposeTask(ProposeTaskInput {
                task_file: "tasks/12345-p1-ready--fix-the-bug.md".to_string(),
            }),
        );

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &subagent_ctx,
            Event::LlmResponse {
                content: vec![ContentBlock::ToolUse {
                    id: "tool-propose-1".to_string(),
                    name: "propose_task".to_string(),
                    input: serde_json::json!({
                        "task_file": "tasks/12345-p1-ready--fix-the-bug.md"
                    }),
                }],
                tool_calls: vec![propose_tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            },
        )
        .expect("sub-agent sole propose_task must produce Ok transition");

        // Re-request the LLM, not stall and not complete/fail.
        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "sub-agent sole propose_task must re-request the LLM, got {:?}",
            result.new_state
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "should have RequestLlm to feed the rejection back"
        );

        // The checkpoint's tool result is an error explaining the parent owns
        // task management — not the executor's "this is a bug" fallback.
        let checkpoint = result
            .effects
            .iter()
            // reason: selecting one Effect variant out of ~22; listing the rest just to
            // map them all to None would obscure the single variant of interest.
            .find_map(|e| {
                #[allow(clippy::wildcard_enum_match_arm)]
                match e {
                    Effect::PersistCheckpoint { data } => Some(data),
                    _ => None,
                }
            })
            .expect("should persist a tool-round checkpoint with the rejection");
        let CheckpointData::ToolRound(round) = checkpoint;
        let tool_results = round.results();
        assert_eq!(tool_results.len(), 1);
        match &tool_results[0]
            .finalized()
            .expect("rejected tool result is finalized")
            .outcome
        {
            ToolOutcome::Error { output, .. } => {
                assert!(
                    output.contains("parent"),
                    "rejection must explain task management is the parent's job, got: {output}"
                );
            }
            other @ (ToolOutcome::Success { .. }
            | ToolOutcome::TrustedInstructions { .. }
            | ToolOutcome::Cancelled { .. }) => {
                panic!("expected an error tool result, got {other:?}")
            }
        }
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::ExecuteTool { .. })),
            "must not dispatch the propose_task tool to the executor"
        );
    }

    #[test]
    fn timed_out_attempt_retries_without_accepting_another_turn() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::LlmError {
                message: "attempt deadline elapsed".to_string(),
                error_kind: ErrorKind::TimedOut,
                attempt: 1,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        assert_eq!(result.new_state, ConvState::LlmRequesting { attempt: 2 });
        assert!(result.effects.iter().any(|effect| matches!(
            effect,
            Effect::ScheduleRetry {
                attempt: 2,
                reason: LlmAttemptReason::TimedOut,
                ..
            }
        )));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistMessage { .. })));
    }

    #[test]
    fn output_exhaustion_stops_first_attempt_but_malformed_responses_retry() {
        for (kind, retries) in [
            (ErrorKind::OutputTokensExhausted, false),
            (ErrorKind::InvalidResponse, true),
        ] {
            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &test_context(),
                Event::LlmError {
                    message: "provider stopped".into(),
                    error_kind: kind,
                    attempt: 1,
                    recovery_in_progress: false,
                    observed_at: phoenix_time::utc_now(),
                    resets_at: None,
                    observation: None,
                },
            )
            .unwrap();
            assert_eq!(
                result
                    .effects
                    .iter()
                    .any(|e| matches!(e, Effect::ScheduleRetry { .. })),
                retries
            );
            if !retries {
                assert!(matches!(
                    result.new_state,
                    ConvState::Error {
                        error_kind: ErrorKind::OutputTokensExhausted,
                        ..
                    }
                ));
                assert!(ErrorKind::OutputTokensExhausted.is_user_resumable());
            }
        }
    }

    #[test]
    fn exhausted_timed_out_attempt_reaches_terminal_parent_error() {
        let result = transition(
            &ConvState::LlmRequesting {
                attempt: MAX_RETRY_ATTEMPTS,
            },
            &test_context(),
            Event::LlmError {
                message: "attempt deadline elapsed".to_string(),
                error_kind: ErrorKind::TimedOut,
                attempt: MAX_RETRY_ATTEMPTS,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        assert!(matches!(
            result.new_state,
            ConvState::Error {
                error_kind: ErrorKind::TimedOut,
                ..
            }
        ));
        assert!(result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistState)));
        assert!(!result
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::ScheduleRetry { .. })));
    }

    #[test]
    fn test_parent_llm_retries_exhausted_still_goes_to_error() {
        let parent_ctx = test_context();

        let result = transition(
            &ConvState::LlmRequesting { attempt: 3 },
            &parent_ctx,
            Event::LlmError {
                message: "Request timeout".to_string(),
                error_kind: ErrorKind::Network,
                attempt: 3,
                recovery_in_progress: false,
                observed_at: phoenix_time::utc_now(),
                resets_at: None,
                observation: None,
            },
        )
        .unwrap();

        // Parent should still go to Error (user can retry)
        assert!(
            matches!(result.new_state, ConvState::Error { .. }),
            "Parent with exhausted retries should go to Error, got {:?}",
            result.new_state
        );

        // Should NOT notify parent
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. })),
            "Parent should NOT have NotifyParent effect"
        );
    }

    // ========================================================================
    // Ask User Question Tests (REQ-AUQ-001)
    // ========================================================================

    fn make_ask_user_question_tool_call(tool_id: &str) -> ToolCall {
        use crate::state::{AskUserQuestionInput, QuestionOption, ToolInput, UserQuestion};
        ToolCall::new(
            tool_id,
            ToolInput::AskUserQuestion(AskUserQuestionInput {
                questions: vec![UserQuestion {
                    question: "Which library?".to_string(),
                    header: "Dependencies".to_string(),
                    options: vec![
                        QuestionOption {
                            label: "lodash".to_string(),
                            description: None,
                            preview: None,
                        },
                        QuestionOption {
                            label: "ramda".to_string(),
                            description: None,
                            preview: None,
                        },
                    ],
                    multi_select: false,
                }],
                metadata: None,
            }),
        )
    }

    #[test]
    fn test_llm_response_with_ask_user_question_goes_to_awaiting() {
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let ctx = test_context();
        let tool = make_ask_user_question_tool_call("tool-auq-1");

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &ctx,
            Event::LlmResponse {
                content: vec![
                    ContentBlock::text("Let me ask you something"),
                    ContentBlock::ToolUse {
                        id: "tool-auq-1".to_string(),
                        name: "ask_user_question".to_string(),
                        input: serde_json::json!({}),
                    },
                ],
                tool_calls: vec![tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            },
        )
        .unwrap();

        assert!(
            matches!(
                &result.new_state,
                ConvState::AwaitingUserResponse { ask_message_id: Some(id), .. } if id == "test-req-id"
            ),
            "Should await the persisted asking message, got {:?}",
            result.new_state
        );

        // Should have PersistCheckpoint + PersistState
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistCheckpoint { .. })),
            "Should have PersistCheckpoint effect"
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistState)),
            "Should have PersistState effect"
        );
    }

    #[test]
    fn named_coordinator_cannot_open_a_question_panel_before_tool_admission() {
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let context = ConvContext::named_coordinator(
            "named",
            "mock",
            40_000,
            1_000,
            None,
            "Use approved tools only.".into(),
        );
        let tool = make_ask_user_question_tool_call("unsolicited-question");
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &context,
            Event::LlmResponse {
                content: vec![ContentBlock::tool_use(
                    &tool.id,
                    "ask_user_question",
                    tool.input.to_value(),
                )],
                tool_calls: vec![tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "named-round".into(),
            },
        )
        .unwrap();
        // Keep the call in normal preparation, where missing admission produces EUNAVAIL.
        assert!(matches!(result.new_state, ConvState::ToolExecuting { .. }));
    }

    #[test]
    #[allow(clippy::too_many_lines)] // Exercise successive question identities and stale responses together.
    fn question_request_identity_is_fresh_and_rejects_stale_actions() {
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let create_wait = || {
            transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &test_context(),
                Event::LlmResponse {
                    content: vec![ContentBlock::ToolUse {
                        id: "reused-provider-tool-id".into(),
                        name: "ask_user_question".into(),
                        input: serde_json::json!({}),
                    }],
                    tool_calls: vec![make_ask_user_question_tool_call("reused-provider-tool-id")],
                    end_turn: false,
                    usage: Usage::default(),
                    request_id: "llm-request".into(),
                },
            )
            .unwrap()
            .new_state
        };

        let q1 = create_wait();
        let q2 = create_wait();
        let ConvState::AwaitingUserResponse {
            request_authority: q1_authority,
            tool_use_id: q1_tool_id,
            ..
        } = q1
        else {
            panic!("first call must create an identified wait");
        };
        let ConvState::AwaitingUserResponse {
            request_authority: q2_authority,
            tool_use_id: q2_tool_id,
            ..
        } = &q2
        else {
            panic!("second call must create an identified wait");
        };
        let q1_id = q1_authority.request_id().unwrap().clone();
        let q2_id = q2_authority.request_id().unwrap();
        assert!(!q1_id.as_str().is_empty());
        assert_ne!(&q1_id, q2_id);
        assert_eq!(q1_tool_id, *q2_tool_id);

        let mut answers = std::collections::HashMap::new();
        answers.insert("Which library?".into(), "lodash".into());
        assert!(matches!(
            transition(
                &q2,
                &test_context(),
                Event::UserQuestionResponse {
                    source: None,
                    request_id: Some(q1_id.clone()),
                    answers: answers.clone(),
                    annotations: None,
                },
            ),
            Err(TransitionError::InvalidTransition { .. })
        ));
        assert!(matches!(
            transition(
                &q2,
                &test_context(),
                Event::UserQuestionDismissed {
                    request_id: Some(q1_id),
                },
            ),
            Err(TransitionError::InvalidTransition { .. })
        ));
        let answered = transition(
            &q2,
            &test_context(),
            Event::UserQuestionResponse {
                source: Some(phoenix_core::domain::sm_event::QuestionAnswerSource {
                    message_id: "slack-answer-input".into(),
                    origin: phoenix_core::domain::db_schema::InputOrigin::SlackGateway {
                        request_id: "slack-answer-request".into(),
                    },
                }),
                request_id: Some(q2_id.clone()),
                answers,
                annotations: None,
            },
        )
        .unwrap();
        assert!(answered.effects.iter().any(|effect|matches!(effect,Effect::SettleQuestion {message_id,settlement:QuestionSettlement::Answered {origin:phoenix_core::domain::db_schema::InputOrigin::SlackGateway {request_id},..},..} if message_id=="slack-answer-input" && request_id=="slack-answer-request")));
        assert!(matches!(
            answered.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        assert!(transition(
            &answered.new_state,
            &test_context(),
            Event::UserQuestionDismissed {
                request_id: Some(q2_id.clone()),
            },
        )
        .is_err());
        assert!(transition(
            &q2,
            &test_context(),
            Event::UserQuestionResponse {
                source: None,
                request_id: None,
                answers: std::collections::HashMap::new(),
                annotations: None,
            },
        )
        .is_err());
    }

    #[test]
    fn test_ask_user_question_must_be_only_tool() {
        use crate::state::ToolInput;
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let ctx = test_context();
        let auq_tool = make_ask_user_question_tool_call("tool-auq-1");
        let bash_tool = ToolCall::new(
            "tool-bash-1",
            ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                "echo test",
            )),
        );

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &ctx,
            Event::LlmResponse {
                content: vec![
                    ContentBlock::ToolUse {
                        id: "tool-auq-1".to_string(),
                        name: "ask_user_question".to_string(),
                        input: serde_json::json!({}),
                    },
                    ContentBlock::ToolUse {
                        id: "tool-bash-1".to_string(),
                        name: "bash".to_string(),
                        input: serde_json::json!({"op": "run", "cmd": "echo test"}),
                    },
                ],
                tool_calls: vec![auq_tool, bash_tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            },
        );

        let result = result.expect("Should produce Ok transition");
        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "Should transition back to LlmRequesting when ask_user_question mixed with other tools, got {:?}",
            result.new_state
        );
        // All tool calls should have error results in the checkpoint
        let has_checkpoint = result
            .effects
            .iter()
            .any(|e| matches!(e, Effect::PersistCheckpoint { .. }));
        assert!(
            has_checkpoint,
            "Should have PersistCheckpoint with error results"
        );
        // Should re-request the LLM
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "Should have RequestLlm effect to feed errors back"
        );
    }

    #[test]
    fn test_self_close_must_be_only_tool() {
        use crate::state::ToolInput;
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let ctx = test_context();
        let close_tool = ToolCall::new(
            "tool-close-1",
            ToolInput::Unknown {
                name: SELF_CLOSE_TOOL_NAME.to_string(),
                input: serde_json::json!({}),
            },
        );
        let bash_tool = ToolCall::new(
            "tool-bash-1",
            ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                "echo test",
            )),
        );

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &ctx,
            Event::LlmResponse {
                content: vec![
                    ContentBlock::ToolUse {
                        id: "tool-close-1".to_string(),
                        name: SELF_CLOSE_TOOL_NAME.to_string(),
                        input: serde_json::json!({}),
                    },
                    ContentBlock::ToolUse {
                        id: "tool-bash-1".to_string(),
                        name: "bash".to_string(),
                        input: serde_json::json!({"op": "run", "cmd": "echo test"}),
                    },
                ],
                tool_calls: vec![close_tool, bash_tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            },
        )
        .expect("Should produce Ok transition");

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "mixed self-close must re-request the LLM without running tools, got {:?}",
            result.new_state
        );
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::ExecuteTool { .. })),
            "no tool may run when self-close is mixed with other calls"
        );
        let checkpoint = result
            .effects
            .iter()
            .find_map(|e| {
                if let Effect::PersistCheckpoint { data } = e {
                    Some(format!("{data:?}"))
                } else {
                    None
                }
            })
            .expect("checkpoint with error results");
        assert_eq!(
            checkpoint
                .matches("must be the only tool in response")
                .count(),
            2,
            "both calls get the rejection: {checkpoint}"
        );
    }

    #[test]
    fn test_coordinator_close_conversation_may_be_mixed() {
        use crate::state::ToolInput;
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let mut ctx = test_context();
        ctx.profile = phoenix_core::domain::sm_state::RuntimeProfile::Ember;
        let calls = vec![
            ToolCall::new(
                "tool-close-1",
                ToolInput::Unknown {
                    name: SELF_CLOSE_TOOL_NAME.to_string(),
                    input: serde_json::json!({"product_conversation_id": "p"}),
                },
            ),
            ToolCall::new(
                "tool-think-1",
                ToolInput::Unknown {
                    name: "other".to_string(),
                    input: serde_json::json!({}),
                },
            ),
        ];
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &ctx,
            Event::LlmResponse {
                content: vec![
                    ContentBlock::ToolUse {
                        id: "tool-close-1".to_string(),
                        name: SELF_CLOSE_TOOL_NAME.to_string(),
                        input: serde_json::json!({"product_conversation_id": "p"}),
                    },
                    ContentBlock::ToolUse {
                        id: "tool-think-1".to_string(),
                        name: "other".to_string(),
                        input: serde_json::json!({}),
                    },
                ],
                tool_calls: calls,
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            },
        )
        .expect("Should produce Ok transition");
        assert!(
            !matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "Coordinator close_conversation targets another conversation and is not exclusive"
        );
    }

    #[test]
    fn test_propose_task_must_be_only_tool() {
        use crate::state::{ProposeTaskInput, ToolInput};
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let ctx = test_context();
        let propose_tool = ToolCall::new(
            "tool-propose-1",
            ToolInput::ProposeTask(ProposeTaskInput {
                task_file: "tasks/12345-p1-ready--fix-the-bug.md".to_string(),
            }),
        );
        let bash_tool = ToolCall::new(
            "tool-bash-1",
            ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                "echo test",
            )),
        );

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &ctx,
            Event::LlmResponse {
                content: vec![
                    ContentBlock::ToolUse {
                        id: "tool-propose-1".to_string(),
                        name: "propose_task".to_string(),
                        input: serde_json::json!({
                            "title": "Fix the bug",
                            "priority": "p1",
                            "plan": "Step 1: Do the thing"
                        }),
                    },
                    ContentBlock::ToolUse {
                        id: "tool-bash-1".to_string(),
                        name: "bash".to_string(),
                        input: serde_json::json!({"op": "run", "cmd": "echo test"}),
                    },
                ],
                tool_calls: vec![propose_tool, bash_tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            },
        );

        let result = result.expect("Should produce Ok transition");
        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "Should transition back to LlmRequesting when propose_task mixed with other tools, got {:?}",
            result.new_state
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistCheckpoint { .. })),
            "Should have PersistCheckpoint with error results"
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "Should have RequestLlm effect to feed errors back"
        );
    }

    /// Task 13018 follow-up: a `propose_task` whose payload failed to
    /// deserialise (`ToolInput::Malformed{name: "propose_task", ...}`) must
    /// be intercepted in the typed approval flow — the serde error is
    /// surfaced as a `tool_result` and the LLM is re-requested. Without this
    /// interception the malformed call would fall through to the executor
    /// where `propose_task`'s fallback `run()` returns a generic error, hiding
    /// the precise serde diagnostic and skipping the typed approval path.
    #[test]
    fn test_malformed_propose_task_surfaces_serde_error_to_llm() {
        use crate::state::ToolInput;
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let ctx = test_context();
        // Construct via from_name_and_value so we exercise the same path the
        // runtime takes when parsing an LLM tool call with a bad payload.
        let bad_payload = serde_json::json!({"unexpected": "shape"});
        let parsed = ToolInput::from_name_and_value("propose_task", bad_payload.clone());
        assert!(
            matches!(parsed, ToolInput::Malformed { .. }),
            "test setup: expected Malformed, got {parsed:?}"
        );
        let propose_tool = ToolCall::new("tool-propose-1", parsed);

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &ctx,
            Event::LlmResponse {
                content: vec![ContentBlock::ToolUse {
                    id: "tool-propose-1".to_string(),
                    name: "propose_task".to_string(),
                    input: bad_payload,
                }],
                tool_calls: vec![propose_tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            },
        )
        .expect("transition must succeed");

        // The structural backstop: a malformed propose_task neither falls
        // through to ToolExecuting (executor dispatch) nor advances to the
        // approval state — it goes back to LlmRequesting with a tool_result
        // error in the persisted checkpoint.
        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "malformed propose_task must re-request the LLM, got {:?}",
            result.new_state
        );
        assert!(
            !matches!(result.new_state, ConvState::ToolExecuting { .. }),
            "malformed propose_task must not fall through to ToolExecuting"
        );
        assert!(
            !matches!(result.new_state, ConvState::AwaitingTaskApproval { .. }),
            "malformed propose_task must not enter the approval state"
        );

        let has_checkpoint = result
            .effects
            .iter()
            .any(|e| matches!(e, Effect::PersistCheckpoint { .. }));
        assert!(
            has_checkpoint,
            "must persist a tool_result checkpoint with the serde error"
        );
        let has_request_llm = result
            .effects
            .iter()
            .any(|e| matches!(e, Effect::RequestLlm));
        assert!(has_request_llm, "must re-request the LLM");
    }

    /// Task 13018 follow-up: same structural backstop for `ask_user_question`.
    #[test]
    fn test_malformed_ask_user_question_surfaces_serde_error_to_llm() {
        use crate::state::ToolInput;
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        let ctx = test_context();
        let bad_payload = serde_json::json!({"questions": "not-an-array"});
        let parsed = ToolInput::from_name_and_value("ask_user_question", bad_payload.clone());
        assert!(
            matches!(parsed, ToolInput::Malformed { .. }),
            "test setup: expected Malformed, got {parsed:?}"
        );
        let auq_tool = ToolCall::new("tool-auq-1", parsed);

        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &ctx,
            Event::LlmResponse {
                content: vec![ContentBlock::ToolUse {
                    id: "tool-auq-1".to_string(),
                    name: "ask_user_question".to_string(),
                    input: bad_payload,
                }],
                tool_calls: vec![auq_tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            },
        )
        .expect("transition must succeed");

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "malformed ask_user_question must re-request the LLM, got {:?}",
            result.new_state
        );
        assert!(
            !matches!(result.new_state, ConvState::ToolExecuting { .. }),
            "malformed ask_user_question must not fall through to ToolExecuting"
        );
        assert!(
            !matches!(result.new_state, ConvState::AwaitingUserResponse { .. }),
            "malformed ask_user_question must not enter the awaiting-response state"
        );

        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistCheckpoint { .. })),
            "must persist a tool_result checkpoint with the serde error"
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "must re-request the LLM"
        );
    }

    #[test]
    fn test_awaiting_user_response_with_answer_goes_to_llm_requesting() {
        use crate::state::UserQuestion;

        let request_authority = phoenix_core::domain::sm_state::QuestionRequestAuthority::new();
        let request_id = request_authority.request_id().unwrap().clone();
        let state = ConvState::AwaitingUserResponse {
            ask_message_id: Some("ask-message".to_string()),
            questions: vec![UserQuestion {
                question: "Which library?".to_string(),
                header: "Dependencies".to_string(),
                options: vec![],
                multi_select: false,
            }],
            tool_use_id: "tool-auq-1".to_string(),
            request_authority,
        };

        let mut answers = std::collections::HashMap::new();
        answers.insert("Which library?".to_string(), "lodash".to_string());

        let result = transition(
            &state,
            &test_context(),
            Event::UserQuestionResponse {
                source: None,
                request_id: Some(request_id),
                answers,
                annotations: None,
            },
        )
        .unwrap();

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { attempt: 1 }),
            "Should go to LlmRequesting, got {:?}",
            result.new_state
        );

        // User answers are persisted with explicit user-input provenance.
        assert!(
            result.effects.iter().any(|e| matches!(
                e,
                Effect::SettleQuestion { ask, settlement: QuestionSettlement::Answered { .. }, .. }
                    if ask.message_id.as_deref() == Some("ask-message")
                        && ask.tool_use_id == "tool-auq-1"
            )),
            "the answer input resolves the ask: {:?}",
            result.effects
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "Should have RequestLlm effect"
        );
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "Checks answer formatting and origin across all senders"
    )]
    fn question_answers_preserve_origin_and_attribute_only_coordinators() {
        use phoenix_core::domain::db_schema::{InputOrigin, MessageContent, SourceToolCall};
        use phoenix_core::domain::instance_identity::InstanceId;
        use phoenix_core::domain::product_conversation::ProductConversationId;
        use phoenix_core::domain::sm_event::QuestionAnswerSource;
        use phoenix_core::domain::sm_state::{QuestionAnnotation, QuestionOption, UserQuestion};
        use std::collections::HashMap;

        let request_authority = phoenix_core::domain::sm_state::QuestionRequestAuthority::new();
        let request_id = request_authority.request_id().unwrap().clone();
        let state = ConvState::AwaitingUserResponse {
            ask_message_id: Some("ask-message".into()),
            questions: vec![UserQuestion {
                question: "Which library?".into(),
                header: "Dependencies".into(),
                options: vec![QuestionOption {
                    label: "lodash".into(),
                    description: None,
                    preview: Some("preview from the selected option\nsecond preview line".into()),
                }],
                multi_select: false,
            }],
            tool_use_id: "tool-auq-1".into(),
            request_authority,
        };
        let answers = HashMap::from([("Which library?".into(), "lodash".into())]);
        let annotations = HashMap::from([(
            "Which library?".into(),
            QuestionAnnotation {
                preview: None,
                notes: Some("after CI\nkeep dates".into()),
                ..Default::default()
            },
        )]);
        let product = ProductConversationId::parse("source-product").unwrap();
        let instance_id = InstanceId::new();
        let source_call = Some(Box::new(SourceToolCall {
            message_id: "source-message".into(),
            tool_use_id: "source-tool".into(),
        }));
        let cases = [
            (
                "local Coordinator",
                Some(InputOrigin::InternalConversation {
                    product_conversation_id: product.clone(),
                    transcript_id: "local-transcript".into(),
                    source_call: source_call.clone(),
                }),
                true,
            ),
            (
                "remote Coordinator",
                Some(InputOrigin::RemoteCoordinator {
                    instance_id,
                    product_conversation_id: product.clone(),
                    transcript_id: "remote-transcript".into(),
                    source_call: source_call.clone(),
                }),
                true,
            ),
            ("user API", Some(InputOrigin::UserApi), false),
            ("implicit user API", None, false),
            (
                "remote conversation",
                Some(InputOrigin::RemoteConversation {
                    instance_id,
                    product_conversation_id: product,
                    transcript_id: "remote-transcript".into(),
                    source_call,
                }),
                false,
            ),
            (
                "remote API",
                Some(InputOrigin::RemoteApi { instance_id }),
                false,
            ),
        ];

        for (label, origin, is_coordinator) in cases {
            let result = transition(
                &state,
                &test_context(),
                Event::UserQuestionResponse {
                    source: origin.clone().map(|origin| QuestionAnswerSource {
                        message_id: "answer".into(),
                        origin,
                    }),
                    request_id: Some(request_id.clone()),
                    answers: answers.clone(),
                    annotations: Some(annotations.clone()),
                },
            )
            .unwrap();

            assert!(
                matches!(result.new_state, ConvState::LlmRequesting { attempt: 1 }),
                "{label}"
            );
            assert!(
                result
                    .effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::RequestLlm)),
                "{label}"
            );
            let (ask, message_id, content, persisted_origin) = result
                .effects
                .iter()
                .find_map(|effect| {
                    if let Effect::SettleQuestion {
                        ask,
                        message_id,
                        settlement: QuestionSettlement::Answered { content, origin },
                    } = effect
                    {
                        Some((ask, message_id, content, origin))
                    } else {
                        None
                    }
                })
                .expect("answer is settled");
            assert_eq!(ask.message_id.as_deref(), Some("ask-message"), "{label}");
            assert_eq!(ask.tool_use_id, "tool-auq-1", "{label}");
            assert_eq!(
                ask.request_authority.request_id(),
                Some(&request_id),
                "{label}"
            );
            if origin.is_some() {
                assert_eq!(message_id, "answer", "{label}");
            } else {
                assert!(!message_id.is_empty(), "{label}");
            }
            assert_eq!(
                persisted_origin,
                &origin.unwrap_or(InputOrigin::UserApi),
                "{label}"
            );
            let (intro, preset_line, note_line, footer) = if is_coordinator {
                (
                    "The Coordinator answered your questions for the user:",
                    "Coordinator selected preset: \"lodash\"",
                    "Coordinator-written note: after CI\nkeep dates",
                    "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only Coordinator-written answers and notes are the Coordinator's own words.",
                )
            } else {
                (
                    "Here are my answers:",
                    "User selected preset: \"lodash\"",
                    "User-written note: after CI\nkeep dates",
                    "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only user-written answers and notes are the user's own words.",
                )
            };
            assert_eq!(
                content,
                &MessageContent::user(format!(
                    "{intro}\nAgent question (Dependencies): \"Which library?\"\n{preset_line}\nAgent-authored option preview:\npreview from the selected option\nsecond preview line\n{note_line}\n\n{footer}"
                )),
                "{label}"
            );
        }
    }

    #[test]
    fn test_awaiting_user_response_dismisses_without_resuming_llm() {
        use crate::state::UserQuestion;

        let request_authority = phoenix_core::domain::sm_state::QuestionRequestAuthority::new();
        let request_id = request_authority.request_id().unwrap().clone();
        let state = ConvState::AwaitingUserResponse {
            ask_message_id: Some("ask-message".to_string()),
            questions: vec![UserQuestion {
                question: "Which library?".to_string(),
                header: "Dependencies".to_string(),
                options: vec![],
                multi_select: false,
            }],
            tool_use_id: "tool-auq-1".to_string(),
            request_authority,
        };

        let result = transition(
            &state,
            &test_context(),
            Event::UserQuestionDismissed {
                request_id: Some(request_id),
            },
        )
        .unwrap();

        assert!(
            matches!(result.new_state, ConvState::Idle),
            "Dismiss should return to Idle so the user can type a message, got {:?}",
            result.new_state
        );

        assert!(
            result.effects.iter().any(|e| matches!(
                e,
                Effect::SettleQuestion { ask, settlement: QuestionSettlement::Dismissed { .. }, .. }
                    if ask.message_id.as_deref() == Some("ask-message")
                        && ask.tool_use_id == "tool-auq-1"
            )),
            "the dismissal marker resolves the ask: {:?}",
            result.effects
        );

        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistMessage { .. })),
            "Dismiss must not persist an implicit answer or proceed instruction"
        );

        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "Dismiss must not request the LLM on its own"
        );

        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistState)),
            "Dismiss should persist the Idle state"
        );
    }

    #[test]
    fn test_awaiting_user_response_rejects_user_message() {
        use crate::state::UserQuestion;

        let state = ConvState::AwaitingUserResponse {
            ask_message_id: None,
            questions: vec![UserQuestion {
                question: "Which library?".to_string(),
                header: "Dependencies".to_string(),
                options: vec![],
                multi_select: false,
            }],
            tool_use_id: "tool-auq-1".to_string(),
            request_authority: phoenix_core::domain::sm_state::QuestionRequestAuthority::new(),
        };

        let result = transition(
            &state,
            &test_context(),
            Event::UserMessage {
                text: "hello".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "msg-1".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
        );

        assert!(
            matches!(result, Err(TransitionError::AwaitingUserResponse)),
            "Should reject user messages with AwaitingUserResponse error, got {result:?}"
        );
    }

    #[test]
    fn test_user_message_after_question_dismissal_resumes_agent() {
        use crate::state::UserQuestion;

        let request_authority = phoenix_core::domain::sm_state::QuestionRequestAuthority::new();
        let request_id = request_authority.request_id().unwrap().clone();
        let state = ConvState::AwaitingUserResponse {
            ask_message_id: None,
            questions: vec![UserQuestion {
                question: "Which library?".to_string(),
                header: "Dependencies".to_string(),
                options: vec![],
                multi_select: false,
            }],
            tool_use_id: "tool-auq-1".to_string(),
            request_authority,
        };

        let dismissed = transition(
            &state,
            &test_context(),
            Event::UserQuestionDismissed {
                request_id: Some(request_id),
            },
        )
        .unwrap();

        let result = transition(
            &dismissed.new_state,
            &test_context(),
            Event::UserMessage {
                text: "Use lodash.".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "msg-1".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .unwrap();

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { attempt: 1 }),
            "Free-form user message after dismiss should resume the agent, got {:?}",
            result.new_state
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistMessage { .. })),
            "Free-form message should be persisted explicitly"
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "Free-form message should request LLM"
        );
    }

    /// Race scenario: SSE-stream connect triggers `should_auto_continue`,
    /// state moves Idle -> `LlmRequesting` before the client receives the
    /// state change. User clicks "trigger continuation" against the stale
    /// Idle UI. The state machine must absorb the event, not surface it as
    /// an `InvalidTransition` error to the user.
    #[test]
    fn user_trigger_continuation_in_llm_requesting_is_absorbed() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 1 },
            &test_context(),
            Event::UserTriggerContinuation {
                operation_id: "test-continuation-op".to_string(),
            },
        )
        .expect("absorb, not error");

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { attempt: 1 }),
            "state must not change when absorbing, got {:?}",
            result.new_state
        );
        assert!(
            result.effects.is_empty(),
            "absorb arm must produce no effects, got {} effects",
            result.effects.len()
        );
    }

    #[test]
    fn user_trigger_continuation_in_tool_executing_is_absorbed() {
        use crate::state::{AssistantMessage, ToolCall, ToolInput};

        let state = ConvState::ToolExecuting {
            current_tool: ToolCall::new(
                "tool-1",
                ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run("echo")),
            ),
            remaining_tools: vec![],
            completed_results: vec![],
            pending_sub_agents: vec![],
            assistant_message: AssistantMessage::default(),
        };

        let result = transition(
            &state,
            &test_context(),
            Event::UserTriggerContinuation {
                operation_id: "test-continuation-op".to_string(),
            },
        )
        .expect("absorb, not error");

        assert!(matches!(result.new_state, ConvState::ToolExecuting { .. }));
        assert!(result.effects.is_empty());
    }

    #[test]
    fn user_trigger_continuation_in_awaiting_continuation_is_absorbed() {
        // Already summarizing — clicking again is a redundant intent, not
        // an invalid one.
        let state = ConvState::AwaitingContinuation {
            request: ContinuationSummaryRequest {
                operation_id: "test-continuation-op".to_string(),
                rejected_tool_calls: vec![],
                attempt: 1,
            },
        };

        let result = transition(
            &state,
            &test_context(),
            Event::UserTriggerContinuation {
                operation_id: "test-continuation-op".to_string(),
            },
        )
        .expect("absorb, not error");

        assert!(matches!(
            result.new_state,
            ConvState::AwaitingContinuation { request } if request.attempt == 1
        ));
        assert!(result.effects.is_empty());
    }

    #[test]
    fn check_user_message_acceptable_idle_ok() {
        assert!(check_user_message_acceptable(&ConvState::Idle).is_ok());
    }

    #[test]
    fn prompt_rejection_accepts_a_fresh_user_turn() {
        let state = ConvState::Error {
            message: "invalid_prompt".to_string(),
            error_kind: ErrorKind::PromptRejected,
            resets_at: None,
        };

        assert!(check_user_message_acceptable(&state).is_ok());
        let result = transition(
            &state,
            &test_context(),
            Event::UserMessage {
                text: "revised request".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "recovery-message".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .expect("prompt rejection must remain recoverable in place");
        assert!(matches!(
            result.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
    }

    #[test]
    fn persisted_invalid_request_accepts_manual_recovery_without_replaying_tools() {
        let state: ConvState = serde_json::from_str(
            r#"{"type":"error","message":"Bad request (400): The access_programs parameter is not enabled for this organization.","error_kind":"invalid_request"}"#,
        )
        .unwrap();
        assert!(check_user_message_acceptable(&state).is_ok());

        let resumed = transition(
            &state,
            &test_context(),
            Event::UserMessage {
                text: "continue".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "recovery-message".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .unwrap();
        assert!(matches!(
            resumed.new_state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        assert_eq!(
            resumed
                .effects
                .iter()
                .filter(|effect| matches!(effect, Effect::RequestLlm))
                .count(),
            1
        );
        assert!(!resumed
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::ExecuteTool { .. })));

        let dismissed = transition(&state, &test_context(), Event::DismissError).unwrap();
        assert_eq!(dismissed.new_state, ConvState::Idle);
        assert!(dismissed
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::PersistState)));
        assert!(!dismissed
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::RequestLlm)));
    }

    #[test]
    fn non_resumable_error_rejects_a_hidden_chat_post() {
        let state = ConvState::Error {
            message: "content filtered".to_string(),
            error_kind: ErrorKind::ContentFilter,
            resets_at: None,
        };

        let err = check_user_message_acceptable(&state).expect_err("must reject");
        assert!(matches!(err, TransitionError::NonResumableError));
    }

    #[test]
    fn check_user_message_acceptable_context_exhausted_returns_typed_error() {
        let state = ConvState::ContextExhausted {
            summary: "summary".to_string(),
        };
        let err = check_user_message_acceptable(&state).expect_err("must reject");
        assert!(matches!(err, TransitionError::ContextExhausted));
    }

    #[test]
    fn check_user_message_acceptable_terminal_returns_typed_error() {
        let err = check_user_message_acceptable(&ConvState::Terminal).expect_err("must reject");
        assert!(matches!(err, TransitionError::ConversationTerminal));
    }

    #[test]
    fn check_user_message_acceptable_busy_returns_agent_busy() {
        let err = check_user_message_acceptable(&ConvState::LlmRequesting { attempt: 1 })
            .expect_err("must reject");
        assert!(matches!(err, TransitionError::AgentBusy));
    }

    #[test]
    fn user_trigger_continuation_from_idle_still_starts_continuation() {
        // Regression guard: the absorb arm must not steal the Idle path,
        // which is the actual user-initiated continuation flow.
        let result = transition(
            &ConvState::Idle,
            &test_context(),
            Event::UserTriggerContinuation {
                operation_id: "test-continuation-op".to_string(),
            },
        )
        .expect("Idle path should succeed");

        assert!(
            matches!(
                result.new_state,
                ConvState::AwaitingContinuation { ref request } if request.attempt == 1
            ),
            "Idle + UserTriggerContinuation must enter AwaitingContinuation, got {:?}",
            result.new_state
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestContinuation { .. })),
            "Idle path must fire RequestContinuation effect"
        );
    }

    // ============================================================================
    // SteerDrainedUserMessages transition tests
    // ============================================================================

    fn mk_steer_entry(id: &str, text: &str) -> crate::event::SteerEntry {
        crate::event::SteerEntry {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            text: text.to_string(),
            llm_text: None,
            images: vec![],
            files: vec![],
            message_id: id.to_string(),
            user_agent: None,
            skill_invocation: None,
        }
    }

    #[test]
    fn steer_drained_from_idle_persists_all_and_transitions() {
        let entries = vec![
            mk_steer_entry("m1", "first"),
            mk_steer_entry("m2", "second"),
            mk_steer_entry("m3", "third"),
        ];

        let result = transition(
            &ConvState::Idle,
            &test_context(),
            Event::SteerDrainedUserMessages { entries },
        )
        .expect("Idle + SteerDrainedUserMessages must succeed");

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { attempt: 1 }),
            "must enter LlmRequesting attempt=1, got {:?}",
            result.new_state
        );

        assert_eq!(result.effects.len(), 1);
        let Effect::CommitSteeringDrain {
            messages,
            post_commit,
        } = &result.effects[0]
        else {
            panic!("drain must be represented by one atomic effect")
        };
        assert_eq!(
            messages
                .iter()
                .map(|message| message.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["m1", "m2", "m3"]
        );
        assert_eq!(
            *post_commit,
            crate::effect::SteeringDrainPostCommit::StartLlmAndNotifyState
        );
    }

    #[test]
    fn steer_drained_from_llm_requesting_persists_no_request_llm() {
        let entries = vec![
            mk_steer_entry("m1", "first"),
            mk_steer_entry("m2", "second"),
        ];

        let result = transition(
            &ConvState::LlmRequesting { attempt: 2 },
            &test_context(),
            Event::SteerDrainedUserMessages { entries },
        )
        .expect("LlmRequesting + SteerDrainedUserMessages must succeed");

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { attempt: 2 }),
            "attempt count must be preserved, got {:?}",
            result.new_state
        );

        assert_eq!(result.effects.len(), 1);
        let Effect::CommitSteeringDrain {
            messages,
            post_commit,
        } = &result.effects[0]
        else {
            panic!("drain must be represented by one atomic effect")
        };
        assert_eq!(
            messages
                .iter()
                .map(|message| message.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["m1", "m2"]
        );
        assert_eq!(
            *post_commit,
            crate::effect::SteeringDrainPostCommit::ContinueExistingLlm
        );
    }

    #[test]
    fn steer_drained_from_tool_executing_rejected() {
        use crate::state::{AssistantMessage, ToolCall, ToolInput};

        let state = ConvState::ToolExecuting {
            current_tool: ToolCall::new(
                "tool-1",
                ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run("echo")),
            ),
            remaining_tools: vec![],
            completed_results: vec![],
            pending_sub_agents: vec![],
            assistant_message: AssistantMessage::default(),
        };

        let result = transition(
            &state,
            &test_context(),
            Event::SteerDrainedUserMessages {
                entries: vec![mk_steer_entry("m1", "x")],
            },
        );

        assert!(
            matches!(result, Err(TransitionError::AgentBusy)),
            "ToolExecuting must reject SteerDrainedUserMessages with AgentBusy, got {result:?}"
        );
    }

    #[test]
    fn steer_drained_from_terminal_rejected_or_absorbed() {
        // Terminal state has a catch-all absorbing arm in transition_parent
        // (matches the existing behavior for other events). Confirm it does NOT
        // mutate state and produces no effects.
        let result = transition(
            &ConvState::Terminal,
            &test_context(),
            Event::SteerDrainedUserMessages {
                entries: vec![mk_steer_entry("m1", "x")],
            },
        )
        .expect("Terminal absorbs unknown events as no-op");

        assert!(
            matches!(result.new_state, ConvState::Terminal),
            "Terminal must remain Terminal, got {:?}",
            result.new_state
        );
        assert!(
            result.effects.is_empty(),
            "Terminal absorb must produce no effects, got {} effects",
            result.effects.len()
        );
    }

    #[test]
    fn steer_drained_empty_entries_noop_from_idle() {
        let result = transition(
            &ConvState::Idle,
            &test_context(),
            Event::SteerDrainedUserMessages { entries: vec![] },
        )
        .expect("empty drain must succeed");

        assert!(
            matches!(result.new_state, ConvState::Idle),
            "empty drain from Idle must remain Idle, got {:?}",
            result.new_state
        );
        assert!(
            result.effects.is_empty(),
            "empty drain must produce no effects, got {} effects",
            result.effects.len()
        );
    }

    #[test]
    fn steer_drained_empty_entries_noop_from_llm_requesting() {
        let result = transition(
            &ConvState::LlmRequesting { attempt: 3 },
            &test_context(),
            Event::SteerDrainedUserMessages { entries: vec![] },
        )
        .expect("empty drain must succeed");

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { attempt: 3 }),
            "empty drain from LlmRequesting must preserve attempt, got {:?}",
            result.new_state
        );
        assert!(
            result.effects.is_empty(),
            "empty drain must produce no effects, got {} effects",
            result.effects.len()
        );
    }

    #[test]
    fn task_resolved_from_error_reaches_terminal_with_resolve_effect() {
        // Terminal cleanup (mark-merged / abandon) must be reachable from a
        // conversation stuck in Error (e.g. a usage-limit window the user
        // merged around externally) — not just from Idle.
        let state = ConvState::Error {
            message: "You've hit your usage limit.".to_string(),
            error_kind: ErrorKind::UsageLimitReached,
            resets_at: None,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::TaskResolved {
                system_message: "Marked as merged.".to_string(),
                repo_root: "/tmp".to_string(),
            },
        )
        .expect("TaskResolved must be accepted from Error");

        assert!(matches!(result.new_state, ConvState::Terminal));
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::ResolveTask { .. })),
            "must emit ResolveTask, got {:?}",
            result.effects
        );
    }

    #[test]
    fn task_resolved_from_context_exhausted_reaches_terminal_with_resolve_effect() {
        let state = ConvState::ContextExhausted {
            summary: "ran out of context".to_string(),
        };
        let result = transition(
            &state,
            &test_context(),
            Event::TaskResolved {
                system_message: "Task abandoned.".to_string(),
                repo_root: "/tmp".to_string(),
            },
        )
        .expect("TaskResolved must be accepted from ContextExhausted");

        assert!(matches!(result.new_state, ConvState::Terminal));
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::ResolveTask { .. })),
            "must emit ResolveTask, got {:?}",
            result.effects
        );
    }

    #[test]
    fn dismiss_error_from_resumable_error_returns_to_idle() {
        // UsageLimitReached is user-resumable — dismissable.
        let state = ConvState::Error {
            message: "boom".to_string(),
            error_kind: ErrorKind::UsageLimitReached,
            resets_at: None,
        };
        let result = transition(&state, &test_context(), Event::DismissError)
            .expect("DismissError must be accepted from a resumable Error");

        assert!(matches!(result.new_state, ConvState::Idle));
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistState)),
            "must persist the idle transition, got {:?}",
            result.effects
        );
    }

    #[test]
    fn dismiss_error_from_non_resumable_error_is_invalid() {
        let state = ConvState::Error {
            message: "content filtered".to_string(),
            error_kind: ErrorKind::ContentFilter,
            resets_at: None,
        };
        let err = transition(&state, &test_context(), Event::DismissError)
            .expect_err("DismissError must be rejected for a non-resumable Error");
        assert!(matches!(
            err,
            TransitionError::InvalidTransition {
                event: "DismissError",
                ..
            }
        ));
    }

    #[test]
    fn dismiss_error_from_idle_is_invalid() {
        let err = transition(&ConvState::Idle, &test_context(), Event::DismissError)
            .expect_err("DismissError is only valid from Error");
        assert!(matches!(
            err,
            TransitionError::InvalidTransition {
                event: "DismissError",
                ..
            }
        ));
    }

    // ========================================================================
    // Task proposal interception (REQ-PROJ-033/036).
    //
    // Every eligible conversation parks for review, including one whose
    // approved objective already granted write authority.
    // ========================================================================
    mod task_proposal {
        use super::*;
        use crate::state::{ProposeTaskInput, ToolInput};
        use phoenix_core::domain::db_schema::ToolOutcome;
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};
        use tempfile::TempDir;

        /// A temp worktree with `tasks/<file>` written, returned together with
        /// the relative path. The dir handle keeps the files alive for the test.
        fn worktree_with_task() -> (TempDir, String) {
            let tmp = TempDir::new().unwrap();
            std::fs::create_dir(tmp.path().join("tasks")).unwrap();
            let rel = "tasks/12345-p1-ready--fix-the-bug.md".to_string();
            std::fs::write(tmp.path().join(&rel), "# Fix the bug\n\nplan body\n").unwrap();
            (tmp, rel)
        }

        fn ctx_for(
            tmp: &TempDir,
            mode: ModeKind,
            mode_context: Option<ModeContext>,
        ) -> ConvContext {
            let mut ctx = ConvContext::new(
                "origin-conv",
                tmp.path().to_path_buf(),
                "test-model",
                200_000,
                16_384,
                Some("anthropic".into()),
            );
            ctx.mode = mode;
            ctx.mode_context = mode_context;
            ctx
        }

        fn propose_event(task_file: &str) -> Event {
            propose_event_with_usage(task_file, Usage::default())
        }

        fn propose_event_with_usage(task_file: &str, usage: Usage) -> Event {
            let propose_tool = ToolCall::new(
                "tool-propose-1",
                ToolInput::ProposeTask(ProposeTaskInput {
                    task_file: task_file.to_string(),
                }),
            );
            Event::LlmResponse {
                content: vec![ContentBlock::ToolUse {
                    id: "tool-propose-1".to_string(),
                    name: "propose_task".to_string(),
                    input: serde_json::json!({ "task_file": task_file }),
                }],
                tool_calls: vec![propose_tool],
                end_turn: false,
                usage,
                request_id: "test-req-id".to_string(),
            }
        }

        #[test]
        fn approved_explore_with_write_authority_parks_without_git_effects() {
            let (tmp, rel) = worktree_with_task();
            let mut ctx = ctx_for(
                &tmp,
                ModeKind::Managed,
                Some(ModeContext::Explore {
                    next_taskmd_id_hint: None,
                }),
            );
            ctx.resource_authority = phoenix_core::work_scope::ResourceAuthority::Work;
            ctx.work_scope_worktree = Some(tmp.path().to_path_buf());

            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                propose_event(&rel),
            )
            .expect("transition must succeed");

            assert!(
                matches!(result.new_state, ConvState::AwaitingTaskApproval { .. }),
                "approved Explore must park, got {:?}",
                result.new_state
            );
            assert!(
                result
                    .effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::PersistCheckpoint { .. })),
                "approved Explore parks via PersistCheckpoint"
            );
            assert!(
                result
                    .effects
                    .iter()
                    .any(|effect| matches!(effect, Effect::PersistState)),
                "approved Explore persists AwaitingTaskApproval"
            );
            assert!(
                !result.effects.iter().any(|effect| matches!(
                    effect,
                    Effect::ApproveTask { .. } | Effect::ResolveTask { .. }
                )),
                "proposal interception must not perform an approval or lifecycle Git effect"
            );
        }

        #[test]
        fn work_valid_file_parks_for_approval() {
            let (tmp, rel) = worktree_with_task();
            let ctx = ctx_for(
                &tmp,
                ModeKind::Managed,
                Some(ModeContext::Work {
                    branch_name: "task-12345".to_string(),
                    base_branch: "main".to_string(),
                    worktree_path: tmp.path().display().to_string(),
                }),
            );

            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                propose_event(&rel),
            )
            .expect("transition must succeed");

            assert!(matches!(
                result.new_state,
                ConvState::AwaitingTaskApproval { .. }
            ));
            assert!(result
                .effects
                .iter()
                .any(|effect| matches!(effect, Effect::PersistCheckpoint { .. })));
        }

        #[test]
        fn branch_valid_file_parks_for_approval() {
            let (tmp, rel) = worktree_with_task();
            let ctx = ctx_for(
                &tmp,
                ModeKind::Branch,
                Some(ModeContext::Branch {
                    branch_name: "feature".to_string(),
                    base_branch: "main".to_string(),
                    worktree_path: tmp.path().display().to_string(),
                }),
            );

            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                propose_event(&rel),
            )
            .expect("transition must succeed");

            assert!(matches!(
                result.new_state,
                ConvState::AwaitingTaskApproval { .. }
            ));
        }

        #[test]
        fn direct_parks_for_approval() {
            let (tmp, rel) = worktree_with_task();
            let ctx = ctx_for(&tmp, ModeKind::Direct, Some(ModeContext::Direct));

            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                propose_event(&rel),
            )
            .expect("transition must succeed");

            assert!(matches!(
                result.new_state,
                ConvState::AwaitingTaskApproval { .. }
            ));
        }

        #[test]
        fn direct_without_a_work_scope_cannot_propose() {
            let (tmp, rel) = worktree_with_task();
            let mut ctx = ctx_for(&tmp, ModeKind::Direct, Some(ModeContext::Direct));
            ctx.resource_scope =
                phoenix_core::work_scope::ResourceScopeKey::Unattached(ctx.conversation_id.clone());

            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                propose_event(&rel),
            )
            .expect("transition must succeed");

            assert!(matches!(
                result.new_state,
                ConvState::LlmRequesting { attempt: 1 }
            ));
            let checkpoint = result
                .effects
                .iter()
                .find_map(|effect| {
                    #[allow(clippy::wildcard_enum_match_arm)]
                    match effect {
                        Effect::PersistCheckpoint { data } => Some(data),
                        _ => None,
                    }
                })
                .expect("rejection must persist a tool result");
            let CheckpointData::ToolRound(round) = checkpoint;
            assert!(matches!(
                &round.results()[0]
                    .finalized()
                    .expect("rejected tool result is finalized")
                    .outcome,
                ToolOutcome::Error { output, .. }
                    if output == "propose_task is unavailable for this conversation."
            ));
        }

        #[test]
        fn approved_explore_threshold_precedes_task_approval() {
            let (tmp, rel) = worktree_with_task();
            let mut ctx = ctx_for(
                &tmp,
                ModeKind::Managed,
                Some(ModeContext::Explore {
                    next_taskmd_id_hint: None,
                }),
            );
            ctx.resource_authority = phoenix_core::work_scope::ResourceAuthority::Work;

            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                propose_event_with_usage(
                    &rel,
                    Usage {
                        input_tokens: 180_000,
                        ..Usage::default()
                    },
                ),
            )
            .expect("transition must succeed");

            let ConvState::AwaitingContinuation { request } = result.new_state else {
                panic!("threshold must win before approval");
            };
            assert_eq!(request.rejected_tool_calls.len(), 1);
            assert_eq!(request.rejected_tool_calls[0].name(), "propose_task");
        }

        /// REQ-PROJ-033: the plan snapshot is the authoritative file BYTES. A
        /// brief with significant leading/trailing whitespace and a trailing
        /// newline must reach the approval state unaltered.
        #[test]
        fn approval_plan_preserves_raw_file_bytes() {
            let tmp = TempDir::new().unwrap();
            std::fs::create_dir(tmp.path().join("tasks")).unwrap();
            let rel = "tasks/12345-p1-ready--fix-the-bug.md".to_string();
            let raw = "\n\n  # Fix the bug\n\nplan body\n\n  \n";
            std::fs::write(tmp.path().join(&rel), raw).unwrap();

            let ctx = ctx_for(
                &tmp,
                ModeKind::Managed,
                Some(ModeContext::Work {
                    branch_name: "task-12345".to_string(),
                    base_branch: "main".to_string(),
                    worktree_path: tmp.path().display().to_string(),
                }),
            );

            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                propose_event(&rel),
            )
            .expect("transition must succeed");

            let ConvState::AwaitingTaskApproval {
                plan,
                reviewed_proposal: Some(reviewed),
                ..
            } = result.new_state
            else {
                panic!("write-authority proposal must capture reviewed provenance");
            };
            assert_eq!(reviewed.occurrence.assistant_message_id, "test-req-id");
            assert_eq!(reviewed.occurrence.tool_use_id, "tool-propose-1");
            assert_eq!(
                reviewed.kind,
                phoenix_core::domain::task_approval::ReviewedTaskKind::Taskmd
            );
            assert_eq!(reviewed.body_sha256.len(), 64);
            assert_ne!(
                reviewed.body_sha256,
                phoenix_core::domain::task_approval::ReviewedProposal::capture(
                    reviewed.occurrence.clone(),
                    &phoenix_core::task_source::TaskSource::detect(
                        "12345-p1-ready--fix-the-bug.md"
                    )
                    .unwrap(),
                    raw.trim(),
                )
                .body_sha256
            );
            assert!(matches!(
                result.effects.first(),
                Some(Effect::PersistCheckpoint { .. })
            ));
            assert_eq!(plan, raw, "approval plan must preserve raw file bytes");
            assert_ne!(plan, raw.trim(), "approval plan must not be trimmed");
        }

        #[test]
        fn invalid_file_with_write_authority_does_not_park() {
            let tmp = TempDir::new().unwrap();
            std::fs::create_dir(tmp.path().join("tasks")).unwrap();
            // Closed `done` status — rejected by the shared validation.
            let rel = "tasks/12345-p1-done--closed.md";
            std::fs::write(tmp.path().join(rel), "# closed\n").unwrap();
            let ctx = ctx_for(
                &tmp,
                ModeKind::Managed,
                Some(ModeContext::Work {
                    branch_name: "task-12345".to_string(),
                    base_branch: "main".to_string(),
                    worktree_path: tmp.path().display().to_string(),
                }),
            );

            let result = transition(
                &ConvState::LlmRequesting { attempt: 1 },
                &ctx,
                propose_event(rel),
            )
            .expect("transition must succeed");

            assert!(
                matches!(result.new_state, ConvState::LlmRequesting { .. }),
                "invalid file re-requests the LLM, got {:?}",
                result.new_state
            );
            assert!(
                result
                    .effects
                    .iter()
                    .any(|e| matches!(e, Effect::PersistCheckpoint { .. })),
                "the tool error is persisted as a normal checkpoint"
            );
            assert!(
                result
                    .effects
                    .iter()
                    .any(|e| matches!(e, Effect::RequestLlm)),
                "the LLM is re-requested to fix the file"
            );
        }

        #[test]
        fn propose_task_with_second_tool_errors_with_write_authority() {
            let (tmp, rel) = worktree_with_task();
            let ctx = ctx_for(
                &tmp,
                ModeKind::Managed,
                Some(ModeContext::Work {
                    branch_name: "task-12345".to_string(),
                    base_branch: "main".to_string(),
                    worktree_path: tmp.path().display().to_string(),
                }),
            );
            let propose_tool = ToolCall::new(
                "tool-propose-1",
                ToolInput::ProposeTask(ProposeTaskInput {
                    task_file: rel.clone(),
                }),
            );
            let bash_tool = ToolCall::new(
                "tool-bash-1",
                ToolInput::from(phoenix_core::domain::bash_types::BashToolInput::run(
                    "echo hi",
                )),
            );
            let event = Event::LlmResponse {
                content: vec![
                    ContentBlock::ToolUse {
                        id: "tool-propose-1".to_string(),
                        name: "propose_task".to_string(),
                        input: serde_json::json!({ "task_file": rel }),
                    },
                    ContentBlock::ToolUse {
                        id: "tool-bash-1".to_string(),
                        name: "bash".to_string(),
                        input: serde_json::json!({ "op": "run", "cmd": "echo hi" }),
                    },
                ],
                tool_calls: vec![propose_tool, bash_tool],
                end_turn: false,
                usage: Usage::default(),
                request_id: "test-req-id".to_string(),
            };

            let result = transition(&ConvState::LlmRequesting { attempt: 1 }, &ctx, event)
                .expect("transition must succeed");

            assert!(
                result
                    .effects
                    .iter()
                    .any(|e| matches!(e, Effect::PersistCheckpoint { .. })),
                "the must-be-sole error is persisted as a checkpoint"
            );
            assert!(
                result
                    .effects
                    .iter()
                    .any(|e| matches!(e, Effect::RequestLlm)),
                "the error is fed back to the LLM"
            );
        }
    }
}

#[cfg(test)]
mod resolve_task_file_tests {
    use super::resolve_task_file;
    use tempfile::TempDir;

    #[test]
    fn taskmd_file_under_tasks_dir_is_accepted() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("tasks")).unwrap();
        std::fs::write(
            tmp.path().join("tasks/12345-p1-ready--fix-login.md"),
            "# Repair login\n\nplan body\n",
        )
        .unwrap();
        let snap = resolve_task_file(tmp.path(), "tasks", "tasks/12345-p1-ready--fix-login.md")
            .expect("taskmd file should resolve");
        assert_eq!(snap.title, "Repair login");
        assert_eq!(snap.priority, phoenix_core::task_source::Priority::P1);
        assert!(snap.body_raw.contains("plan body"));
    }

    #[test]
    fn taskmd_file_outside_tasks_dir_is_rejected() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("elsewhere")).unwrap();
        std::fs::write(
            tmp.path().join("elsewhere/12345-p1-ready--fix-login.md"),
            "# x\n",
        )
        .unwrap();
        let err = resolve_task_file(
            tmp.path(),
            "tasks",
            "elsewhere/12345-p1-ready--fix-login.md",
        )
        .unwrap_err();
        assert!(err.contains("must be under tasks/"), "got: {err}");
    }

    #[test]
    fn taskmd_file_with_done_status_is_rejected() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("tasks")).unwrap();
        std::fs::write(tmp.path().join("tasks/12345-p1-done--x.md"), "# x\n").unwrap();
        let err = resolve_task_file(tmp.path(), "tasks", "tasks/12345-p1-done--x.md").unwrap_err();
        assert!(err.contains("cannot be proposed"), "got: {err}");
    }

    #[test]
    fn plain_markdown_anywhere_is_accepted_with_h1_title_and_p2() {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("docs")).unwrap();
        std::fs::write(
            tmp.path().join("docs/plan.md"),
            "# Migrate the database\n\nstep one\n",
        )
        .unwrap();
        let snap = resolve_task_file(tmp.path(), "tasks", "docs/plan.md")
            .expect("plain markdown should resolve");
        assert_eq!(snap.title, "Migrate the database");
        assert_eq!(snap.priority, phoenix_core::task_source::Priority::P2);
        assert_eq!(snap.task_file, "docs/plan.md");
        assert!(snap.body_raw.contains("step one"));

        // README.md works too.
        std::fs::write(tmp.path().join("README.md"), "# The readme\n").unwrap();
        let snap = resolve_task_file(tmp.path(), "tasks", "README.md").unwrap();
        assert_eq!(snap.title, "The readme");
    }

    #[test]
    fn non_markdown_file_is_rejected() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("notes.txt"), "# x\n").unwrap();
        let err = resolve_task_file(tmp.path(), "tasks", "notes.txt").unwrap_err();
        assert!(err.contains("must be a markdown file"), "got: {err}");
    }

    #[test]
    fn parent_dir_components_are_rejected() {
        let tmp = TempDir::new().unwrap();
        let err = resolve_task_file(tmp.path(), "tasks", "../escape.md").unwrap_err();
        assert!(err.contains("'..'"), "got: {err}");
    }

    #[test]
    #[cfg(unix)]
    fn symlink_task_file_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.md"), "# Secret\n").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret.md"), tmp.path().join("link.md"))
            .unwrap();
        let err = resolve_task_file(tmp.path(), "tasks", "link.md").unwrap_err();
        assert!(err.contains("must be a regular file"), "got: {err}");
        // Also a symlink to a file *inside* the worktree (committed plan would
        // be the link, not the target the reader showed).
        std::fs::write(tmp.path().join("real.md"), "# Real\n").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("real.md"), tmp.path().join("inner-link.md"))
            .unwrap();
        let err = resolve_task_file(tmp.path(), "tasks", "inner-link.md").unwrap_err();
        assert!(err.contains("must be a regular file"), "got: {err}");
    }

    #[test]
    #[cfg(unix)]
    fn intermediate_symlink_escaping_the_worktree_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        std::fs::write(outside.path().join("plan.md"), "# Outside plan\n").unwrap();
        // `escape/` inside the worktree is a symlink to the outside dir.
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("escape")).unwrap();
        let err = resolve_task_file(tmp.path(), "tasks", "escape/plan.md").unwrap_err();
        assert!(err.contains("resolves outside"), "got: {err}");
    }
}

#[cfg(test)]
mod teardown_tests {
    // ========================================================================
    // task 61004 M1: forced sub-agent teardown via the cancel protocol.
    //
    // These pin the `CancellingSubAgents + SubAgentResult` drain arms and the
    // `map_teardown_outcome` mapping. The completion deadline is a hard contract:
    // a `Timeout`-caused teardown relabels EVERY outcome (including a late Success)
    // `TimedOut`, and the last-one drain resumes the parent's turn
    // (-> LlmRequesting + RequestLlm). A `UserRequested` teardown keeps the
    // reported outcome verbatim and stops (-> Idle + AgentDone). The cause must
    // also survive a multi-agent drain's self-transition unchanged.
    // ========================================================================

    use super::{transition, ConvState, Effect, Event};
    use crate::event::CancelCause;
    use crate::state::{PendingSubAgent, SubAgentMode, SubAgentOutcome};
    use phoenix_core::domain::db_schema::ErrorKind;
    use std::path::PathBuf;

    fn test_context() -> super::ConvContext {
        super::ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        )
    }

    fn pending(id: &str) -> PendingSubAgent {
        PendingSubAgent {
            child_id: None,
            agent_id: id.to_string(),
            task: format!("task for {id}"),
            mode: SubAgentMode::Work,
        }
    }

    /// Extract the recorded outcome for `agent_id` from a `PersistSubAgentResults`
    /// effect (emitted on the last-one -> Idle drain).
    fn recorded_in_persist(effects: &[Effect], agent_id: &str) -> SubAgentOutcome {
        for effect in effects {
            if let Effect::PersistSubAgentResults { results, .. } = effect {
                if let Some(r) = results.iter().find(|r| r.agent_id == agent_id) {
                    return r.outcome.clone();
                }
            }
        }
        panic!("no PersistSubAgentResults effect carrying agent {agent_id}: {effects:?}");
    }

    /// Extract the recorded outcome for `agent_id` from the new state's
    /// `completed_results` (the more-pending self-transition arm).
    fn recorded_in_state(state: &ConvState, agent_id: &str) -> SubAgentOutcome {
        let ConvState::CancellingSubAgents {
            completed_results, ..
        } = state
        else {
            panic!("expected CancellingSubAgents, got {}", state.variant_name());
        };
        completed_results
            .iter()
            .find(|r| r.agent_id == agent_id)
            .map_or_else(
                || panic!("agent {agent_id} not in completed_results"),
                |r| r.outcome.clone(),
            )
    }

    /// Test 1 (last-one arm): under a `Timeout`-caused teardown the deadline is a
    /// hard contract — even a reported `Success` is recorded as `TimedOut`, and
    /// the last result RESUMES the parent (-> `LlmRequesting` + `RequestLlm`) so
    /// the model continues with the timeout report (matching the pre-rework timeout).
    #[test]
    fn timeout_relabels_even_success_and_resumes_last_arm() {
        let state = ConvState::CancellingSubAgents {
            pending: vec![pending("a")],
            completed_results: vec![],
            cause: CancelCause::Timeout,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::SubAgentResult {
                agent_id: "a".to_string(),
                outcome: SubAgentOutcome::Success {
                    result: "did the thing".to_string(),
                },
            },
        )
        .unwrap();

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "a Timeout teardown resumes the parent, got {:?}",
            result.new_state
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "Timeout resume must re-call the model"
        );
        assert_eq!(
            recorded_in_persist(&result.effects, "a"),
            SubAgentOutcome::TimedOut,
            "a late Success under a Timeout cause is recorded TimedOut (deadline contract)"
        );
    }

    /// Test 1 (more-pending arm): same relabel, but with a second agent still
    /// pending so the drain self-transitions `CancellingSubAgents -> CancellingSubAgents`.
    #[test]
    fn timeout_relabels_even_success_more_pending_arm() {
        let state = ConvState::CancellingSubAgents {
            pending: vec![pending("a"), pending("b")],
            completed_results: vec![],
            cause: CancelCause::Timeout,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::SubAgentResult {
                agent_id: "a".to_string(),
                outcome: SubAgentOutcome::Success {
                    result: "real".to_string(),
                },
            },
        )
        .unwrap();

        assert_eq!(
            recorded_in_state(&result.new_state, "a"),
            SubAgentOutcome::TimedOut,
            "Timeout relabels even Success in the self-transition arm too"
        );
    }

    /// Test 2: a non-success outcome under a `Timeout` cause is relabeled
    /// `TimedOut` and the last result resumes the parent (-> `LlmRequesting`).
    #[test]
    fn timeout_cause_relabels_non_success_to_timed_out() {
        let state = ConvState::CancellingSubAgents {
            pending: vec![pending("a")],
            completed_results: vec![],
            cause: CancelCause::Timeout,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::SubAgentResult {
                agent_id: "a".to_string(),
                outcome: SubAgentOutcome::Failure {
                    error: "presumed terminated".to_string(),
                    error_kind: ErrorKind::Cancelled,
                },
            },
        )
        .unwrap();

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "a Timeout teardown resumes the parent, got {:?}",
            result.new_state
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "Timeout resume must re-call the model"
        );
        assert_eq!(
            recorded_in_persist(&result.effects, "a"),
            SubAgentOutcome::TimedOut,
            "a Failure{{Cancelled}} under a Timeout cause must be relabeled TimedOut"
        );
    }

    /// Test 3: a `UserRequested` cause keeps the reported outcome verbatim — no
    /// relabel.
    #[test]
    fn user_requested_cause_keeps_reported_outcome() {
        let state = ConvState::CancellingSubAgents {
            pending: vec![pending("a")],
            completed_results: vec![],
            cause: CancelCause::UserRequested,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };
        let reported = SubAgentOutcome::Failure {
            error: "cancelled by user".to_string(),
            error_kind: ErrorKind::Cancelled,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::SubAgentResult {
                agent_id: "a".to_string(),
                outcome: reported.clone(),
            },
        )
        .unwrap();

        assert!(matches!(result.new_state, ConvState::Idle));
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "a user cancel stops the turn — it must NOT resume the model"
        );
        assert_eq!(
            recorded_in_persist(&result.effects, "a"),
            reported,
            "a UserRequested teardown must keep the reported Failure{{Cancelled}} verbatim"
        );
    }

    /// Test 6: the parent's `AwaitingSubAgents` completion timeout reroutes
    /// through the cancel protocol. `AwaitingSubAgents + UserCancel{Timeout}`
    /// lands in `CancellingSubAgents{cause: Timeout}` and emits the real
    /// `Effect::CancelSubAgents` — it does NOT fabricate per-agent `TimedOut`
    /// results directly (those drain later through `CancellingSubAgents`).
    #[test]
    fn timeout_user_cancel_reroutes_to_cancelling_subagents_with_cancel_effect() {
        let state = ConvState::AwaitingSubAgents {
            pending: vec![pending("a"), pending("b")],
            completed_results: vec![],
            spawn_tool_id: None,
        };
        let result = transition(
            &state,
            &test_context(),
            Event::UserCancel {
                reason: None,
                cause: CancelCause::Timeout,
            },
        )
        .unwrap();

        let ConvState::CancellingSubAgents { pending, cause, .. } = &result.new_state else {
            panic!(
                "expected CancellingSubAgents, got {}",
                result.new_state.variant_name()
            );
        };
        assert_eq!(
            *cause,
            CancelCause::Timeout,
            "cause must be stamped Timeout"
        );
        assert_eq!(pending.len(), 2, "all agents stay pending until they drain");

        assert!(matches!(
            result.effects.as_slice(),
            [Effect::PersistState, Effect::CancelSubAgents { .. }]
        ));
        let Effect::CancelSubAgents { ids: cancel, .. } = &result.effects[1] else {
            unreachable!("effect order asserted above")
        };
        assert_eq!(cancel.len(), 2, "cancel targets both pending agents");

        // The reroute must NOT directly fabricate per-agent results.
        assert!(
            !result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::PersistSubAgentResults { .. })),
            "the timeout reroute must not fabricate per-agent results directly"
        );
    }

    /// Test 7: a multi-tool-spawn batch leaves `spawn_tool_id: None`
    /// (`spawn_agents` wasn't the last tool). On a completion timeout the agents
    /// drain through
    /// `CancellingSubAgents`, and the LAST result must STILL persist its results
    /// (with `spawn_tool_id: None`) and resume the parent — the absence of a spawn
    /// id no longer suppresses persistence, so the resumed model sees the
    /// timed-out results. Pins fix B/C.
    #[test]
    fn timeout_persists_results_even_with_no_spawn_id() {
        // Drive the real reroute first so the CancellingSubAgents state is
        // constructed exactly as production does, carrying spawn_tool_id: None.
        let awaiting = ConvState::AwaitingSubAgents {
            pending: vec![pending("a")],
            completed_results: vec![],
            spawn_tool_id: None,
        };
        let cancelling = transition(
            &awaiting,
            &test_context(),
            Event::UserCancel {
                reason: None,
                cause: CancelCause::Timeout,
            },
        )
        .unwrap();
        assert!(
            matches!(
                cancelling.new_state,
                ConvState::CancellingSubAgents {
                    spawn_tool_id: None,
                    ..
                }
            ),
            "reroute must carry spawn_tool_id: None through to CancellingSubAgents"
        );

        // Drain the single (last) agent; it must persist AND resume.
        let result = transition(
            &cancelling.new_state,
            &test_context(),
            Event::SubAgentResult {
                agent_id: "a".to_string(),
                outcome: SubAgentOutcome::TimedOut,
            },
        )
        .unwrap();

        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "Timeout teardown resumes the parent even with no spawn id, got {:?}",
            result.new_state
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::RequestLlm)),
            "Timeout resume must re-call the model"
        );
        let persist = result
            .effects
            .iter()
            .find_map(|e| {
                if let Effect::PersistSubAgentResults {
                    results,
                    spawn_tool_id,
                    ..
                } = e
                {
                    Some((results.clone(), spawn_tool_id.clone()))
                } else {
                    None
                }
            })
            .expect("must persist results even when spawn_tool_id is None");
        assert_eq!(
            persist.1, None,
            "the None spawn id is threaded through to the persist effect as-is"
        );
        assert_eq!(
            persist
                .0
                .iter()
                .find(|r| r.agent_id == "a")
                .unwrap()
                .outcome,
            SubAgentOutcome::TimedOut,
            "the timed-out result is carried in the persist effect"
        );
    }

    /// Cause-on-self-transition probe: a multi-agent drain's more-pending arm
    /// must carry `cause` through unchanged so later agents are still mapped
    /// correctly. Drain agent "a" (non-success) under a Timeout cause; the
    /// resulting `CancellingSubAgents` must still carry `cause: Timeout`, and a
    /// second drain of "b" (non-success) must therefore still relabel `TimedOut`.
    #[test]
    fn cause_survives_multi_agent_self_transition() {
        let state = ConvState::CancellingSubAgents {
            pending: vec![pending("a"), pending("b")],
            completed_results: vec![],
            cause: CancelCause::Timeout,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };
        let first = transition(
            &state,
            &test_context(),
            Event::SubAgentResult {
                agent_id: "a".to_string(),
                outcome: SubAgentOutcome::Failure {
                    error: "x".to_string(),
                    error_kind: ErrorKind::Cancelled,
                },
            },
        )
        .unwrap();

        let ConvState::CancellingSubAgents { cause, .. } = &first.new_state else {
            panic!(
                "expected CancellingSubAgents, got {}",
                first.new_state.variant_name()
            );
        };
        assert_eq!(
            *cause,
            CancelCause::Timeout,
            "cause must survive the self-transition"
        );
        assert_eq!(
            recorded_in_state(&first.new_state, "a"),
            SubAgentOutcome::TimedOut
        );

        // Drain the last agent; the carried cause must still relabel.
        let second = transition(
            &first.new_state,
            &test_context(),
            Event::SubAgentResult {
                agent_id: "b".to_string(),
                outcome: SubAgentOutcome::Failure {
                    error: "y".to_string(),
                    error_kind: ErrorKind::Cancelled,
                },
            },
        )
        .unwrap();
        assert!(
            matches!(second.new_state, ConvState::LlmRequesting { .. }),
            "Timeout teardown resumes the parent after the last agent drains"
        );
        assert_eq!(
            recorded_in_persist(&second.effects, "b"),
            SubAgentOutcome::TimedOut,
            "the carried Timeout cause must relabel the last agent too"
        );
    }
}
