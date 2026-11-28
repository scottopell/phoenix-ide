#![allow(clippy::wildcard_enum_match_arm)]
//! Runtime for executing conversations
//!
//! REQ-BED-007: State Persistence
//! REQ-BED-010: Fixed Working Directory
//! REQ-BED-011: Real-time Event Streaming

//! REQ-BED-012: Context Window Tracking
//! REQ-BED-008: Sub-Agent Spawning
//! REQ-BED-009: Sub-Agent Isolation

mod agent_execution;
mod cancellation_inbox;
use cancellation_inbox::AcknowledgedEventSender;
pub use cancellation_inbox::ConversationEventSender;
mod native_spawn;
pub use native_spawn::{
    NativeSpawnClosureReceipt, NativeSpawnControl, NativeSpawnTerminalEvidence,
    SubAgentAdmissionReceipt,
};
pub(crate) mod close_authority;
pub(crate) mod close_retirement;
pub(crate) mod creation_worker;
pub mod deny_gate;
pub(crate) mod direct_turn_worker;
pub(crate) mod executor;
pub mod pr_status_poll;
mod recovery;
#[cfg(test)]
#[path = "coordinator_scanner/kick_tests.rs"]
mod scanner_kick_tests;
mod svg_artifacts;
pub mod traits;
pub mod usage_limit_sweep;
pub mod user_facing_error;

#[cfg(test)]
mod event_context_eval;
#[cfg(test)]
pub mod testing;
#[cfg(test)]
mod tool_surface_inventory;
#[cfg(test)]
mod tool_surface_recovery;

pub use executor::ConversationRuntime;
pub use traits::*;

use crate::platform::PlatformCapability;
use crate::state_machine::state::{ModeKind, SubAgentMode, SubAgentOutcome, SubAgentSpec};
use crate::tools::browser::session::{
    BrowserSessionAudience, BrowserSessionLifecycleEvent, BrowserSessionLifecycleKind,
};
use crate::tools::{
    BashHandleRegistry, BashLifecycleEvent, BashTerminalEffect, BrowserSessionManager,
    ExploreToolPolicy, TmuxLifecycleEvent, TmuxRegistry, ToolRegistry,
};
#[cfg(test)]
use phoenix_core::domain::close::TranscriptConversationId;
#[cfg(test)]
use phoenix_core::domain::llm_types::ServiceTier;
use phoenix_core::work_scope::{ResourceScopeKey, WorkScopeId};

/// Type alias for production runtime with concrete implementations
pub type ProductionRuntime =
    ConversationRuntime<DatabaseStorage, RegistryLlmClient, ToolRegistryExecutor>;

async fn retire_inline_child_bash_controller(registry: &Arc<BashHandleRegistry>, child_id: &str) {
    match registry.retire_unattached_controller(child_id).await {
        Ok(report) if report.has_failures() => {
            tracing::warn!(%child_id, ?report, "Inline child Bash controller cleanup observation incomplete");
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(%child_id, %error, "Inline child Bash controller cleanup failed");
        }
    }
}

use crate::db::{ConvMode, Database, ExecutionOccurrenceTerminal};
use crate::state_machine::{ConvContext, ConvState, Event};
use crate::system_prompt::ModeContext;
use chrono::{DateTime, Utc};
use phoenix_core::domain::bash_progress::BashToolProgress;
use phoenix_llm::ModelRegistry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{
    broadcast, mpsc, oneshot, watch, Mutex as AsyncMutex, Notify, OwnedSemaphorePermit, RwLock,
    Semaphore,
};
use tracing::Instrument;

#[cfg(not(test))]
const CREATION_RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
#[cfg(test)]
const CREATION_RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

/// Shared slot carrying the trace identity of whatever triggered a
/// conversation's next turn: the HTTP request span that delivered the user
/// event, or the parent's `conversation.turn` span for sub-agents. Written by
/// [`RuntimeManager::send_event`] / [`RuntimeManager::enqueue_steer_message`]
/// and at sub-agent spawn; consumed once by the executor when it opens a
/// `conversation.turn` span, which records the trigger as an `OTel` span link
/// (a link, not a parent — the trigger's trace completes independently of
/// the turn). Latest-wins: each deposit overwrites the previous one, so when
/// several events land before a turn opens (e.g. a chat POST racing a
/// cancel), the link reflects the most recent trigger, not necessarily the
/// event that started the turn.
///
/// The slot holds a [`SpanContext`] (immutable trace/span ids extracted while
/// the trigger span is still open), never a live `tracing::Span` handle — a
/// held handle would keep the trigger span from closing, delaying its export
/// and inflating its recorded duration whenever the trigger is consumed late
/// or never. Best-effort observability: a lost or stale trigger only affects
/// trace navigation, never behavior.
pub type TurnTriggerSlot = Arc<Mutex<Option<opentelemetry::trace::SpanContext>>>;

/// Deposit the caller's ambient span context into a conversation's
/// turn-trigger slot (the HTTP request span when called from a handler inside
/// the `TraceLayer` span). Overwrites only when a real exportable span is
/// current — internal callers with no ambient span (or with tracing export
/// disabled) never clear a trigger already deposited for a queued event.
fn deposit_turn_trigger(handle: &ConversationHandle) {
    use opentelemetry::trace::TraceContextExt;
    use tracing_opentelemetry::OpenTelemetrySpanExt;
    let ctx = tracing::Span::current()
        .context()
        .span()
        .span_context()
        .clone();
    if ctx.is_valid() {
        if let Ok(mut slot) = handle.turn_trigger.lock() {
            *slot = Some(ctx);
        }
    }
}

#[async_trait::async_trait]
pub(crate) trait ConversationEventDispatcher: Send + Sync + 'static {
    async fn dispatch(&self, conversation_id: &str, event: Event) -> Result<(), String>;

    async fn reconcile(&self, _conversation_id: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct AddressedConversationEventDispatcher {
    manager: Arc<RuntimeManager>,
}

impl AddressedConversationEventDispatcher {
    fn new(manager: Arc<RuntimeManager>) -> Self {
        Self { manager }
    }

    async fn resolve(&self, conversation_id: &str) -> Result<ConversationHandle, String> {
        self.manager.get_or_create(conversation_id).await
    }

    async fn dispatch_resolved(
        &self,
        handle: &ConversationHandle,
        event: Event,
    ) -> Result<(), String> {
        handle
            .event_tx
            .send(event)
            .await
            .map_err(|error| format!("Failed to send addressed conversation event: {error}"))
    }
}

#[async_trait::async_trait]
impl ConversationEventDispatcher for AddressedConversationEventDispatcher {
    async fn dispatch(&self, conversation_id: &str, event: Event) -> Result<(), String> {
        #[cfg(test)]
        if matches!(event, Event::UserCancel { .. }) {
            let barrier = self
                .manager
                .subagent_cancel_dispatch_barriers
                .lock()
                .await
                .remove(conversation_id);
            if let Some(barrier) = barrier {
                barrier.wait().await;
                barrier.wait().await;
            }
        }
        let handle = self.resolve(conversation_id).await?;
        self.dispatch_resolved(&handle, event).await
    }

    async fn reconcile(&self, conversation_id: &str) -> Result<(), String> {
        self.manager
            .db
            .establish_parent_reconcile_action(conversation_id)
            .await
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
pub(crate) struct TestConversationEventDispatcher {
    sender: mpsc::Sender<Event>,
}

#[cfg(test)]
impl TestConversationEventDispatcher {
    pub(crate) fn new(sender: mpsc::Sender<Event>) -> Self {
        Self { sender }
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl ConversationEventDispatcher for TestConversationEventDispatcher {
    async fn dispatch(&self, _conversation_id: &str, event: Event) -> Result<(), String> {
        self.sender
            .send(event)
            .await
            .map_err(|error| error.to_string())
    }
}

/// One atomic request to admit and start a complete sub-agent batch.
#[derive(Debug)]
pub enum SubAgentAdmissionResponse {
    Admitted,
    Rejected(String),
    Unclassified,
}

#[derive(Debug)]
pub struct SubAgentSpawnRequest {
    pub invocation: phoenix_db::SubAgentSpawnInvocation,
    pub specs: Vec<SubAgentSpec>,
    pub parent_scope: Option<WorkScopeId>,
    pub parallel_work_qualified: bool,
    pub parent_turn_link: opentelemetry::trace::SpanContext,
    pub response_tx: oneshot::Sender<SubAgentAdmissionReceipt>,
    pub activation_rx: oneshot::Receiver<()>,
    pub control: Arc<NativeSpawnControl>,
}

/// Request to cancel sub-agents
#[derive(Debug)]
pub struct SubAgentCancelRequest {
    pub ids: Vec<String>,
    #[allow(dead_code)]
    pub parent_conversation_id: String,
    pub cause: crate::state_machine::event::CancelCause,
}

/// Why a runtime was evicted. Passed to `evict_runtime` so the next
/// `get_or_create` can describe the real cause in the auto-continue recovery
/// message instead of always blaming a server restart (task 02710).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvictionReason {
    /// Recreate the runtime after a model or inference-configuration update.
    ModelUpgrade { model_changed: bool },
    /// Recreate the idle Coordinator with its newly saved language.
    LanguageChanged,
    /// Async creation finished provisioning cwd/mode/model metadata; recreate
    /// any shell runtime so it uses the provisioned conversation row.
    CreationProvisioned,
    /// A one-shot steering wake found no durable work and its idle runtime can retire.
    SteeringReconciliation,
    /// Durable recovery replaced an in-memory state with its exact DB projection.
    RecoveryReconciliation,
    /// Sub-agent admission resolved terminal before initial dispatch.
    SubAgentTerminalBeforeDispatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SteeringWakeOutcome {
    Applied,
    NothingToDrain,
    Conflict,
    DispatchFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcknowledgedEventOutcome {
    Settled,
    StaleAuthority,
    SteeringWake(SteeringWakeOutcome),
}

pub(crate) struct AcknowledgedEventRequest {
    pub event: Event,
    pub acknowledgement: tokio::sync::oneshot::Sender<Result<AcknowledgedEventOutcome, String>>,
    pub retirement: tokio::sync::oneshot::Receiver<()>,
}

pub(crate) enum AcknowledgedRuntimeRequest {
    Event(Box<AcknowledgedEventRequest>),
    ExecuteNativeCloseInitial(Box<native_close_application::NativeCloseInitialRequest>),
    ExecuteNativeCloseObserve(Box<native_close_application::NativeCloseObserveRequest>),
    ExecuteNativeCloseRetry(Box<native_close_application::NativeCloseRetryRequest>),
    ControlNativeCloseInitial(Box<native_close_application::NativeCloseInitialControlRequest>),
}

mod native_close_application;
pub(crate) use native_close_application::{
    NativeCloseApplicationError, NativeCloseApplicationResult,
};

impl From<AcknowledgedEventRequest> for AcknowledgedRuntimeRequest {
    fn from(request: AcknowledgedEventRequest) -> Self {
        Self::Event(Box::new(request))
    }
}

#[cfg(test)]
impl AcknowledgedRuntimeRequest {
    fn into_event(self) -> AcknowledgedEventRequest {
        match self {
            Self::Event(event) => *event,
            Self::ExecuteNativeCloseInitial(_)
            | Self::ExecuteNativeCloseObserve(_)
            | Self::ExecuteNativeCloseRetry(_)
            | Self::ControlNativeCloseInitial(_) => panic!("expected event request"),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HandoffCapacityStatus {
    Ready { target_tokens: usize },
    HandoffTooLarge { target_tokens: usize },
    RequiredOverhead,
}

pub type CapacityCountingMethod = phoenix_core::domain::request_capacity::InputCountingMethod;

#[derive(Debug, Clone, serde::Serialize)]
pub struct HandoffCapacityReview {
    pub counting_method: CapacityCountingMethod,
    pub context_window_tokens: usize,
    pub required_overhead_tokens: usize,
    pub output_reservation_tokens: usize,
    pub successor_working_room_tokens: usize,
    pub handoff_tokens: usize,
    /// Component sizes remain local predictions; only this total is measured.
    pub provider_input_tokens: Option<usize>,
    pub status: HandoffCapacityStatus,
}

impl HandoffCapacityReview {
    #[must_use]
    pub fn fits(&self) -> bool {
        matches!(self.status, HandoffCapacityStatus::Ready { .. })
    }
    #[must_use]
    pub fn handoff_target_tokens(&self) -> Option<usize> {
        match self.status {
            HandoffCapacityStatus::Ready { target_tokens }
            | HandoffCapacityStatus::HandoffTooLarge { target_tokens } => Some(target_tokens),
            HandoffCapacityStatus::RequiredOverhead => None,
        }
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HandoffShorteningResult {
    NotRequested,
    Generated {
        candidate_id: String,
        text: String,
        capacity: HandoffCapacityReview,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, serde::Serialize)]
pub struct HandoffReviewResponse {
    pub source: HandoffCapacityReview,
    pub shortening: HandoffShorteningResult,
}

pub(crate) enum HandoffReviewInput {
    ProspectiveSuccessor {
        handoff: String,
        shorten: bool,
        source_candidate_id: Option<String>,
        opening_authority: phoenix_core::domain::product_conversation::ContinuationOpeningAuthority,
    },
    ReservedGeneratedOpening(phoenix_db::ContinuationDispatchIntent),
}

pub(crate) struct HandoffReviewRequest {
    pub input: HandoffReviewInput,
    pub response: oneshot::Sender<Result<HandoffReviewResponse, String>>,
}

pub use phoenix_core::task_handoff::TaskApprovalHandoffData;

#[derive(Default)]
struct ConversationMutexGates {
    gates: AsyncMutex<HashMap<String, Weak<AsyncMutex<()>>>>,
}

impl ConversationMutexGates {
    async fn gate_for(&self, conversation_id: &str) -> Arc<AsyncMutex<()>> {
        const CLEANUP_THRESHOLD: usize = 1_024;
        let mut gates = self.gates.lock().await;
        if gates.len() >= CLEANUP_THRESHOLD {
            gates.retain(|_, gate| gate.strong_count() > 0);
        }
        if let Some(gate) = gates.get(conversation_id).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(AsyncMutex::new(()));
        gates.insert(conversation_id.to_string(), Arc::downgrade(&gate));
        gate
    }

    async fn lock(&self, conversation_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.gate_for(conversation_id).await.lock_owned().await
    }

    async fn try_lock(&self, conversation_id: &str) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.gate_for(conversation_id).await.try_lock_owned().ok()
    }
}

#[cfg(test)]
mod conversation_mutex_gate_tests {
    use super::ConversationMutexGates;
    use std::sync::Arc;

    #[tokio::test]
    async fn gates_are_shared_within_one_conversation_and_independent_across_conversations() {
        let gates = ConversationMutexGates::default();
        let first_a = gates.gate_for("conversation-a").await;
        let second_a = gates.gate_for("conversation-a").await;
        let conversation_b = gates.gate_for("conversation-b").await;

        assert!(Arc::ptr_eq(&first_a, &second_a));
        assert!(!Arc::ptr_eq(&first_a, &conversation_b));

        let _first_guard = first_a.lock_owned().await;
        assert!(second_a.try_lock_owned().is_err());

        assert!(conversation_b.try_lock_owned().is_ok());
    }

    #[tokio::test]
    async fn remote_goal_apply_gate_serializes_per_reference_only() {
        let gates = ConversationMutexGates::default();
        let reference_a = uuid::Uuid::new_v4();
        let reference_b = uuid::Uuid::new_v4();
        let first_a = gates.gate_for(&reference_a.to_string()).await;
        let duplicate_a = gates.gate_for(&reference_a.to_string()).await;
        let independent_b = gates.gate_for(&reference_b.to_string()).await;

        let _claimed_without_receipt = first_a.lock_owned().await;
        assert!(duplicate_a.try_lock_owned().is_err());
        assert!(independent_b.try_lock_owned().is_ok());
    }
}

type RuntimeMaterializationResult = Result<ConversationHandle, String>;

struct RuntimeMaterializationAuthority {
    inherited: Option<AdmittedOperation>,
    accepting_transfers: bool,
}

struct RuntimeMaterializationSlot {
    result_tx: watch::Sender<Option<RuntimeMaterializationResult>>,
    authority: std::sync::Mutex<RuntimeMaterializationAuthority>,
}

impl RuntimeMaterializationSlot {
    fn transfer_authority(&self, authority: AdmittedOperation) -> Result<(), AdmittedOperation> {
        let mut state = self
            .authority
            .lock()
            .expect("runtime materialization authority poisoned");
        if !state.accepting_transfers {
            return Err(authority);
        }
        if state.inherited.is_none() {
            state.inherited = Some(authority);
        }
        Ok(())
    }

    fn take_authority(&self) -> Option<AdmittedOperation> {
        self.authority
            .lock()
            .expect("runtime materialization authority poisoned")
            .inherited
            .take()
    }

    fn seal_authority_transfers(&self) -> Option<AdmittedOperation> {
        let mut state = self
            .authority
            .lock()
            .expect("runtime materialization authority poisoned");
        state.accepting_transfers = false;
        state.inherited.take()
    }
}

pub(crate) fn is_invalid_runtime_cwd_error(error: &str) -> bool {
    error.contains("has an invalid working directory")
        || error.contains("No such file or directory")
        || error.contains("Path does not exist")
        || error.contains("cwd is not a directory")
}

/// Manager for all conversation runtimes
struct FatalLocalAuthorityFenceState {
    closed: bool,
    fatal_deadline: Option<tokio::time::Instant>,
    owners: usize,
}

pub(crate) struct FatalLocalAuthorityFence {
    state: Mutex<FatalLocalAuthorityFenceState>,
    owners_drained: Notify,
    external_effect_cancellation: tokio_util::sync::CancellationToken,
    tx: watch::Sender<Option<&'static str>>,
    #[cfg(test)]
    owners_at_first_close: AtomicUsize,
    #[cfg(test)]
    diagnostic_recordings: AtomicUsize,
}

pub(crate) struct AdmittedOperation {
    fence: Option<Arc<FatalLocalAuthorityFence>>,
}

impl FatalLocalAuthorityFence {
    fn new() -> Arc<Self> {
        let (tx, _) = watch::channel(None);
        Arc::new(Self {
            state: Mutex::new(FatalLocalAuthorityFenceState {
                closed: false,
                fatal_deadline: None,
                owners: 0,
            }),
            owners_drained: Notify::new(),
            external_effect_cancellation: tokio_util::sync::CancellationToken::new(),
            tx,
            #[cfg(test)]
            owners_at_first_close: AtomicUsize::new(usize::MAX),
            #[cfg(test)]
            diagnostic_recordings: AtomicUsize::new(0),
        })
    }

    pub(crate) fn try_acquire(self: &Arc<Self>) -> Result<AdmittedOperation, ()> {
        let mut state = self.state.lock().expect("fatal authority fence poisoned");
        if state.closed {
            return Err(());
        }
        state.owners += 1;
        Ok(AdmittedOperation {
            fence: Some(Arc::clone(self)),
        })
    }

    pub(crate) fn close(&self, boundary: &'static str) {
        self.close_inner(boundary, true);
    }

    fn close_for_process_shutdown(&self) {
        self.close_inner("process_shutdown", false);
    }

    fn close_inner(&self, boundary: &'static str, signal_fatal_authority_loss: bool) {
        let mut state = self.state.lock().expect("fatal authority fence poisoned");
        state.closed = true;
        state
            .fatal_deadline
            .get_or_insert_with(|| tokio::time::Instant::now() + crate::tls::SHUTDOWN_GRACE);
        #[cfg(test)]
        let _ = self.owners_at_first_close.compare_exchange(
            usize::MAX,
            state.owners,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        let first_fatal_notification = signal_fatal_authority_loss
            && self.tx.send_if_modified(|first_fatal_boundary| {
                if first_fatal_boundary.is_some() {
                    false
                } else {
                    *first_fatal_boundary = Some(boundary);
                    true
                }
            });
        self.external_effect_cancellation.cancel();
        drop(state);
        if first_fatal_notification {
            crate::operational_observations::record_authority_failure(boundary);
            #[cfg(test)]
            self.diagnostic_recordings.fetch_add(1, Ordering::Relaxed);
        }
    }

    async fn wait_for_owners(&self) {
        loop {
            let notified = self.owners_drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self
                .state
                .lock()
                .expect("fatal authority fence poisoned")
                .owners
                == 0
            {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.state
            .lock()
            .expect("fatal authority fence poisoned")
            .closed
    }

    pub(crate) fn fatal_authority_loss_is_latched(&self) -> bool {
        let _state = self.state.lock().expect("fatal authority fence poisoned");
        self.tx.borrow().is_some()
    }

    pub(crate) fn fatal_deadline(&self) -> Option<tokio::time::Instant> {
        self.state
            .lock()
            .expect("fatal authority fence poisoned")
            .fatal_deadline
    }

    #[cfg(test)]
    pub(crate) fn owner_count(&self) -> usize {
        self.state
            .lock()
            .expect("fatal authority fence poisoned")
            .owners
    }

    #[cfg(test)]
    fn owners_at_first_close(&self) -> Option<usize> {
        match self.owners_at_first_close.load(Ordering::Acquire) {
            usize::MAX => None,
            owners => Some(owners),
        }
    }

    pub(crate) fn external_effect_cancellation(&self) -> tokio_util::sync::CancellationToken {
        self.external_effect_cancellation.clone()
    }

    fn subscribe(&self) -> watch::Receiver<Option<&'static str>> {
        self.tx.subscribe()
    }
}

impl AdmittedOperation {
    pub(crate) fn close(&self, boundary: &'static str) {
        self.fence
            .as_ref()
            .expect("transferred admitted operation used again")
            .close(boundary);
    }

    pub(crate) fn transfer(&mut self) -> Self {
        Self {
            fence: Some(
                self.fence
                    .take()
                    .expect("transferred admitted operation used again"),
            ),
        }
    }

    pub(crate) fn reborrow(&mut self) -> Self {
        let fence = self
            .fence
            .as_ref()
            .expect("transferred admitted operation used again");
        let mut state = fence.state.lock().expect("fatal authority fence poisoned");
        state.owners += 1;
        Self {
            fence: Some(Arc::clone(fence)),
        }
    }
}

impl Drop for AdmittedOperation {
    fn drop(&mut self) {
        let Some(fence) = self.fence.as_ref() else {
            return;
        };
        let mut state = fence.state.lock().expect("fatal authority fence poisoned");
        state.owners -= 1;
        if state.owners == 0 {
            drop(state);
            fence.owners_drained.notify_waiters();
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SteeringAdmissionError {
    #[error("product creation delivery claim was lost")]
    ProductCreationClaimLost,
    #[error("conversation is fenced by an active Close attempt")]
    CloseAdmissionFenced,
    #[error("conversation is permanently unavailable in History")]
    HistoryUnavailable,
    #[error("federation send authority is no longer active")]
    FederationSendAuthorityInactive,
    #[error("federation send identity conflicts with a prior admission")]
    FederationSendIdentityConflict,
    #[error("federation steering send exactly replays a prior admission")]
    FederationSteeringDuplicate,
    #[error("steering queue is full")]
    QueueFull,
    #[error("{0}")]
    Internal(String),
}

impl From<String> for SteeringAdmissionError {
    fn from(error: String) -> Self {
        Self::Internal(error)
    }
}

enum SteeringAppendAuthority<'a> {
    Ordinary,
    Federation(&'a crate::db::FederationSendAuthority),
    ProductCreation(&'a crate::db::ClaimedProductCreationJob),
}

pub struct RuntimeManager {
    db: Database,
    llm_registry: Arc<ModelRegistry>,
    message_retriever: Arc<dyn crate::db::MessageRetriever>,
    platform: PlatformCapability,
    browser_sessions: Arc<BrowserSessionManager>,
    runtime_home: PathBuf,
    /// Per-process bash handle registry. Shared by every conversation's
    /// `ToolContext`; each `ResourceScopeKey` gets its own `WorkScopeHandles`
    /// table inside, so a continuation chain on one worktree shares one
    /// table (REQ-BASH-014, REQ-BASH-WS-001).
    bash_handles: Arc<BashHandleRegistry>,
    work_scope_load: Arc<crate::api::work_scope_load::WorkScopeLoadService>,
    /// Per-process tmux server registry. Shared by every conversation's
    /// `ToolContext`; each conversation gets its own `Arc<RwLock<TmuxServer>>`
    /// inside, keyed by `conversation_id`. The `which("tmux")` result is
    /// cached on construction (REQ-TMUX-001 / REQ-TMUX-013).
    tmux_registry: Arc<TmuxRegistry>,
    mcp_manager: Arc<crate::tools::mcp::McpClientManager>,
    /// Active PTY terminal sessions — threaded into `ToolContext` for `read_terminal`.
    pub terminals: crate::terminal::ActiveTerminals,
    pub(crate) close_retirement_leases: AsyncMutex<close_retirement::CloseResourceLeaseStore>,
    /// Isolates fake-tmux lifecycle fixtures from ambient host processes.
    #[cfg(test)]
    clean_close_writer_fixture: bool,
    close_retirement_execution: ConversationMutexGates,
    waiting_generic_close_owners: AsyncMutex<
        HashMap<
            phoenix_core::domain::close::CloseAttemptId,
            close_authority::GenericCloseSettlementOwner,
        >,
    >,
    scheduled_close_rechecks:
        std::sync::Mutex<HashSet<phoenix_core::domain::close::CloseAttemptId>>,
    runtimes: RwLock<HashMap<String, ConversationHandle>>,
    /// Per-conversation single-flight results for slow runtime materialization.
    /// The mutex protects only map admission/removal; unrelated conversations
    /// materialize concurrently, while callers for one conversation observe the
    /// same typed success or failure.
    runtime_creations: AsyncMutex<HashMap<String, Arc<RuntimeMaterializationSlot>>>,
    primary_actor_lifetimes: std::sync::Mutex<HashMap<String, usize>>,
    conversation_admissions: AsyncMutex<HashMap<String, std::sync::Weak<AsyncMutex<()>>>>,
    subagent_dispatch: ConversationMutexGates,
    #[cfg(test)]
    runtime_materialization_panics: AsyncMutex<HashSet<String>>,
    #[cfg(test)]
    #[cfg(test)]
    #[cfg(test)]
    #[cfg(test)]
    #[cfg(test)]
    runtime_materialization_barriers: AsyncMutex<HashMap<String, Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    subagent_cancel_dispatch_barriers: AsyncMutex<HashMap<String, Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    steering_enqueue_handle_barriers: AsyncMutex<HashMap<String, Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    runtime_exit_barriers: AsyncMutex<HashMap<String, Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    native_admission_prewrite_barrier: AsyncMutex<Option<Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    browser_retirement_barrier: AsyncMutex<Option<Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    #[cfg(test)]
    creation_worker_idle_signal: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    #[cfg(test)]
    product_creation_claim_guard_policy: Mutex<Option<creation_worker::ClaimGuardPolicy>>,
    #[cfg(test)]
    terminal_cleanup_barrier: AsyncMutex<Option<Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    bash_reconciliation_barrier: AsyncMutex<Option<Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    runtime_authority_transfer_barrier: AsyncMutex<Option<Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    runtime_authority_sealed_barrier: AsyncMutex<Option<Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    runtime_result_fixed_barrier: AsyncMutex<Option<Arc<tokio::sync::Barrier>>>,
    #[cfg(test)]
    fatal_runtime_map_barrier: AsyncMutex<Option<Arc<tokio::sync::Barrier>>>,
    /// Serializes message admission per conversation while leaving unrelated
    /// conversations independent.
    message_acceptance: ConversationMutexGates,
    product_message_admission: ConversationMutexGates,
    remote_goal_apply: ConversationMutexGates,
    #[cfg(test)]
    remote_goal_apply_arrivals: AsyncMutex<HashMap<uuid::Uuid, Arc<Notify>>>,
    /// Serializes the final durable queue snapshot and executor publication
    /// with queue mutations. The database remains authoritative; this gate
    /// only prevents a newly-started executor from observing an older snapshot.
    steering_projection: ConversationMutexGates,
    /// Broadcasters from evicted runtimes, waiting to be inherited by a
    /// replacement runtime created by the next `get_or_create` call.
    ///
    /// `evict_runtime` deposits the old broadcaster here instead of dropping
    /// it, so existing SSE clients remain subscribed to the same channel and
    /// continue receiving events once the new runtime starts broadcasting on
    /// it. Without inheritance the clients would sit on a dead channel until
    /// the axum keep-alive ping eventually expired or the user refreshed.
    evicted_broadcasters: RwLock<HashMap<String, SseBroadcaster>>,
    aggregate_event_tx: broadcast::Sender<SseEvent>,
    startup_obligated_conversations: RwLock<HashSet<String>>,
    /// Pending model-configuration evictions; each value records whether an
    /// admitted model switch occurred before runtime recreation.
    evicted_model_upgrades: RwLock<HashMap<String, bool>>,
    /// Channel for sub-agent spawn requests
    spawn_tx: mpsc::Sender<SubAgentSpawnRequest>,
    spawn_rx: RwLock<Option<mpsc::Receiver<SubAgentSpawnRequest>>>,
    /// Channel for sub-agent cancel requests
    cancel_tx: mpsc::Sender<SubAgentCancelRequest>,
    cancel_rx: RwLock<Option<mpsc::Receiver<SubAgentCancelRequest>>>,
    /// Credential helper for recovery settlement (REQ-BED-030).
    credential_helper: Option<Arc<phoenix_llm::CredentialHelper>>,
    /// Receiver for browser session lifecycle edges. Taken once by
    /// [`RuntimeManager::start_browser_lifecycle_bridge`] which spawns a
    /// task that resolves `conversation_id` to its `SseBroadcaster` and
    /// broadcasts [`SseEvent::BrowserSessionState`].
    browser_lifecycle_rx: RwLock<Option<mpsc::UnboundedReceiver<BrowserSessionLifecycleEvent>>>,
    /// Receiver for bash state-transition signals (spawn / terminal / kill).
    /// Taken once by [`RuntimeManager::start_work_scope_bridge`], which
    /// assembles the affected scope's inventory and broadcasts
    /// [`SseEvent::WorkScopeUpdate`] (REQ-WSUI-007).
    bash_lifecycle_rx: RwLock<Option<mpsc::UnboundedReceiver<BashLifecycleEvent>>>,
    /// Receiver for tmux state-transition signals (entry created / status
    /// change / cascade removal). Taken once by
    /// [`RuntimeManager::start_work_scope_bridge`], which assembles the
    /// affected scope's inventory and broadcasts [`SseEvent::WorkScopeUpdate`].
    /// Opening a conversation's terminal panel materializes a tmux entry via
    /// `ensure_live`; this is the edge that pushes it to the work-scope panel
    /// (REQ-WSUI-007).
    tmux_lifecycle_rx: RwLock<Option<mpsc::UnboundedReceiver<TmuxLifecycleEvent>>>,
    /// Sender the browser lifecycle bridge forwards a `ResourceScopeKey` into after
    /// it broadcasts a `BrowserSessionState` edge, so the work-scope bridge
    /// also emits a `WorkScopeUpdate` for that scope (REQ-WSUI-007: a browser
    /// liveness edge is a work-scope change). Reuses the browser bridge's
    /// scope resolution rather than introducing a second mechanism.
    work_scope_browser_tx: mpsc::UnboundedSender<ResourceScopeKey>,
    /// Matching receiver, taken once by `start_work_scope_bridge`.
    work_scope_browser_rx: RwLock<Option<mpsc::UnboundedReceiver<ResourceScopeKey>>>,
    creation_kick_tx: tokio::sync::watch::Sender<u64>,
    creation_kick_rx: RwLock<Option<tokio::sync::watch::Receiver<u64>>>,
    direct_turn_kick_tx: tokio::sync::watch::Sender<u64>,
    direct_turn_kick_rx: RwLock<Option<tokio::sync::watch::Receiver<u64>>>,
    coordinator_scanner: crate::coordinator_scanner::ScannerWake,
    fatal_local_authority_fence: Arc<FatalLocalAuthorityFence>,
}

#[derive(Debug, PartialEq)]
pub(crate) enum DatabaseTerminalRecovery {
    NoObligation,
    AlreadyCommitted,
    Committed {
        projection: Box<phoenix_db::workflow::PersistedConversationProjection>,
    },
}

impl DatabaseTerminalRecovery {
    fn committed(&self) -> bool {
        matches!(self, Self::Committed { .. } | Self::AlreadyCommitted)
    }
}

#[derive(Debug, Clone, thiserror::Error)]
pub(crate) enum DatabaseTerminalRecoveryError {
    #[error("terminal settlement remains owed: {0}")]
    StillOwed(String),
    #[error("terminal recovery discovery is retryable: {0}")]
    Retryable(String),
    #[error("fatal local terminal authority is unclassifiable: {0}")]
    Unclassifiable(String),
}

#[derive(Debug, Clone)]
struct WorkScopeReconciliationRequest {
    work_scope: ResourceScopeKey,
    terminal_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BashLifecycleBridgeAction {
    Ignore,
    Broadcast,
    Reconcile,
}

#[derive(Debug, Clone, PartialEq)]
struct BatonRecovery {
    turn: ActiveDirectTurn,
    decision: recovery::RecoveryDecision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExecutionOccurrenceDisposition {
    Resume,
    Completed,
    RestartLoopDetected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExecutionOccurrenceRecovery {
    source_message_id: String,
    disposition: ExecutionOccurrenceDisposition,
}

impl ExecutionOccurrenceRecovery {
    fn needs_resume(&self) -> bool {
        self.disposition == ExecutionOccurrenceDisposition::Resume
    }

    fn restart_loop_detected(&self) -> bool {
        self.disposition == ExecutionOccurrenceDisposition::RestartLoopDetected
    }
}

enum CloseSettlementActor<'a> {
    Absent,
    Pending,
    Live(&'a ConversationHandle),
}

#[derive(PartialEq, Eq)]
enum CloseTurnDispatchPass {
    Dispatched,
    NoTransition,
}

#[derive(Debug)]
enum GenericCloseApplyError {
    Definite(String),
    Unclassified,
}

impl From<String> for GenericCloseApplyError {
    fn from(error: String) -> Self {
        Self::Definite(error)
    }
}

struct CloseSettlementDelivery {
    actor: Arc<()>,
    application: Option<oneshot::Receiver<cancellation_inbox::ScopedStopHandling>>,
}

impl CloseSettlementDelivery {
    fn poll_handling(&mut self) -> bool {
        let Some(application) = self.application.as_mut() else {
            return true;
        };
        match application.try_recv() {
            Ok(cancellation_inbox::ScopedStopHandling::Handled) => {
                self.application = None;
                true
            }
            Err(oneshot::error::TryRecvError::Empty) => true,
            Ok(cancellation_inbox::ScopedStopHandling::Refused)
            | Err(oneshot::error::TryRecvError::Closed) => false,
        }
    }
}

type StartupLlmRecoveryReceipt = oneshot::Receiver<Result<(), String>>;
type SharedStartupLlmRecoveryReceipt = Arc<AsyncMutex<Option<StartupLlmRecoveryReceipt>>>;

/// Handle to interact with a running conversation
#[derive(Clone)]
pub struct ConversationHandle {
    pub event_tx: ConversationEventSender,
    pub(crate) acknowledged_event_tx: AcknowledgedEventSender,
    handoff_review_tx: Option<mpsc::Sender<HandoffReviewRequest>>,
    /// Turn-trigger slot shared with this conversation's executor (see
    /// [`TurnTriggerSlot`]). Event senders deposit the ambient span here so
    /// the turn the event starts can link back to it.
    pub turn_trigger: TurnTriggerSlot,
    /// SSE broadcaster. Owns the per-conversation monotonic `sequence_id`
    /// counter. Replayable events allocate through [`SseBroadcaster::send_seq`]
    /// or pass a DB-allocated message id through [`SseBroadcaster::send_message`];
    /// durable live-only projections carry the current counter as an ordering
    /// witness. Callers never hand-craft these values.
    pub broadcast_tx: SseBroadcaster,
    /// Opaque per-instance identity used by cleanup tasks to guard against
    /// removing a _replacement_ entry that was created after eviction. Each
    /// call to `get_or_create` allocates a fresh `Arc<()>`; all clones of a
    /// handle share the same pointer so `Arc::ptr_eq` is a reliable identity
    /// check even across cheap clones.
    identity: Arc<()>,
    /// Live-state observer. The executor writes to the paired sender on every
    /// state transition; readers call `state_rx.borrow()` to get the current
    /// executor state without acquiring the `runtimes` lock or touching the DB.
    /// Authority rule: if a handle exists, its `state_rx` is authoritative for
    /// transient in-flight state; the DB row is the safe rest-state fallback
    /// when no handle is present (see `effective_conversation_state`).
    pub(crate) state_rx: watch::Receiver<ConvState>,
    startup_llm_recovery_ack: SharedStartupLlmRecoveryReceipt,
}

/// Capacity of the per-conversation SSE broadcast channel.
///
/// Sized to cover a realistic worst-case stall of the slowest receiver
/// (a background tab, a sleeping laptop resume, a long GC pause) during
/// active LLM streaming. At ~50 tokens/sec this buys ~80 seconds of headroom.
///
/// When the channel overflows, `BroadcastStreamRecvError::Lagged` fires on
/// the receive side. We handle that in `api::sse::sse_stream` by closing the
/// stream — the client reconnects, `init` replays current state, and no
/// silent gap results. Increasing this value reduces how often that resync
/// dance happens; it does not change correctness.
pub const SSE_BROADCAST_CAPACITY: usize = 4096;

/// Capacity of the per-conversation `ReplayRing` (`sse_wire.allium`
/// `replay_ring_capacity`). Bounds how many ephemeral events between two
/// persisted Messages can be replayed on reconnect. At 50 tokens/sec this
/// covers ~10 seconds of LLM streaming; overflow forces a full resync
/// (the ring clears and the truncated flag is set; subsequent appends are
/// no-ops until the next persisted Message resets the anchor).
pub const REPLAY_RING_CAPACITY: usize = 512;

/// One entry in the per-conversation `ReplayRing`. Carries the original
/// `sequence_id` allocated by the broadcaster when the event was emitted,
/// so the client's `applyIfNewer` guard works identically on replay.
#[derive(Debug, Clone)]
pub struct ReplayRingEntry {
    pub event: SseEvent,
    pub sequence_id: i64,
}

/// Per-conversation buffer of ephemeral SSE events between persisted-Message
/// anchors. Source-of-truth for `sse_wire.allium`'s `ReplayRing` entity. See the
/// spec for invariants:
///   - `entries` has length ≤ `REPLAY_RING_CAPACITY`.
///   - Every entry has `sequence_id > anchor_seq`.
///   - Entries are in strictly increasing `sequence_id` order (preserved by
///     FIFO append + anchor-reset clear; no out-of-order insertion paths
///     exist).
///   - Once `truncated = true`, no further appends accumulate until the
///     next anchor reset.
///
/// Byte-size observability is lazy: see [`ReplayRing::total_bytes`].
/// Tokens are the dominant append path during LLM streaming and we
/// refuse to pay a `serde_json::to_vec` on every one of them just to
/// keep a running counter. Bytes are computed on demand at the
/// truncation log line and through the `replay_ring_bytes()` accessor.
#[derive(Debug)]
struct ReplayRing {
    entries: VecDeque<ReplayRingEntry>,
    /// Sequence id of the most recent persisted Message; everything in
    /// `entries` has seq > this. Starts at 0 for a fresh conversation.
    anchor_seq: i64,
    /// True iff the ring has overflowed since the last anchor reset.
    /// Once true, subsequent appends are no-ops. Cleared by `reset`.
    truncated: bool,
}

impl ReplayRing {
    fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            anchor_seq: 0,
            truncated: false,
        }
    }

    /// Anchor reset on persisted Message broadcast. Clears entries,
    /// advances anchor, clears truncation flag.
    fn reset(&mut self, new_anchor: i64) {
        self.entries.clear();
        self.anchor_seq = new_anchor;
        self.truncated = false;
    }

    /// Append an entry. If accepting it would exceed `REPLAY_RING_CAPACITY`,
    /// transition to truncated state: clear the ring and set
    /// `truncated = true`. Subsequent appends within this anchor window
    /// are no-ops. The next `reset` clears the truncated flag.
    ///
    /// Concurrent-allocation safety: `SseBroadcaster::send_seq` allocates
    /// `next_seq()` outside this ring mutex, then builds the event, then
    /// re-acquires the mutex to append. Two concurrent senders can
    /// therefore interleave such that a higher seq locks the ring first
    /// and a lower seq locks second. Two guards keep the ring consistent:
    ///
    /// 1. Entries with `seq <= anchor_seq` are dropped on append. Covers
    ///    the case where a persisted-Message broadcast slips in between
    ///    a sender's `next_seq` and its ring-append: the anchor advances
    ///    past the late sender's seq, and the late entry is for a
    ///    superseded message anyway.
    /// 2. `snapshot()` sorts entries by `sequence_id`. Out-of-order
    ///    insertion at append time is then corrected at read time, so
    ///    replay delivers events in the order the client's
    ///    `applyIfNewer` expects.
    fn append(&mut self, entry: ReplayRingEntry) {
        if self.truncated {
            return;
        }
        // Concurrent-allocation guard #1: drop seqs that no longer beat
        // the current anchor. A persisted Message broadcast may have
        // raced ahead of this sender, advancing the anchor past its seq.
        if entry.sequence_id <= self.anchor_seq {
            tracing::trace!(
                target: "phoenix_ide::replay_ring",
                seq = entry.sequence_id,
                anchor = self.anchor_seq,
                "ReplayRing append dropped: seq below anchor (concurrent reset raced ahead)"
            );
            return;
        }
        if self.entries.len() >= REPLAY_RING_CAPACITY {
            // One-shot bytes computation at the truncation transition.
            // This is the only place we pay the serialisation cost during
            // an anchor window — ops gets a useful "what was in the ring
            // when it overflowed?" data point without making every token
            // append a hot-path serde call.
            let bytes = self.total_bytes();
            tracing::warn!(
                target: "phoenix_ide::replay_ring",
                cap = REPLAY_RING_CAPACITY,
                anchor = self.anchor_seq,
                bytes,
                "ReplayRing capacity reached; clearing and entering truncated mode (next subscribe will force-resync)"
            );
            self.entries.clear();
            self.truncated = true;
            return;
        }
        tracing::trace!(
            target: "phoenix_ide::replay_ring",
            seq = entry.sequence_id,
            entries = self.entries.len() + 1,
            "ReplayRing append"
        );
        self.entries.push_back(entry);
    }

    /// Snapshot for delivery in `SseEvent::Init`: returns the anchor, the
    /// truncated flag, the highest `sequence_id` covered by the snapshot,
    /// and a clone of the entries (empty if truncated, per Q3 resolution:
    /// force full resync rather than partial replay).
    ///
    /// `highest_seq` is the upper bound the caller uses to set the init
    /// payload's `last_sequence_id`. With non-empty entries it is the seq
    /// of the last entry (after sorting); with empty entries (including
    /// the truncated case) it is the anchor. The caller computes
    /// `init.last_sequence_id = max(db_last_seq, highest_seq)` so the
    /// spec invariant `entry.sequence_id <= snapshot.last_sequence_id`
    /// (`sse_wire.allium` `StreamOpened`) holds even if a sender broadcast
    /// raced the handler between the DB read and the ring snapshot. Using
    /// `highest_seq` (not the broadcaster's current counter) as the floor
    /// also lets any in-flight broadcast — one that allocated a seq via
    /// `next_seq()` but had not yet appended to the ring at snapshot time
    /// — pass the client's `applyIfNewer` guard on its live delivery,
    /// because its seq strictly exceeds `highest_seq`.
    ///
    /// Concurrent-allocation guard #2: entries are sorted by
    /// `sequence_id` here. The append path can receive entries out of seq
    /// order when two senders race between `next_seq()` and the ring
    /// mutex (see [`ReplayRing::append`] for details). The client's
    /// `applyIfNewer` reducer relies on strictly increasing seqs to apply
    /// per-event rules, so the read path establishes the ordering rather
    /// than the write path (which would require holding seq allocation
    /// inside the ring mutex and serialising every broadcast).
    fn snapshot(&self) -> (i64, bool, i64, Vec<SseEvent>) {
        let (highest_seq, events) = if self.truncated {
            (self.anchor_seq, Vec::new())
        } else {
            let mut entries: Vec<&ReplayRingEntry> = self.entries.iter().collect();
            entries.sort_by_key(|e| e.sequence_id);
            let highest = entries.last().map_or(self.anchor_seq, |e| e.sequence_id);
            let events = entries.into_iter().map(|e| e.event.clone()).collect();
            (highest, events)
        };
        (self.anchor_seq, self.truncated, highest_seq, events)
    }

    /// Replay-only snapshot for a reconnect cursor. Returns `None` when the
    /// requested cursor cannot be served safely from the current ring:
    /// truncated ring, cursor older than the current anchor, or cursor ahead of
    /// the highest event presently covered by the ring. When `Some`, the
    /// returned events all have `sequence_id > after_sequence_id` and the
    /// `highest_seq` is the max of the replayed entries and the requested
    /// cursor, so callers can seed `Init.last_sequence_id` without regressing to
    /// the anchor on an empty-but-current replay.
    fn snapshot_after(&self, after_sequence_id: i64) -> Option<(i64, bool, i64, Vec<SseEvent>)> {
        if self.truncated || after_sequence_id < self.anchor_seq {
            return None;
        }

        let mut entries: Vec<&ReplayRingEntry> = self.entries.iter().collect();
        entries.sort_by_key(|e| e.sequence_id);
        let highest_present = entries.last().map_or(self.anchor_seq, |e| e.sequence_id);
        if after_sequence_id > highest_present {
            return None;
        }

        let replayed: Vec<SseEvent> = entries
            .into_iter()
            .filter(|e| e.sequence_id > after_sequence_id)
            .map(|e| e.event.clone())
            .collect();
        Some((self.anchor_seq, false, highest_present, replayed))
    }

    /// Aggregate base/redacted JSON byte length across current ring entries.
    /// Lazy / on-demand; excludes database-backed private presentations and
    /// SSE framing, so approximates delivery size.
    /// NOT a hot-path metric: call from the truncation log line or the
    /// `replay_ring_bytes()` ops accessor, not from per-event append.
    fn total_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|e| crate::api::wire::SseWireEvent::replay_payload_size(&e.event).unwrap_or(0))
            .sum()
    }
}

/// What to do with the per-conversation `ReplayRing` when broadcasting an
/// event. The variant is determined at the public-API surface (e.g.
/// `send_persisted_message` selects `Anchor`; `send_seq` selects `Append`),
/// not inferred from the `SseEvent` variant — because two different code
/// paths emit `SseEvent::Message` (persisted vs eager) and the ring
/// lifecycle differs between them.
#[derive(Debug, Clone, Copy)]
enum RingOp {
    /// Reset the ring with `seq` as the new anchor. Used by the persisted
    /// Message broadcast path (the DB row is now durable; ephemeral events
    /// below this seq need not be replayed).
    Anchor,
    /// Append the event to the ring. Used for ephemeral events emitted via
    /// `send_seq` and for eager (non-persisted) Message broadcasts.
    Append,
    /// Broadcast without consuming reconnect replay capacity. Used for
    /// replaceable progress and durable-state-subsumed live projections.
    BroadcastOnly,
}

impl std::fmt::Debug for AdmittedOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdmittedOperation")
            .field("active", &self.fence.is_some())
            .finish()
    }
}

#[derive(Debug)]
enum QueuedBroadcastAuthority {
    Unfenced,
    Admitted(AdmittedOperation),
}

#[derive(Debug)]
struct QueuedBroadcast {
    event: SseEvent,
    seq: i64,
    op: RingOp,
    authority: QueuedBroadcastAuthority,
}

#[derive(Debug, Default)]
struct BroadcastGate {
    reserved_until: Option<i64>,
    queued: Vec<QueuedBroadcast>,
    publication_closed: bool,
}

pub struct PersistedMessageReservationAuthority {
    broadcaster: SseBroadcaster,
    permit: OwnedSemaphorePermit,
}

pub struct ReservedBroadcastRange {
    broadcaster: SseBroadcaster,
    _permit: OwnedSemaphorePermit,
    active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReservePersistedMessageRangeError {
    EmptyRange,
}

impl std::fmt::Display for ReservePersistedMessageRangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyRange => formatter.write_str("persisted-message range must not be empty"),
        }
    }
}

impl PersistedMessageReservationAuthority {
    pub fn reserve_next_range(
        self,
        count: usize,
    ) -> Result<(ReservedBroadcastRange, Vec<i64>), ReservePersistedMessageRangeError> {
        self.reserve_range_after(count, 0)
    }

    pub fn reserve_next_after(
        self,
        sequence_floor: i64,
    ) -> Result<(ReservedBroadcastRange, i64), ReservePersistedMessageRangeError> {
        let (reserved, mut seqs) = self.reserve_range_after(1, sequence_floor)?;
        Ok((
            reserved,
            seqs.pop()
                .expect("single persisted-message reservation has one sequence"),
        ))
    }

    pub fn reserve_range_after(
        self,
        count: usize,
        sequence_floor: i64,
    ) -> Result<(ReservedBroadcastRange, Vec<i64>), ReservePersistedMessageRangeError> {
        if count == 0 {
            return Err(ReservePersistedMessageRangeError::EmptyRange);
        }
        let mut gate = self.broadcaster.gate.lock().expect("BroadcastGate mutex");
        self.broadcaster
            .last_seq
            .fetch_max(sequence_floor, Ordering::AcqRel);
        let mut seqs = Vec::with_capacity(count);
        for _ in 0..count {
            seqs.push(self.broadcaster.next_seq_unlocked());
        }
        gate.reserved_until = seqs.last().copied();
        drop(gate);
        Ok((
            ReservedBroadcastRange {
                broadcaster: self.broadcaster,
                _permit: self.permit,
                active: true,
            },
            seqs,
        ))
    }
}

impl Drop for ReservedBroadcastRange {
    fn drop(&mut self) {
        if self.active {
            self.broadcaster.release_reserved_range();
            self.active = false;
        }
    }
}

pub(crate) struct AdmittedPublication<'a> {
    broadcaster: &'a SseBroadcaster,
    admitted: &'a mut AdmittedOperation,
}

impl AdmittedPublication<'_> {
    fn send(self, event: SseEvent, seq: i64, op: RingOp) -> Result<usize, ()> {
        self.broadcaster
            .send_with_admission(self.admitted, event, seq, op)
    }

    pub(crate) fn event(self, build: impl FnOnce(i64) -> SseEvent) -> Result<usize, ()> {
        let seq = self.broadcaster.next_seq();
        self.send(build(seq), seq, RingOp::Append)
    }

    pub(crate) fn reserved_event(
        self,
        sequence_id: i64,
        build: impl FnOnce(i64) -> SseEvent,
    ) -> Result<usize, ()> {
        self.send(build(sequence_id), sequence_id, RingOp::Append)
    }

    pub(crate) fn persisted_message(self, message: crate::db::Message) -> Result<usize, ()> {
        let seq = message.sequence_id;
        self.broadcaster.observe_seq(seq);
        self.send(
            SseEvent::Message {
                message,
                opening: None,
            },
            seq,
            RingOp::Anchor,
        )
    }

    pub(crate) async fn persisted_opening_message<S: traits::MessageStore + ?Sized>(
        self,
        storage: &S,
        message: crate::db::Message,
    ) -> Result<usize, String> {
        let opening = match storage
            .read_message_continuation_opening(&message.message_id)
            .await
        {
            Ok(opening) => opening.map(crate::api::ContinuationOpeningView::from),
            Err(error) => {
                tracing::error!(message_id = %message.message_id, %error, "committed opening projection read failed");
                let _ = self.event(|sequence_id| SseEvent::Error {
                    sequence_id,
                    error: user_facing_error::UserFacingError::with_action(
                        "read the committed continuation opening",
                    ),
                });
                return Err(error);
            }
        };
        let seq = message.sequence_id;
        self.broadcaster.observe_seq(seq);
        Ok(self
            .send(SseEvent::Message { message, opening }, seq, RingOp::Anchor)
            .unwrap_or(0))
    }

    pub(crate) fn assistant_message(self, message: crate::db::Message) -> Result<usize, ()> {
        let seq = message.sequence_id;
        self.broadcaster.observe_seq(seq);
        self.send(
            SseEvent::Message {
                message,
                opening: None,
            },
            seq,
            RingOp::Append,
        )
    }

    pub(crate) fn message_updated(
        self,
        message_id: String,
        transcript_generation: Option<i64>,
        display_data: serde_json::Value,
        content: crate::db::MessageContent,
    ) -> Result<usize, ()> {
        let seq = self.broadcaster.next_seq();
        self.send(
            SseEvent::MessageUpdated {
                opening: None,
                sequence_id: seq,
                message_id,
                transcript_generation,
                display_data: Some(display_data),
                content: Some(content),
                duration_ms: None,
            },
            seq,
            RingOp::Append,
        )
    }

    pub(crate) fn agent_done(self) -> Result<usize, ()> {
        let seq = self.broadcaster.next_seq();
        self.send(
            SseEvent::AgentDone { sequence_id: seq },
            seq,
            RingOp::Append,
        )
    }

    pub(crate) fn state_change(
        self,
        state: ConvState,
        presentation_mode: String,
        state_updated_at: DateTime<Utc>,
    ) -> Result<usize, ()> {
        let seq = self.broadcaster.next_seq();
        self.send(
            SseEvent::StateChange {
                sequence_id: seq,
                state,
                presentation_mode,
                state_updated_at,
            },
            seq,
            RingOp::Append,
        )
    }

    pub(crate) fn reserved_state_change(
        self,
        sequence_id: i64,
        state: ConvState,
        presentation_mode: String,
        state_updated_at: DateTime<Utc>,
    ) -> Result<usize, ()> {
        self.send(
            SseEvent::StateChange {
                sequence_id,
                state,
                presentation_mode,
                state_updated_at,
            },
            sequence_id,
            RingOp::Append,
        )
    }
}

/// Per-conversation SSE broadcaster with monotonic `sequence_id` allocation.
///
/// Every [`SseEvent`] emitted for a conversation carries a `sequence_id` drawn
/// from a single per-conversation counter. This broadcaster is the sole
/// gateway: callers cannot construct a [`SseEvent`] and broadcast it without
/// first obtaining a `sequence_id` from here, which means the total-order
/// invariant is enforced by the type rather than by caller discipline.
///
/// Three broadcast paths exist:
///
/// 1. **Ephemeral/derived events** (`Token`, `StateChange`, `MessageUpdated`, …) —
///    allocate a fresh id via [`SseBroadcaster::next_seq`] or use
///    [`SseBroadcaster::send_seq`], which hands the id to a construction
///    closure so the caller cannot forget to insert it. These append to
///    the `ReplayRing` so a reconnect mid-turn can replay them.
///
/// Live bash progress and durable-state-subsumed projections are exceptions:
/// they broadcast with the current sequence witness and are not replayed.
///
/// 2. **Persisted `Message` events** already carry a `message.sequence_id`
///    allocated by `add_message` in the DB layer. Use
///    [`SseBroadcaster::send_persisted_message`], which reuses that id,
///    advances the broadcaster's counter past it, and **resets** the
///    `ReplayRing` anchor (the DB row is now durable, so ephemeral events
///    below it are no longer needed for replay).
///
/// 3. **Eager (non-persisted) Message events** are broadcast before their
///    corresponding `persist_checkpoint` runs (see
///    `Effect::BroadcastAssistantMessage`). Use
///    [`SseBroadcaster::send_ephemeral_message`], which appends to the
///    `ReplayRing` like an ephemeral event so reconnecting clients still
///    see the in-flight assistant message. The eventual persisted Message
///    with the same `message_id` will fire path #2, clearing this entry.
#[derive(Clone)]
pub struct SseBroadcaster {
    tx: broadcast::Sender<SseEvent>,
    /// Identity of this in-memory cursor/replay incarnation. Changes whenever
    /// a new broadcaster is created after replay state was lost.
    stream_incarnation: Arc<str>,
    /// Highest `sequence_id` emitted so far for this conversation.
    /// `next_seq()` returns `fetch_add(1)` + 1 atomically; `observe_seq(s)`
    /// bumps this value up to at least `s` so message-originated ids integrate
    /// into the same total order.
    last_seq: Arc<AtomicI64>,
    /// Per-conversation `ReplayRing` (`sse_wire.allium`). Shared across
    /// clones of this `SseBroadcaster` so every broadcast path mutates
    /// the same buffer. Mutex contention is acceptable: every broadcast
    /// is already serialised through tokio's broadcast channel.
    ring: Arc<Mutex<ReplayRing>>,
    /// Queues higher-sequence broadcasts while checkpoint persistence holds a
    /// reserved persisted-message sequence range.
    gate: Arc<Mutex<BroadcastGate>>,
    persisted_message_reservation: Arc<Semaphore>,
    fatal_local_authority_fence: Option<Arc<FatalLocalAuthorityFence>>,
    scanner_kick: Option<Arc<Notify>>,
}

impl SseBroadcaster {
    /// Build a broadcaster from an existing `broadcast::Sender`.
    ///
    /// `initial_last_seq` is the highest `sequence_id` the client can already
    /// have observed (typically `db.get_last_sequence_id(conversation_id)`).
    /// The next allocated id will be `initial_last_seq + 1`.
    ///
    /// The `ReplayRing` is seeded with `anchor_seq = initial_last_seq` so
    /// the first ephemeral event broadcast has its seq strictly greater
    /// than the anchor.
    pub fn from_sender(tx: broadcast::Sender<SseEvent>, initial_last_seq: i64) -> Self {
        let mut ring = ReplayRing::new();
        ring.anchor_seq = initial_last_seq;
        Self {
            tx,
            stream_incarnation: Arc::from(uuid::Uuid::new_v4().to_string()),
            last_seq: Arc::new(AtomicI64::new(initial_last_seq)),
            ring: Arc::new(Mutex::new(ring)),
            gate: Arc::new(Mutex::new(BroadcastGate::default())),
            persisted_message_reservation: Arc::new(Semaphore::new(1)),
            fatal_local_authority_fence: None,
            scanner_kick: None,
        }
    }

    /// Construct a broadcaster with a fresh broadcast channel.
    /// Convenience for call sites that also need the underlying channel's
    /// capacity configured.
    pub fn new(channel_capacity: usize, initial_last_seq: i64) -> Self {
        let (tx, _rx) = broadcast::channel(channel_capacity);
        Self::from_sender(tx, initial_last_seq)
    }

    fn with_fatal_local_authority_fence(mut self, fence: Arc<FatalLocalAuthorityFence>) -> Self {
        self.fatal_local_authority_fence = Some(fence);
        self
    }

    fn with_scanner_kick(mut self, notify: Arc<Notify>) -> Self {
        self.scanner_kick = Some(notify);
        self
    }

    fn fatal_publication_guard(&self) -> Result<Option<AdmittedOperation>, ()> {
        self.fatal_local_authority_fence
            .as_ref()
            .map(FatalLocalAuthorityFence::try_acquire)
            .transpose()
    }

    fn same_channel(&self, other: &Self) -> bool {
        self.tx.same_channel(&other.tx)
    }

    /// Atomically allocate the next `sequence_id` and return it.
    pub fn next_seq(&self) -> i64 {
        let _gate = self.gate.lock().expect("BroadcastGate mutex");
        self.next_seq_unlocked()
    }

    fn next_seq_unlocked(&self) -> i64 {
        self.last_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Bump the internal counter so subsequent `next_seq()` values are strictly
    /// greater than `seq`. No-op if the counter is already past `seq`.
    ///
    /// Called for `Message` events whose `sequence_id` is allocated by the DB
    /// layer — we have to fold those into the same total order without
    /// double-allocating.
    pub fn observe_seq(&self, seq: i64) {
        self.last_seq.fetch_max(seq, Ordering::AcqRel);
    }

    /// Highest `sequence_id` emitted so far. Used to seed `SseEvent::Init`'s
    /// `last_sequence_id` so the client's `applyIfNewer` guard starts at the
    /// correct floor.
    #[allow(dead_code)]
    pub fn current_seq(&self) -> i64 {
        self.last_seq.load(Ordering::Acquire)
    }

    pub fn stream_incarnation(&self) -> &str {
        &self.stream_incarnation
    }

    /// Subscribe to the SSE broadcast stream.
    pub fn subscribe(&self) -> broadcast::Receiver<SseEvent> {
        self.tx.subscribe()
    }

    /// Number of active receivers on the underlying broadcast channel.
    /// Used for diagnostics — a count of 0 when broadcasting means events
    /// are being sent to a channel with no SSE clients subscribed
    /// (possible indicator of the "spinner-forever" stranding scenario).
    pub fn receiver_count(&self) -> usize {
        self.tx.receiver_count()
    }

    /// Send an event that has already been stamped with a `sequence_id`,
    /// applying the requested `ReplayRing` operation atomically with the
    /// broadcast.
    ///
    /// Order: the ring mutation happens **before** the channel send. This
    /// guarantees that any concurrent subscriber observing the ring after
    /// the broadcast sees a state consistent with what the live channel
    /// would deliver — never a state where the broadcast happened but the
    /// ring lifecycle hasn't yet (which would let a fresh subscribe miss
    /// an event in the gap).
    ///
    /// Returns `Ok(receiver_count)` on success, `Err(())` when the channel has
    /// no active receivers. The error payload is discarded on purpose —
    /// `broadcast::error::SendError<SseEvent>` is ~320 bytes, which triggers
    /// clippy's `result_large_err` lint, and every call site here only ever
    /// reads `.is_err()`.
    fn send_with_ring_unlocked(&self, event: SseEvent, seq: i64, op: RingOp) -> Result<usize, ()> {
        match op {
            RingOp::Anchor => {
                self.ring.lock().expect("ReplayRing mutex").reset(seq);
            }
            RingOp::Append => {
                self.ring
                    .lock()
                    .expect("ReplayRing mutex")
                    .append(ReplayRingEntry {
                        event: event.clone(),
                        sequence_id: seq,
                    });
            }
            RingOp::BroadcastOnly => {}
        }
        if matches!(op, RingOp::Anchor)
            || matches!(
                &event,
                SseEvent::MessageUpdated {
                    transcript_generation: Some(_),
                    ..
                }
            )
        {
            if let Some(notify) = &self.scanner_kick {
                notify.notify_one();
            }
        }
        self.tx.send(event).map_err(|_| ())
    }

    fn send_with_ring(&self, event: SseEvent, seq: i64, op: RingOp) -> Result<usize, ()> {
        let authority = match self.fatal_publication_guard()? {
            Some(admitted) => QueuedBroadcastAuthority::Admitted(admitted),
            None => QueuedBroadcastAuthority::Unfenced,
        };
        let mut gate = self.gate.lock().expect("BroadcastGate mutex");
        if gate.publication_closed {
            return Err(());
        }
        if gate
            .reserved_until
            .is_some_and(|reserved_until| seq > reserved_until)
        {
            gate.queued.push(QueuedBroadcast {
                event,
                seq,
                op,
                authority,
            });
            return Ok(self.tx.receiver_count());
        }
        self.send_with_ring_unlocked(event, seq, op)
    }

    pub fn close_publication(&self) {
        let mut gate = self.gate.lock().expect("BroadcastGate mutex");
        gate.queued.clear();
        gate.reserved_until = None;
        gate.publication_closed = true;
    }

    pub async fn persisted_message_reservation_authority(
        &self,
    ) -> PersistedMessageReservationAuthority {
        let permit = self
            .persisted_message_reservation
            .clone()
            .acquire_owned()
            .await
            .expect("persisted-message reservation semaphore is never closed");
        PersistedMessageReservationAuthority {
            broadcaster: self.clone(),
            permit,
        }
    }

    fn release_reserved_range(&self) {
        let mut gate = self.gate.lock().expect("BroadcastGate mutex");
        let mut queued = std::mem::take(&mut gate.queued);
        queued.sort_by_key(|entry| entry.seq);
        if !gate.publication_closed {
            for QueuedBroadcast {
                event,
                seq,
                op,
                authority,
            } in queued
            {
                match authority {
                    QueuedBroadcastAuthority::Unfenced => {
                        let _ = self.send_with_ring_unlocked(event, seq, op);
                    }
                    QueuedBroadcastAuthority::Admitted(_admitted) => {
                        let _ = self.send_with_ring_unlocked(event, seq, op);
                    }
                }
            }
        }
        gate.reserved_until = None;
    }

    /// Emit an ephemeral event at a sequence allocated by
    /// [`Self::persisted_message_reservation_authority`]. This fills the reserved
    /// slot when the persistence operation resolves without a message, so live
    /// clients never observe an unfillable sequence gap.
    pub fn send_reserved_seq(
        &self,
        sequence_id: i64,
        build: impl FnOnce(i64) -> SseEvent,
    ) -> Result<usize, ()> {
        self.send_with_ring(build(sequence_id), sequence_id, RingOp::Append)
    }

    /// Allocate the next `sequence_id`, pass it to `build`, broadcast the
    /// resulting event, and append it to the `ReplayRing` so reconnects
    /// can replay it. The closure's signature forces the caller to place
    /// the id on the event — forgetting is a compile error.
    pub fn send_seq(&self, build: impl FnOnce(i64) -> SseEvent) -> Result<usize, ()> {
        let seq = self.next_seq();
        let event = build(seq);
        self.send_with_ring(event, seq, RingOp::Append)
    }

    /// Broadcast a durable-state-subsumed live projection at the current
    /// sequence witness. It neither allocates a cursor position nor retains
    /// its potentially large payload in the reconnect ring; authoritative init
    /// reconstructs the represented state after a missed event.
    pub fn send_live_projection(&self, build: impl FnOnce(i64) -> SseEvent) -> Result<usize, ()> {
        self.send_broadcast_only(build)
    }

    /// Broadcast a replaceable live-progress event without consuming the
    /// reconnect ring reserved for lifecycle-critical ephemeral events.
    pub fn send_live_progress(&self, build: impl FnOnce(i64) -> SseEvent) -> Result<usize, ()> {
        self.send_broadcast_only(build)
    }

    /// Stamp and send a live-only event while holding the same gate used by
    /// sequenced allocation. A later sequenced event therefore cannot allocate
    /// and reach the channel before this event carrying the earlier witness.
    fn send_broadcast_only(&self, build: impl FnOnce(i64) -> SseEvent) -> Result<usize, ()> {
        let _fatal_guard = self.fatal_publication_guard()?;
        let gate = self.gate.lock().expect("BroadcastGate mutex");
        if gate.publication_closed {
            return Err(());
        }
        let witnessed_seq = self.last_seq.load(Ordering::Acquire);
        let event = build(witnessed_seq);
        self.send_with_ring_unlocked(event, witnessed_seq, RingOp::BroadcastOnly)
    }

    /// Broadcast a persisted `Message` event using the DB-allocated
    /// `message.sequence_id`, advance the broadcaster's counter, AND reset
    /// the `ReplayRing` anchor (the DB row is now durable, so ephemeral
    /// events below this seq are no longer needed for replay).
    #[cfg(test)]
    pub fn send_persisted_message(&self, message: crate::db::Message) -> Result<usize, ()> {
        let seq = message.sequence_id;
        self.observe_seq(seq);
        self.send_with_ring(
            SseEvent::Message {
                message,
                opening: None,
            },
            seq,
            RingOp::Anchor,
        )
    }

    /// Backward-compatible alias for [`SseBroadcaster::send_persisted_message`].
    /// Existing call sites that broadcast persisted messages can keep using
    /// `send_message`; the eager (non-persisted) path is the new entry point
    /// [`SseBroadcaster::send_ephemeral_message`].
    #[cfg(test)]
    pub fn send_message(&self, message: crate::db::Message) -> Result<usize, ()> {
        self.send_persisted_message(message)
    }

    /// Broadcast an eager (non-persisted) `Message` event and append it to
    /// the `ReplayRing` WITHOUT resetting the anchor. Used by
    /// `Effect::BroadcastAssistantMessage` to deliver the in-flight assistant
    /// message during a tool round, before `persist_checkpoint` produces the
    /// durable DB row.
    ///
    /// The eventual persisted Message with the same `message_id` will go
    /// through [`SseBroadcaster::send_persisted_message`] when the tool round
    /// checkpoints, which resets the ring (discarding this entry) and emits
    /// a duplicate `sse_message` that the UI dedups via
    /// `SseMessageDedupReplay`.
    #[cfg(test)]
    pub fn send_ephemeral_message(&self, message: crate::db::Message) -> Result<usize, ()> {
        let seq = message.sequence_id;
        self.observe_seq(seq);
        self.send_with_ring(
            SseEvent::Message {
                message,
                opening: None,
            },
            seq,
            RingOp::Append,
        )
    }

    pub(crate) fn admitted_publication<'a>(
        &'a self,
        admitted: &'a mut AdmittedOperation,
    ) -> AdmittedPublication<'a> {
        AdmittedPublication {
            broadcaster: self,
            admitted,
        }
    }

    fn send_with_admission(
        &self,
        admitted: &mut AdmittedOperation,
        event: SseEvent,
        seq: i64,
        op: RingOp,
    ) -> Result<usize, ()> {
        let mut gate = self.gate.lock().expect("BroadcastGate mutex");
        if gate.publication_closed {
            return Err(());
        }
        if gate
            .reserved_until
            .is_some_and(|reserved_until| seq > reserved_until)
        {
            gate.queued.push(QueuedBroadcast {
                event,
                seq,
                op,
                authority: QueuedBroadcastAuthority::Admitted(admitted.reborrow()),
            });
            return Ok(self.tx.receiver_count());
        }
        self.send_with_ring_unlocked(event, seq, op)
    }

    /// Atomic snapshot of the `ReplayRing` for delivery in `SseEvent::Init`.
    ///
    /// Returns `(anchor, truncated, highest_seq, events)`. See
    /// [`ReplayRing::snapshot`] for `highest_seq` semantics — it is the
    /// floor the caller uses to set `Init.last_sequence_id`.
    /// Returns `(pending_anchor_sequence_id, pending_truncated,
    /// pending_events)`. When truncated, `pending_events` is empty — forcing
    /// a full DB-only resync on the client side per the Q3 resolution in
    /// `sse_wire.allium`.
    pub fn snapshot_pending(&self) -> (i64, bool, i64, Vec<SseEvent>) {
        self.ring.lock().expect("ReplayRing mutex").snapshot()
    }

    /// Replay-only snapshot starting strictly after `after_sequence_id`.
    /// Returns `None` when the ring cannot safely serve that cursor, signalling
    /// callers to fall back to the existing full-init / DB-backed resync path.
    pub fn snapshot_pending_after(
        &self,
        after_sequence_id: i64,
    ) -> Option<(i64, bool, i64, Vec<SseEvent>)> {
        self.ring
            .lock()
            .expect("ReplayRing mutex")
            .snapshot_after(after_sequence_id)
    }

    /// Aggregate serialised byte size of `ReplayRing` entries, computed
    /// on demand. Observability-only; exposed for callers that want to
    /// surface the metric (e.g. a future ops dashboard / Prometheus gauge).
    ///
    /// Cost: O(entries) serialisations. Do not call on the hot path —
    /// scrape periodically from a gauge collector or read at truncation
    /// time only.
    #[allow(dead_code)]
    pub fn replay_ring_bytes(&self) -> usize {
        self.ring.lock().expect("ReplayRing mutex").total_bytes()
    }
}

/// Typed update for conversation metadata pushed mid-session.
/// Each field is `Option` — only populated fields are serialized to the client.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ConversationMetadataUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conv_mode_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_scope_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continued_in_conv_id: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CachedPrSummary {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub display_state: phoenix_core::domain::pr_display_state::PrDisplayState,
    pub base: String,
    pub head: String,
    pub feedback_status: phoenix_core::domain::pr_feedback_status::PrFeedbackStatus,
}

/// A conversation enriched with derived display fields for the API layer.
///
/// Produces the same JSON shape as the old `conversation_to_json()` `Value`:
/// all `Conversation` fields at the top level (via `#[serde(flatten)]`) plus
/// the extra display fields.
pub(crate) fn public_conversation_state(state: &ConvState) -> serde_json::Value {
    match state {
        ConvState::AwaitingTaskApproval {
            task_file,
            title,
            priority,
            plan,
            ..
        } => serde_json::json!({
            "type": "awaiting_task_approval",
            "task_file": task_file,
            "title": title,
            "priority": priority,
            "plan": plan,
        }),
        ConvState::ServerOverloadRetrying { retry } => serde_json::json!({
            "type": "server_overload_retrying",
            "attempt": retry.attempt,
            "max_attempts": phoenix_core::domain::retry_policy::OVERLOAD_MAX_ATTEMPTS,
            "target": match &retry.target {
                phoenix_core::domain::sm_state::ServerOverloadTarget::Ordinary => "ordinary",
                phoenix_core::domain::sm_state::ServerOverloadTarget::Continuation { .. } => "continuation",
            },
            "retry_at": match &retry.phase {
                phoenix_core::domain::sm_state::ServerOverloadPhase::Waiting { retry_at } => {
                    Some(retry_at)
                }
                phoenix_core::domain::sm_state::ServerOverloadPhase::InFlight => None,
            },
        }),
        _ => serde_json::to_value(state).unwrap_or(serde_json::Value::Null),
    }
}

#[cfg(test)]
mod public_overload_state_tests {
    use super::*;
    use phoenix_core::domain::sm_state::{
        ServerOverloadPhase, ServerOverloadRetry, ServerOverloadTarget,
    };

    #[test]
    fn public_projection_exposes_only_overload_target_discriminator() {
        let now = chrono::Utc::now();
        let projected = public_conversation_state(&ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Continuation {
                    operation_id: "private-operation".into(),
                    rejected_tool_calls: vec![],
                },
                phase: ServerOverloadPhase::InFlight,
                attempt: 2,
                started_at: now,
                deadline_at: now + chrono::Duration::seconds(120),
                logical_request_id: "private-request".into(),
                model_id: "private-model".into(),
            },
        });
        assert_eq!(projected["target"], "continuation");
        assert!(projected.get("retry").is_none());
        assert!(projected.get("operation_id").is_none());
        assert!(projected.get("logical_request_id").is_none());
        assert!(projected.get("model_id").is_none());
    }
}

#[derive(Debug, Clone)]
pub struct PresentationConversation(pub crate::db::Conversation);

impl serde::Serialize for PresentationConversation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut value = serde_json::to_value(&self.0).map_err(serde::ser::Error::custom)?;
        let object = value
            .as_object_mut()
            .ok_or_else(|| serde::ser::Error::custom("Conversation must serialize as an object"))?;
        object.remove("product_conversation_id");
        object.insert(
            "state".to_string(),
            public_conversation_state(&self.0.state),
        );
        value.serialize(serializer)
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct EnrichedConversation {
    #[serde(flatten)]
    pub inner: PresentationConversation,
    pub conv_mode_label: String,
    pub branch_name: Option<String>,
    pub worktree_path: Option<String>,
    pub base_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    /// The server-user's `$SHELL` (REQ-TERM-002), used by the frontend to
    /// tailor the OSC 133 enablement snippet (REQ-TERM-017).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// The server-user's `$HOME` (REQ-SEED-*), used by the frontend to spawn
    /// seeded conversations scoped to the user's home directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_dir: Option<String>,
    /// Slug of the seed parent conversation, resolved for the UI breadcrumb
    /// (REQ-SEED-003). `None` if `inner.seed_parent_id` is `None` or the
    /// parent has been deleted — the UI renders unlinked text in the latter
    /// case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed_parent_slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creation_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creation_error: Option<String>,
    /// Slug of the sub-agent's parent conversation, resolved for the UI
    /// breadcrumb. `None` if `inner.parent_conversation_id` is `None` (the
    /// conversation is not a sub-agent) or the parent has been deleted — the
    /// UI renders unlinked text in the latter case. Mirrors `seed_parent_slug`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_conversation_slug: Option<String>,
    /// Whether the conversation currently has a live browser session in
    /// `BrowserSessionManager`. Read directly from the manager's `HashMap`
    /// at hydration — single source of truth, no parallel bool. The
    /// running session is updated via `SseEvent::BrowserSessionState`
    /// after init.
    pub browser_session_active: bool,
    /// True when the in-app terminal for this conversation attaches to a
    /// per-conversation tmux session (the default whenever `tmux` is on
    /// PATH; see `TmuxRegistry::binary_available`). The UI uses this to
    /// label terminal-selection snippets with `tmux pane main:1.0` (first
    /// window 1 because `base-index 1` in `tools/tmux/server.conf`, first
    /// pane 0), hinting to the LLM that the existing `tmux` tool can pull
    /// the full pane on follow-up. False when the PTY runs a direct
    /// `$SHELL`.
    pub terminal_uses_tmux: bool,
    /// `ResourceScopeKey::stable_key()` for this conversation's resolved `ResourceScopeKey`.
    /// The frontend uses it to build the work-scope inventory URL
    /// (`GET /api/work-scope/:scope_key/inventory`). Resolved from the
    /// conversation id + worktree path, the same inputs the
    /// `browser_session_active` lookup uses.
    pub work_scope_key: String,
    /// Compact DB-backed PR association for this conversation's work scope.
    /// Rich status still comes from the PR status endpoint; this snapshot is
    /// only enough to render a stable PR link before that refresh completes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_pr: Option<CachedPrSummary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum TranscriptCoverage {
    /// The init snapshot contains the complete persisted transcript.
    Complete,
    /// The init snapshot contains only the newest persisted transcript suffix.
    Tail,
    /// The init intentionally omits persisted messages because the reconnect
    /// cursor proves the client already has them. The client must retain its
    /// existing complete-or-tail coverage state.
    Preserve,
}

#[derive(Debug, Clone)]
pub enum InitTranscript {
    Complete(Vec<crate::db::Message>),
    Tail(Vec<crate::db::Message>),
    Preserve,
}

impl InitTranscript {
    pub fn into_parts(self) -> (Vec<crate::db::Message>, TranscriptCoverage) {
        match self {
            Self::Complete(messages) => (messages, TranscriptCoverage::Complete),
            Self::Tail(messages) => (messages, TranscriptCoverage::Tail),
            Self::Preserve => (Vec::new(), TranscriptCoverage::Preserve),
        }
    }

    #[cfg(test)]
    pub fn messages(&self) -> &[crate::db::Message] {
        match self {
            Self::Complete(messages) | Self::Tail(messages) => messages,
            Self::Preserve => &[],
        }
    }

    #[cfg(test)]
    pub const fn coverage(&self) -> TranscriptCoverage {
        match self {
            Self::Complete(_) => TranscriptCoverage::Complete,
            Self::Tail(_) => TranscriptCoverage::Tail,
            Self::Preserve => TranscriptCoverage::Preserve,
        }
    }
}

/// Events sent to SSE clients.
///
/// Replayable variants carry a `sequence_id` drawn from the conversation's
/// monotonic counter. Live-only projections carry the current counter as an
/// ordering witness without allocating a replay cursor. Stamping is the
/// responsibility of [`SseBroadcaster`] — do not hand-craft values at call sites.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum SseEvent {
    Init {
        /// Snapshot's own place in the total order. On init this equals
        /// `last_sequence_id` — the snapshot is itself an event.
        sequence_id: i64,
        conversation: Box<EnrichedConversation>,
        transcript: InitTranscript,
        /// Durable server-authoritative steering queue at snapshot time.
        steering_messages: Vec<crate::state_machine::event::SteerEntry>,
        agent_working: bool,
        /// Presentation mode for UI display (`idle`/`working`/`needs_action`/`error`/`done`)
        presentation_mode: String,
        /// Highest `sequence_id` ever emitted for this conversation — what the
        /// client seeds `atom.lastSequenceId` with so subsequent
        /// `applyIfNewer` checks start at the right floor.
        last_sequence_id: i64,
        /// Identity of the in-memory replay/cursor incarnation. A changed id
        /// tells reconnecting clients to reset ephemeral sequence state.
        stream_incarnation: String,
        /// Current context window usage in tokens
        context_window_size: u64,
        /// Human-readable project name derived from the repo root directory name.
        project_name: Option<String>,
        /// Conversation-level transcript/replica generation for invalidating
        /// stale incremental transcript state on reconnect.
        transcript_generation: i64,
        /// `sequence_id` of the most recent persisted Message at subscribe
        /// time. Every entry in `pending_events` has `sequence_id` strictly
        /// greater than this. Equals `initial_last_seq` for a fresh
        /// conversation with no broadcasts since the last persisted Message
        /// (or no persisted Messages yet). See `sse_wire.allium`
        /// `InitSnapshot.pending_anchor_sequence_id`.
        pending_anchor_sequence_id: i64,
        /// `ReplayRing` contents at subscribe time: ephemeral SSE events
        /// broadcast since the last persisted Message anchor that have not
        /// yet been folded into a durable DB row. The client reducer replays
        /// these through its per-event rules after applying the DB snapshot
        /// so a reconnect mid-turn resumes the in-flight view (streaming
        /// tokens, current tool phase, eager assistant message before its
        /// tool round completes). Empty when `pending_truncated = true`
        /// (force full resync; see `sse_wire.allium` Q3 resolution).
        pending_events: Vec<SseEvent>,
        /// True iff the `ReplayRing` overflowed since the last anchor and
        /// `pending_events` is therefore empty by construction. The client
        /// renders the DB snapshot and waits for the next live event to
        /// repopulate the in-flight UI.
        pending_truncated: bool,
        opening: Option<crate::api::ContinuationOpeningView>,
    },
    /// A newly-persisted message joins the conversation. Uses `message.sequence_id`
    /// as its envelope `sequence_id` — no separate field needed because
    /// `message.sequence_id` is already the DB-allocated id and, thanks to
    /// [`SseBroadcaster::send_message`], folds into the broadcaster's counter.
    Message {
        message: crate::db::Message,
        opening: Option<crate::api::ContinuationOpeningView>,
    },
    /// An existing message's mutable fields changed. Carries only the delta —
    /// `message_id` is the target; `sequence_id` is the envelope id used by
    /// the client reducer for dedup (task 02675). The message's persistent
    /// `sequence_id` is immutable and not repeated here.
    MessageUpdated {
        opening: Option<crate::api::ContinuationOpeningView>,
        sequence_id: i64,
        message_id: String,
        /// Conversation transcript generation after a persisted mutation commits.
        transcript_generation: Option<i64>,
        display_data: Option<serde_json::Value>,
        content: Option<crate::db::MessageContent>,
        /// Typed tool-execution duration in milliseconds, emitted alongside
        /// the tool-result `Message` event so the client can display elapsed
        /// time without an opaque `display_data` parse. `None` when emitting
        /// from non-tool-result paths (e.g. sub-agent summary).
        duration_ms: Option<u64>,
    },
    StateChange {
        sequence_id: i64,
        /// Full typed conversation state
        state: ConvState,
        /// Presentation mode for UI display (`idle`/`working`/`needs_action`/`error`/`done`)
        presentation_mode: String,
        /// Server clock at which the conversation entered this state — the
        /// same `Conversation.state_updated_at` value the runtime bumps on
        /// every state transition. Specs: `specs/working-phase-visibility/`
        /// REQ-WPV-001.
        state_updated_at: DateTime<Utc>,
    },
    /// Ephemeral streaming token. Not persisted, but still carries a
    /// `sequence_id` from the same counter so reconnects don't strand tokens
    /// behind a per-connection closure counter (task 02675 fixes the
    /// `lastSequence` leapfrog stall).
    Token {
        sequence_id: i64,
        text: String,
        request_id: String,
    },
    /// Emitted exactly once per LLM request immediately before the first
    /// `Token` event for that request, so the client can transition the
    /// `StateBar`'s base reason from `awaiting LLM response Ns` (pre-first-byte)
    /// to `streaming` (post-first-byte) per REQ-WPV-007. NOT emitted
    /// when an LLM request completes with zero tokens (errors, early
    /// termination). Spec: `specs/working-phase-visibility/`.
    LlmFirstByte {
        sequence_id: i64,
        /// Matches the `request_id` carried on `Token` events for the same
        /// LLM request, so the client can correlate the first-byte
        /// transition with the right `StateBar` phase.
        request_id: String,
    },
    /// Retry-context marker emitted from the executor's
    /// `Effect::ScheduleRetry` handler immediately before the spawned
    /// backoff sleep. Carries everything the `StateBar`'s retry suffix
    /// needs — `(retry K/N <reason>)` per
    /// specs/working-phase-visibility/ REQ-WPV-003 — so the user can
    /// distinguish "rate-limit retry storm" from a wedged server during
    /// the otherwise-silent backoff window. Replays via the ephemeral
    /// SSE ring so mid-backoff reconnects reconstruct the suffix.
    /// Specs: `specs/llm-retry-visibility/`, REQ-LRV-001 .. REQ-LRV-003.
    LlmAttempt {
        sequence_id: i64,
        /// 1-indexed attempt this retry is scheduled FOR; matches the
        /// `state.attempt` carried on the next `StateChange`.
        attempt: u32,
        /// Retry-budget ceiling (`MAX_RETRY_ATTEMPTS` from the state
        /// machine — currently 3). Carried per-event so a future
        /// per-provider policy is wire-compatible without a spec change.
        max_attempts: u32,
        /// Classified reason — one of `rate_limit`, `server_error`,
        /// `network` (the retryable subset of `LlmErrorKind`).
        reason: phoenix_llm::LlmAttemptReason,
        /// `delay` from `Effect::ScheduleRetry`, in milliseconds.
        /// Informational at v1 (the client doesn't count down); the
        /// field exists so a future "backing off Ns" sub-display can be
        /// added without a wire change.
        backing_off_ms: u64,
        /// Upstream quota window reset timestamp when the rate-limit
        /// response included one (`None` for `server_error` / `network`
        /// retries and for `rate_limit` retries whose 429 lacked a
        /// `resets_at`). RFC3339 string on the wire.
        resets_at: Option<chrono::DateTime<chrono::Utc>>,
    },
    AgentDone {
        sequence_id: i64,
    },
    /// Emitted once when a conversation's `is_terminal()` first becomes true.
    /// Consumed by the terminal subsystem to tear down any active PTY session.
    ConversationBecameTerminal {
        sequence_id: i64,
    },
    /// Pushed when conversation metadata changes mid-session (e.g., cwd/mode after approval).
    /// Typed struct instead of `Value` — the executor knows exactly which fields changed.
    ConversationUpdate {
        sequence_id: i64,
        update: ConversationMetadataUpdate,
    },
    /// User-facing error for the SSE `error` channel. Carries a typed
    /// payload (task 24682) so internal `Debug`-format strings cannot
    /// accidentally leak — every construction goes through
    /// `runtime::user_facing_error`.
    Error {
        sequence_id: i64,
        error: user_facing_error::UserFacingError,
    },
    /// Browser session liveness changed for this conversation. Emitted on
    /// the create edge (`active = true`, fired only on actual `HashMap`
    /// insertion in `BrowserSessionManager::get_session`) and the destroy
    /// edge (`active = false`, fired only when a session was actually
    /// removed — kill, idle cleanup). The UI uses this to drive the live
    /// "browser session running" indicator without inferring it from the
    /// presence of `browser_*` tool calls in message history.
    BrowserSessionState {
        sequence_id: i64,
        active: bool,
    },
    /// Ephemeral bounded/rate-limited live output snapshot for one in-flight
    /// bash tool call. Live-only and keyed by `tool_use_id` so client tool
    /// widgets can attach without parsing tool result messages.
    BashToolProgress {
        sequence_id: i64,
        tool_use_id: String,
        progress: BashToolProgress,
    },
    /// A steering message was accepted and queued for delivery when the
    /// conversation next reaches `Idle`. The UI uses this to show the message
    /// with a "Queued" indicator instead of "Sending...". Live-only; init
    /// reconstructs the authoritative durable queue.
    SteerMessageQueued {
        sequence_id: i64,
        message: crate::state_machine::event::SteerEntry,
        /// Zero-based position in the steering queue.
        queue_position: usize,
    },
    /// A queued steering message was cancelled before delivery. Live-only;
    /// init reconstructs the authoritative durable queue.
    SteerMessageCancelled {
        sequence_id: i64,
        message_id: String,
    },
    /// Codex-bridge quota snapshot. Emitted once per turn on success (parsed
    /// from `x-codex-*` response headers in `openai.rs::complete_streaming`)
    /// and once on a terminal 429 (replayed from `UsageLimitReached.details`
    /// in `runtime/executor.rs`). Ephemeral — not persisted server-side. The
    /// client stores the latest snapshot in a module-level store and clears
    /// it on codex sign-out / account switch (SSE disconnects alone do not
    /// invalidate the snapshot — the account is unchanged across reconnects).
    RateLimitSnapshot {
        sequence_id: i64,
        snapshot: phoenix_llm::QuotaDetails,
    },
    /// A work-affine resource in this conversation's `ResourceScopeKey` changed
    /// state (bash handle spawned / went terminal / was killed, or a browser
    /// session crossed a liveness edge). Carries the full refreshed
    /// `WorkScopeInventory` snapshot — not a delta (REQ-WSUI-007) — assembled
    /// from the live registries by the work-scope bridge. The UI panel
    /// updates from this without re-polling the pull endpoint.
    WorkScopeUpdate {
        sequence_id: i64,
        inventory: phoenix_core::domain::work_scope_inventory::WorkScopeInventory,
    },
}

fn approved_managed_registry(
    mode: &ConvMode,
    authority: crate::work_scope::ResourceAuthority,
    approved_objective: Option<&phoenix_core::task_handoff::ApprovedTaskSnapshot>,
    agents: Vec<phoenix_agents::AgentDefinition>,
    writing_tools: crate::tools::WritingConversationTools,
) -> Result<Option<ToolRegistry>, String> {
    if authority != crate::work_scope::ResourceAuthority::Work
        || approved_objective.is_none()
        || !matches!(
            mode,
            ConvMode::Explore { .. } | ConvMode::DetachedProductCreation { .. }
        )
    {
        return Ok(None);
    }
    ToolRegistry::git_backed_writing_parent(agents, writing_tools).map(Some)
}

fn sub_agent_registry_for_authority(
    authority: crate::work_scope::ResourceAuthority,
    policy: ExploreToolPolicy,
) -> ToolRegistry {
    match authority {
        crate::work_scope::ResourceAuthority::Restricted => {
            ToolRegistry::for_subagent_explore(policy)
        }
        crate::work_scope::ResourceAuthority::Work => ToolRegistry::for_subagent_work(),
    }
}

pub(crate) fn conversation_attachment_retains_work_scope(conv: &crate::db::Conversation) -> bool {
    use phoenix_core::domain::sm_state::ConvState;

    if conv.archived {
        return false;
    }
    match &conv.state {
        ConvState::ContextExhausted { .. } => conv.continued_in_conv_id.is_none(),
        state if state.is_terminal() => false,
        _ => true,
    }
}

pub(crate) async fn conversation_retains_work_scope(
    db: &crate::db::Database,
    conv: &crate::db::Conversation,
) -> Result<bool, crate::db::DbError> {
    let admission = db.message_target_admission(&conv.id).await?;
    if matches!(
        admission,
        crate::db::MessageTargetAdmission::Aggregate(
            crate::db::ProductConversationAdmission::History(_)
        )
    ) {
        return Ok(false);
    }
    if conversation_attachment_retains_work_scope(conv) {
        return Ok(true);
    }
    if !conv.archived || conv.state.is_terminal() {
        return Ok(false);
    }
    Ok(matches!(
        admission,
        crate::db::MessageTargetAdmission::Aggregate(
            crate::db::ProductConversationAdmission::Accepted { .. }
        )
    ))
}

pub(crate) async fn conversation_retains_work_scope_for_reclamation(
    db: &crate::db::Database,
    conv: &crate::db::Conversation,
) -> Result<bool, crate::db::DbError> {
    match db.message_target_admission(&conv.id).await? {
        crate::db::MessageTargetAdmission::Aggregate(
            crate::db::ProductConversationAdmission::Accepted { .. }
            | crate::db::ProductConversationAdmission::Refused(_),
        ) => Ok(true),
        crate::db::MessageTargetAdmission::Aggregate(
            crate::db::ProductConversationAdmission::History(product_conversation_id),
        ) => Ok(db
            .get_active_close_projection_for_product(&product_conversation_id)
            .await?
            .is_some()),
        crate::db::MessageTargetAdmission::StandaloneAvailable
        | crate::db::MessageTargetAdmission::StandaloneArchived => {
            Ok(conversation_attachment_retains_work_scope(conv))
        }
    }
}

fn conversation_resource_scope(conv: &crate::db::Conversation) -> Option<ResourceScopeKey> {
    if conv.runtime_role == crate::work_scope::RuntimeRole::Coordinator {
        return Some(ResourceScopeKey::Coordinator);
    }
    match conv.attached_work_scope_id.clone() {
        Some(scope) => Some(ResourceScopeKey::Work(scope)),
        None if conv.runtime_role == crate::work_scope::RuntimeRole::SubAgent => {
            Some(ResourceScopeKey::Unattached(conv.id.clone()))
        }
        None if conv.runtime_role == crate::work_scope::RuntimeRole::Coordinator => {
            Some(ResourceScopeKey::Coordinator)
        }
        None => None,
    }
}

async fn accepts_browser_scope_event(
    db: &crate::db::Database,
    conv: &crate::db::Conversation,
) -> bool {
    crate::resource_authority::resolve_resource_authority(db, conv)
        .await
        .is_ok_and(|authority| authority.authority == crate::work_scope::ResourceAuthority::Work)
}

impl RuntimeManager {
    pub(crate) fn live_materialized_handle_count(&self) -> Option<u64> {
        self.runtimes
            .try_read()
            .ok()
            .and_then(|runtimes| u64::try_from(runtimes.len()).ok())
    }

    pub fn new(
        db: Database,
        llm_registry: Arc<ModelRegistry>,
        platform: PlatformCapability,
        mcp_manager: Arc<crate::tools::mcp::McpClientManager>,
        credential_helper: Option<Arc<phoenix_llm::CredentialHelper>>,
    ) -> Self {
        let message_retriever = Arc::new(db.fts_retriever());
        Self::new_with_message_retriever(
            db,
            llm_registry,
            message_retriever,
            platform,
            mcp_manager,
            credential_helper,
        )
    }

    pub fn new_with_message_retriever(
        db: Database,
        llm_registry: Arc<ModelRegistry>,
        message_retriever: Arc<dyn crate::db::MessageRetriever>,
        platform: PlatformCapability,
        mcp_manager: Arc<crate::tools::mcp::McpClientManager>,
        credential_helper: Option<Arc<phoenix_llm::CredentialHelper>>,
    ) -> Self {
        Self::new_with_message_retriever_and_runtime_env(
            db,
            llm_registry,
            message_retriever,
            platform,
            mcp_manager,
            credential_helper,
            &phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect(),
        )
    }

    #[allow(clippy::too_many_lines)]
    pub fn new_with_message_retriever_and_runtime_env(
        db: Database,
        llm_registry: Arc<ModelRegistry>,
        message_retriever: Arc<dyn crate::db::MessageRetriever>,
        platform: PlatformCapability,
        mcp_manager: Arc<crate::tools::mcp::McpClientManager>,
        credential_helper: Option<Arc<phoenix_llm::CredentialHelper>>,
        runtime_env: &phoenix_core::runtime_env::PhoenixRuntimeEnvironment,
    ) -> Self {
        let (spawn_tx, spawn_rx) = mpsc::channel(32);
        let (cancel_tx, cancel_rx) = mpsc::channel(32);
        // Browser session lifecycle channel. Unbounded because the volume is
        // O(user-clicks-on-browser-tools) — a tightly bounded channel could
        // drop edges and desync the UI's "session live" indicator. The
        // matching `Receiver` is consumed by `start_browser_lifecycle_bridge`.
        let (browser_lifecycle_tx, browser_lifecycle_rx) = mpsc::unbounded_channel();
        // Bash state-transition channel (spawn / terminal / kill). Unbounded
        // for the same reason as the browser channel: dropping an edge would
        // desync the work-scope panel's view of the scope's resources.
        let (bash_lifecycle_tx, bash_lifecycle_rx) = mpsc::unbounded_channel();
        // Tmux state-transition channel (entry created / status change /
        // cascade removal). Unbounded for the same reason as the bash
        // channel: dropping an edge would leave the work-scope panel showing
        // a stale tmux row (notably: a terminal-only conversation whose
        // tmux entry never reaches the panel).
        let (tmux_lifecycle_tx, tmux_lifecycle_rx) = mpsc::unbounded_channel();
        // Browser-edge → work-scope forward channel. The browser lifecycle
        // bridge sends the affected scope here after broadcasting its own
        // edge, so the work-scope bridge re-broadcasts a `WorkScopeUpdate`.
        let (work_scope_browser_tx, work_scope_browser_rx) = mpsc::unbounded_channel();
        let (creation_kick_tx, creation_kick_rx) = watch::channel(0u64);
        let (direct_turn_kick_tx, direct_turn_kick_rx) = watch::channel(0u64);
        let (aggregate_event_tx, _) = broadcast::channel(SSE_BROADCAST_CAPACITY);
        let fatal_local_authority_fence = FatalLocalAuthorityFence::new();
        let bash_handles = Arc::new(BashHandleRegistry::with_lifecycle_sink(Some(
            bash_lifecycle_tx,
        )));
        let terminals = crate::terminal::ActiveTerminals::new();
        let work_scope_load = crate::api::work_scope_load::WorkScopeLoadService::new(
            &bash_handles,
            crate::api::resource_monitor::ResourceMonitor::new(),
            terminals.clone(),
        );
        Self {
            db,
            llm_registry,
            message_retriever,
            platform,
            browser_sessions: BrowserSessionManager::with_lifecycle_sink_and_runtime_env(
                Some(browser_lifecycle_tx),
                runtime_env,
            ),
            runtime_home: runtime_env.home().to_path_buf(),
            bash_handles,
            work_scope_load,
            tmux_registry: Arc::new(TmuxRegistry::with_lifecycle_sink(Some(tmux_lifecycle_tx))),
            mcp_manager,
            terminals,
            close_retirement_leases: AsyncMutex::new(
                close_retirement::CloseResourceLeaseStore::default(),
            ),
            #[cfg(test)]
            clean_close_writer_fixture: false,
            close_retirement_execution: ConversationMutexGates::default(),
            waiting_generic_close_owners: AsyncMutex::new(HashMap::new()),
            scheduled_close_rechecks: std::sync::Mutex::new(HashSet::new()),
            runtimes: RwLock::new(HashMap::new()),
            runtime_creations: AsyncMutex::new(HashMap::new()),
            primary_actor_lifetimes: std::sync::Mutex::new(HashMap::new()),
            conversation_admissions: AsyncMutex::new(HashMap::new()),
            subagent_dispatch: ConversationMutexGates::default(),
            #[cfg(test)]
            runtime_materialization_panics: AsyncMutex::new(HashSet::new()),
            #[cfg(test)]
            #[cfg(test)]
            #[cfg(test)]
            #[cfg(test)]
            #[cfg(test)]
            runtime_materialization_barriers: AsyncMutex::new(HashMap::new()),
            #[cfg(test)]
            subagent_cancel_dispatch_barriers: AsyncMutex::new(HashMap::new()),
            #[cfg(test)]
            steering_enqueue_handle_barriers: AsyncMutex::new(HashMap::new()),
            #[cfg(test)]
            runtime_exit_barriers: AsyncMutex::new(HashMap::new()),
            #[cfg(test)]
            native_admission_prewrite_barrier: AsyncMutex::new(None),
            #[cfg(test)]
            browser_retirement_barrier: AsyncMutex::new(None),
            #[cfg(test)]
            #[cfg(test)]
            creation_worker_idle_signal: Mutex::new(None),
            #[cfg(test)]
            product_creation_claim_guard_policy: Mutex::new(None),
            #[cfg(test)]
            terminal_cleanup_barrier: AsyncMutex::new(None),
            #[cfg(test)]
            bash_reconciliation_barrier: AsyncMutex::new(None),
            #[cfg(test)]
            runtime_authority_transfer_barrier: AsyncMutex::new(None),
            #[cfg(test)]
            runtime_authority_sealed_barrier: AsyncMutex::new(None),
            #[cfg(test)]
            runtime_result_fixed_barrier: AsyncMutex::new(None),
            #[cfg(test)]
            fatal_runtime_map_barrier: AsyncMutex::new(None),
            message_acceptance: ConversationMutexGates::default(),
            product_message_admission: ConversationMutexGates::default(),
            remote_goal_apply: ConversationMutexGates::default(),
            #[cfg(test)]
            remote_goal_apply_arrivals: AsyncMutex::new(HashMap::new()),
            steering_projection: ConversationMutexGates::default(),
            evicted_broadcasters: RwLock::new(HashMap::new()),
            aggregate_event_tx,
            startup_obligated_conversations: RwLock::new(HashSet::new()),
            evicted_model_upgrades: RwLock::new(HashMap::new()),
            spawn_tx,
            spawn_rx: RwLock::new(Some(spawn_rx)),
            cancel_tx,
            cancel_rx: RwLock::new(Some(cancel_rx)),
            credential_helper,
            browser_lifecycle_rx: RwLock::new(Some(browser_lifecycle_rx)),
            bash_lifecycle_rx: RwLock::new(Some(bash_lifecycle_rx)),
            tmux_lifecycle_rx: RwLock::new(Some(tmux_lifecycle_rx)),
            work_scope_browser_tx,
            work_scope_browser_rx: RwLock::new(Some(work_scope_browser_rx)),
            creation_kick_tx,
            creation_kick_rx: RwLock::new(Some(creation_kick_rx)),
            direct_turn_kick_tx,
            direct_turn_kick_rx: RwLock::new(Some(direct_turn_kick_rx)),
            coordinator_scanner: crate::coordinator_scanner::ScannerWake::default(),
            fatal_local_authority_fence,
        }
    }

    #[must_use]
    pub fn runtime_home(&self) -> &std::path::Path {
        &self.runtime_home
    }

    /// Get the detected platform capability
    #[allow(dead_code)]
    pub fn platform(&self) -> PlatformCapability {
        self.platform.clone()
    }

    pub(crate) fn signal_fatal_local_authority(&self, boundary: &'static str) {
        self.fatal_local_authority_fence.close(boundary);
    }

    pub(crate) fn observed_local_authority_failure_boundary(&self) -> Option<&'static str> {
        *self.fatal_local_authority_fence.tx.borrow()
    }

    pub(crate) fn require_startup_local_authority(
        &self,
    ) -> Result<(), crate::FatalLocalAuthorityExit> {
        self.require_local_authority_admission()
            .map_err(|_| crate::FatalLocalAuthorityExit)
    }

    fn require_local_authority_admission(&self) -> Result<(), String> {
        if self.fatal_local_authority_is_latched() {
            Err("runtime admission closed after fatal local authority loss".to_string())
        } else {
            Ok(())
        }
    }

    fn propagate_fatal_runtime_exit(
        &self,
        disposition: executor::RuntimeExitDisposition,
        boundary: &'static str,
    ) {
        if disposition == executor::RuntimeExitDisposition::FatalLocalAuthorityLoss {
            self.signal_fatal_local_authority(boundary);
        }
    }

    async fn handle_primary_runtime_exit(
        &self,
        conversation: &crate::db::Conversation,
        disposition: executor::RuntimeExitDisposition,
    ) {
        self.propagate_fatal_runtime_exit(disposition, "primary conversation runtime");
        #[cfg(test)]
        if let Some(barrier) = self
            .runtime_exit_barriers
            .lock()
            .await
            .remove(&conversation.id)
        {
            barrier.wait().await;
        }
        self.handle_runtime_exit(conversation, disposition).await;
    }

    pub(crate) async fn fence_fatal_local_authority(&self) {
        self.fatal_local_authority_fence
            .close("fatal_local_authority_fence");
        self.drain_closed_runtime_authority("fatal authority fence")
            .await;
    }

    pub(crate) fn begin_process_shutdown(&self) {
        self.fatal_local_authority_fence
            .close_for_process_shutdown();
    }

    pub(crate) async fn drain_process_shutdown(&self) {
        self.drain_closed_runtime_authority("process shutdown")
            .await;
    }

    async fn drain_closed_runtime_authority(&self, label: &'static str) {
        let shutdown = async {
            self.fatal_local_authority_fence.wait_for_owners().await;
            let reserved: Vec<_> = self
                .evicted_broadcasters
                .read()
                .await
                .values()
                .cloned()
                .collect();
            for broadcaster in reserved {
                broadcaster.close_publication();
            }

            #[cfg(test)]
            if let Some(barrier) = self.fatal_runtime_map_barrier.lock().await.take() {
                barrier.wait().await;
                barrier.wait().await;
            }
            let handles: Vec<_> = self
                .runtimes
                .write()
                .await
                .drain()
                .map(|(_, handle)| handle)
                .collect();
            for handle in handles {
                handle.broadcast_tx.close_publication();
                if let Err(error) = handle.event_tx.try_send(Event::Shutdown) {
                    tracing::debug!(?error, %label, "shutdown event delivery skipped");
                }
            }
        };
        let deadline = self
            .fatal_local_authority_deadline()
            .expect("shutdown deadline must be set before runtime authority drain");
        let _ = crate::tls::bounded_post_shutdown_drain_until(deadline, shutdown, label).await;
    }

    pub fn fatal_local_authority_receiver(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<&'static str>> {
        self.fatal_local_authority_fence.subscribe()
    }

    /// Get the browser session manager
    pub fn browser_sessions(&self) -> &Arc<BrowserSessionManager> {
        &self.browser_sessions
    }

    async fn retire_scope_after_browser_teardown(&self, work_scope: &ResourceScopeKey) {
        use phoenix_core::domain::work_scope_inventory::{
            BrowserSessionLiveness, TmuxServerStatus,
        };

        let Ok(_owner) = self.acquire_local_authority_pass() else {
            tracing::debug!(work_scope = %work_scope, "skipping browser teardown retirement after fatal local authority loss");
            return;
        };
        #[cfg(test)]
        if let Some(barrier) = self.browser_retirement_barrier.lock().await.take() {
            barrier.wait().await;
            barrier.wait().await;
        }

        let Some(scope_id) = work_scope.work_scope_id() else {
            return;
        };
        let inventory = phoenix_tools::work_scope_inventory::assemble_inventory(
            work_scope,
            None,
            true,
            &self.bash_handles,
            &self.tmux_registry,
            &self.browser_sessions,
        )
        .await;
        let live_resource = inventory.bash.iter().any(|handle| handle.state.is_live())
            || inventory
                .tmux
                .is_some_and(|tmux| tmux.status != TmuxServerStatus::Gone)
            || inventory
                .browser
                .is_some_and(|browser| browser.state != BrowserSessionLiveness::TornDown)
            || self.terminals.get(work_scope).is_some();
        if live_resource {
            return;
        }

        let Some(fence) = self.bash_handles.try_begin_teardown(work_scope).await else {
            tracing::debug!(work_scope = %scope_id, "skipping browser retirement: bash teardown already owned or superseded");
            return;
        };
        if let Some(uncertainty) = fence.scope_uncertainty().await {
            tracing::warn!(work_scope = %scope_id, ?uncertainty, "work scope retirement blocked: bash shutdown remains unverified");
            return;
        }
        for registered in self.bash_handles.owner_handles(work_scope).await {
            if registered.handle.state().await.is_live() {
                self.bash_handles
                    .reopen_spawn_admission(work_scope, fence.generation())
                    .await;
                return;
            }
        }

        let proof = phoenix_core::work_scope::WorkScopeRetirementPrecondition::after_runtime_inventory_found_no_live_resource(scope_id.clone());
        let retired = match self
            .db
            .retire_work_scope(proof, "browser teardown removed final runtime resource")
            .await
        {
            Ok(phoenix_core::work_scope::WorkScopeRetirementOutcome::Retired) => {
                let report = self
                    .bash_handles
                    .complete_teardown(&fence)
                    .await
                    .into_report();
                if let Some(uncertainty) = report.scope_uncertainty {
                    tracing::warn!(work_scope = %scope_id, ?uncertainty, "bash scope shutdown remains unverified");
                }
                for (pgid, error) in report.kill_failures {
                    tracing::warn!(work_scope = %scope_id, pgid, %error, "bash process-group cleanup after work-scope retirement failed");
                }
                tracing::debug!(work_scope = %scope_id, "retired unowned work scope after browser teardown");
                true
            }
            Ok(phoenix_core::work_scope::WorkScopeRetirementOutcome::AlreadyRetired) => true,
            Ok(phoenix_core::work_scope::WorkScopeRetirementOutcome::Blocked(_)) => false,
            Err(error) => {
                tracing::warn!(work_scope = %scope_id, %error, "work scope retirement after browser teardown failed");
                false
            }
        };
        if !retired {
            self.bash_handles
                .reopen_spawn_admission(work_scope, fence.generation())
                .await;
        }
    }

    /// Get the bash handle registry (REQ-BASH-007 shutdown kill-tree,
    /// REQ-BASH-006 hard-delete cascade).
    pub fn bash_handles(&self) -> &Arc<BashHandleRegistry> {
        &self.bash_handles
    }

    pub(crate) fn work_scope_load(
        &self,
    ) -> &Arc<crate::api::work_scope_load::WorkScopeLoadService> {
        &self.work_scope_load
    }

    /// Get the tmux server registry (REQ-TMUX-WS-001 resource cleanup,
    /// terminal attach path).
    pub fn tmux_registry(&self) -> &Arc<TmuxRegistry> {
        &self.tmux_registry
    }

    /// Get the spawn channel sender (cloned for each runtime)
    #[allow(dead_code)] // Used internally by get_or_create
    fn spawn_tx(&self) -> mpsc::Sender<SubAgentSpawnRequest> {
        self.spawn_tx.clone()
    }

    /// Get the cancel channel sender (cloned for each runtime)
    #[allow(dead_code)] // Used internally by get_or_create
    fn cancel_tx(&self) -> mpsc::Sender<SubAgentCancelRequest> {
        self.cancel_tx.clone()
    }

    /// Start the bridge task that converts `BrowserSessionManager` lifecycle
    /// edges into per-conversation SSE broadcasts. Must be called once after
    /// `RuntimeManager::new`. If the receiver was already taken (double
    /// call) this is a no-op.
    #[allow(clippy::too_many_lines)]
    pub async fn start_browser_lifecycle_bridge(self: &Arc<Self>) {
        // Gate browser idle reaping on scope liveness: the cleanup task must
        // not force-close Chrome while the scope still owns a non-terminal
        // conversation. A `Weak` keeps the closure from holding the runtime
        // alive; if the runtime is gone the scope is by definition not live.
        let weak = Arc::downgrade(self);
        self.browser_sessions()
            .set_scope_liveness_hook(Arc::new(
                move |scope: ResourceScopeKey, restricted_creator: Option<String>| {
                    let weak = weak.clone();
                    Box::pin(async move {
                        match weak.upgrade() {
                            Some(manager) => {
                                let live = match restricted_creator {
                                    Some(conversation_id) => manager
                                        .conversation_is_live_in_scope(&conversation_id, &scope)
                                        .await,
                                    None => manager.scope_has_live_conversation(&scope).await,
                                };
                                match live {
                                    Ok(live) => live,
                                    Err(e) => {
                                        tracing::warn!(
                                            work_scope = %scope,
                                            error = %e,
                                            "scope liveness query failed; preserving scope to avoid reaping a live browser session"
                                        );
                                        true
                                    }
                                }
                            }
                            None => false,
                        }
                    }) as futures::future::BoxFuture<'static, bool>
                },
            ));

        let rx = self.browser_lifecycle_rx.write().await.take();
        let Some(mut rx) = rx else {
            tracing::debug!("browser lifecycle bridge already started; skipping");
            return;
        };
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                let BrowserSessionLifecycleEvent {
                    work_scope,
                    audience,
                    kind,
                } = event;

                // Fan out to every live runtime handle whose conversation
                // resolves to this `ResourceScopeKey` (REQ-BROWSER-WS-002). A
                // worktree-scoped session is shared across continuation
                // members, so all of them need the lifecycle edge; a
                // conversation-scoped session affects only one runtime.
                //
                // Cost: O(N) `get_conversation` DB reads per event, N =
                // count of live runtime handles. Browser-session
                // lifecycle events are rare (create / kill / idle
                // cleanup), N is small (active runtimes only), and
                // `get_conversation` is a single-row indexed read — so
                // the absolute load is negligible. If this becomes a
                // hotspot, cache the scope on `ConversationHandle` at
                // get-or-create time (task 62008).
                let conv_ids: Vec<String> = {
                    let runtimes = manager.runtimes.read().await;
                    runtimes.keys().cloned().collect()
                };

                let mut delivered = 0usize;
                let mut refresh_scopes: HashSet<ResourceScopeKey> = HashSet::new();
                for conv_id in conv_ids {
                    let Ok(conv) = manager.db().get_conversation(&conv_id).await else {
                        continue;
                    };
                    let Some(conv_scope) = conversation_resource_scope(&conv) else {
                        continue;
                    };
                    if conv_scope != work_scope
                        || matches!(
                            &audience,
                            BrowserSessionAudience::Conversation(owner)
                                if owner != &conv_id
                        )
                    {
                        continue;
                    }
                    if matches!(audience, BrowserSessionAudience::Scope)
                        && !accepts_browser_scope_event(&manager.db, &conv).await
                    {
                        continue;
                    }
                    refresh_scopes.insert(conv_scope.clone());
                    let broadcaster = {
                        let runtimes = manager.runtimes.read().await;
                        runtimes.get(&conv_id).map(|h| h.broadcast_tx.clone())
                    };
                    let Some(broadcaster) = broadcaster else {
                        continue;
                    };
                    let active = kind.viewer_active();
                    if broadcaster
                        .send_seq(|seq| SseEvent::BrowserSessionState {
                            sequence_id: seq,
                            active,
                        })
                        .is_ok()
                    {
                        delivered += 1;
                    }
                }

                if delivered == 0 {
                    tracing::debug!(
                        work_scope = %work_scope,
                        ?kind,
                        "dropping browser session lifecycle event — no live runtime handle on scope"
                    );
                }

                // A browser liveness edge is also a work-scope change
                // (REQ-WSUI-007). Forward the current routed scope(s) to the
                // work-scope bridge so it re-broadcasts `WorkScopeUpdate`
                // carrying refreshed inventory. A pre-rekey stop may arrive as
                // `conversation:<id>` after the DB row already resolves to a
                // worktree; in that case refresh the current worktree scope, not
                // only the old session key.
                refresh_scopes.insert(work_scope.clone());
                for refresh_scope in refresh_scopes {
                    if let Err(e) = manager.work_scope_browser_tx.send(refresh_scope.clone()) {
                        tracing::debug!(
                            work_scope = %refresh_scope,
                            error = %e,
                            "dropping work-scope forward of browser edge — channel closed"
                        );
                    }
                }
                if kind == BrowserSessionLifecycleKind::Inactive {
                    manager
                        .retire_scope_after_browser_teardown(&work_scope)
                        .await;
                }
            }
            tracing::info!("Browser lifecycle bridge stopped");
        });
    }

    /// Start the bridge that turns bash state-transition signals, tmux
    /// state-transition signals, and forwarded browser liveness edges into
    /// per-conversation `WorkScopeUpdate` broadcasts (REQ-WSUI-007 /
    /// REQ-WSUI-008). Must be called once after `RuntimeManager::new`; a
    /// double call is a no-op.
    ///
    /// On each signal for `ResourceScopeKey` W it assembles W's full inventory from
    /// the three live registries (the same `assemble_inventory` the pull
    /// endpoint uses) and broadcasts it to W's conversation(s) by matching each
    /// live runtime handle's persisted work-scope identity against W.
    /// REQ-PROJ-025 guarantees at most
    /// one non-terminal conversation per scope, so this lands on the one live
    /// member.
    fn bash_lifecycle_bridge_action(event: &BashLifecycleEvent) -> BashLifecycleBridgeAction {
        match (&event.owner, event.terminal_effect) {
            (ResourceScopeKey::Work(_), Some(BashTerminalEffect::InventoryAndBranchReconcile)) => {
                BashLifecycleBridgeAction::Reconcile
            }
            (ResourceScopeKey::Work(_) | ResourceScopeKey::Unattached(_), _) => {
                BashLifecycleBridgeAction::Broadcast
            }
            (ResourceScopeKey::Coordinator | ResourceScopeKey::GlobalTerminal, _) => {
                BashLifecycleBridgeAction::Ignore
            }
        }
    }

    pub async fn start_work_scope_bridge(self: &Arc<Self>) {
        let bash_rx = self.bash_lifecycle_rx.write().await.take();
        let tmux_rx = self.tmux_lifecycle_rx.write().await.take();
        let browser_rx = self.work_scope_browser_rx.write().await.take();
        let (Some(mut bash_rx), Some(mut tmux_rx), Some(mut browser_rx)) =
            (bash_rx, tmux_rx, browser_rx)
        else {
            tracing::debug!("work-scope bridge already started; skipping");
            return;
        };
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                enum BridgeEvent {
                    Bash(BashLifecycleEvent),
                    Tmux(ResourceScopeKey),
                    Browser(ResourceScopeKey),
                }
                let event = tokio::select! {
                    Some(event) = bash_rx.recv() => BridgeEvent::Bash(event),
                    Some(event) = tmux_rx.recv() => BridgeEvent::Tmux(event.work_scope),
                    Some(scope) = browser_rx.recv() => BridgeEvent::Browser(scope),
                    else => break,
                };
                match event {
                    BridgeEvent::Bash(event) => match Self::bash_lifecycle_bridge_action(&event) {
                        BashLifecycleBridgeAction::Ignore => {
                            tracing::debug!(
                                owner = %event.owner,
                                phase = ?event.phase,
                                handle_id = event
                                    .handle_id
                                    .as_ref()
                                    .map(phoenix_tools::bash::HandleId::as_str),
                                terminal_effect = ?event.terminal_effect,
                                "skipping work-scope reconciliation for non-Work bash lifecycle"
                            );
                        }
                        BashLifecycleBridgeAction::Broadcast => {
                            manager.broadcast_work_scope_update(&event.owner).await;
                            if event.phase == phoenix_tools::bash::BashLifecyclePhase::Terminal {
                                if let Err(error) = manager.resume_pending_close_settlements().await
                                {
                                    tracing::warn!(
                                        error = %error,
                                        "failed to recheck Close settlement after bash exit"
                                    );
                                }
                            }
                        }
                        BashLifecycleBridgeAction::Reconcile => {
                            manager.broadcast_work_scope_update(&event.owner).await;
                            let ResourceScopeKey::Work(work_scope_id) = &event.owner else {
                                unreachable!("bridge action requires Work scope");
                            };
                            let generation = manager
                                .db()
                                .active_work_scope_pr_selection(work_scope_id)
                                .await
                                .ok()
                                .flatten()
                                .map_or(0, |state| state.inference_generation);
                            manager
                                .reconcile_work_scope_after_bash_terminal(
                                    WorkScopeReconciliationRequest {
                                        work_scope: event.owner,
                                        terminal_generation: generation,
                                    },
                                )
                                .await;
                        }
                    },
                    BridgeEvent::Tmux(work_scope) | BridgeEvent::Browser(work_scope) => {
                        manager.broadcast_work_scope_update(&work_scope).await;
                    }
                }
            }
            tracing::info!("Work-scope bridge stopped");
        });
    }

    async fn reconcile_work_scope_after_bash_terminal(
        self: &Arc<Self>,
        request: WorkScopeReconciliationRequest,
    ) {
        let Ok(_owner) = self.acquire_local_authority_pass() else {
            tracing::debug!(work_scope = %request.work_scope, "skipping bash terminal reconciliation after fatal local authority loss");
            return;
        };
        #[cfg(test)]
        if let Some(barrier) = self.bash_reconciliation_barrier.lock().await.take() {
            barrier.wait().await;
            barrier.wait().await;
        }
        if let Err(error) = self
            .reconcile_work_scope_after_bash_terminal_inner(&request)
            .await
        {
            tracing::debug!(
                work_scope = %request.work_scope,
                terminal_generation = request.terminal_generation,
                error = %error,
                "bash terminal reconciliation failed"
            );
        }
        self.broadcast_work_scope_update(&request.work_scope).await;
    }

    #[allow(clippy::too_many_lines)]
    async fn reconcile_work_scope_after_bash_terminal_inner(
        &self,
        request: &WorkScopeReconciliationRequest,
    ) -> Result<(), String> {
        let scope = request
            .work_scope
            .work_scope_id()
            .ok_or_else(|| "global terminal has no PR work scope".to_string())?;
        let Some(conv) = self.authoritative_conversation_for_scope(scope).await? else {
            return Ok(());
        };
        let Some(worktree_path) = conv.conv_mode.worktree_path() else {
            return Ok(());
        };
        let worktree = std::path::PathBuf::from(worktree_path);
        let observed = phoenix_core::git::observe_local_git_head(&worktree);

        if let Some(upsert) =
            Self::qualify_observed_branch_for_conversation(&conv, &worktree, &observed)
        {
            self.db()
                .upsert_work_scope_observed_branch(scope, &upsert)
                .await
                .map_err(|err| err.to_string())?;
        }

        let worktree_repo_root = phoenix_core::git::detect_git_repo_root(&worktree);
        let worktree_repo_identity = worktree_repo_root.as_deref().and_then(|root| {
            crate::runtime::pr_status_poll::github_repo_identifier(std::path::Path::new(root))
        });
        let latest_observed_branch = match &observed {
            phoenix_core::domain::observed_branch::LocalGitHeadObservation::NamedBranch {
                branch_name,
                ..
            } => worktree_repo_identity.clone().map(|repository_identity| {
                phoenix_core::domain::active_pr_selection::ActivePrBranchContext {
                    repository_identity,
                    branch_name: branch_name.clone(),
                }
            }),
            _ => None,
        };
        let mut candidates = std::collections::BTreeMap::new();
        for branch in self
            .db()
            .list_work_scope_observed_branches(scope)
            .await
            .map_err(|err| err.to_string())?
        {
            let discovery_identity = if worktree_repo_root.as_deref()
                == Some(branch.repository_identity.as_str())
            {
                worktree_repo_identity.clone()
            } else if worktree_repo_identity.as_deref() == Some(branch.repository_identity.as_str())
            {
                Some(branch.repository_identity.clone())
            } else {
                None
            };
            if let Some(repository_identity) = discovery_identity {
                candidates.insert(
                    (repository_identity.clone(), branch.branch_name.clone()),
                    phoenix_core::domain::active_pr_selection::ActivePrBranchContext {
                        repository_identity,
                        branch_name: branch.branch_name,
                    },
                );
            }
        }
        if let Some(branch_name) = conv.conv_mode.branch_name() {
            if let Some(repository_identity) = worktree_repo_identity.clone() {
                let branch_name = branch_name.to_string();
                candidates.insert(
                    (repository_identity.clone(), branch_name.clone()),
                    phoenix_core::domain::active_pr_selection::ActivePrBranchContext {
                        repository_identity,
                        branch_name,
                    },
                );
            }
        }

        let refreshes = tokio::task::spawn_blocking({
            let worktree = worktree.clone();
            let branches: Vec<_> = candidates.into_values().collect();
            move || {
                branches
                    .into_iter()
                    .map(|branch| {
                        (
                            branch.clone(),
                            crate::api::pr_monitoring::get_pr_status_for_branch(
                                &worktree,
                                &branch.branch_name,
                            ),
                        )
                    })
                    .collect::<Vec<_>>()
            }
        })
        .await
        .map_err(|err| err.to_string())?;

        let observations: Vec<_> = refreshes
            .into_iter()
            .flat_map(|(branch, refresh)| {
                refresh.observations.into_iter().filter(move |observation| {
                    branch.repository_identity.eq_ignore_ascii_case(&format!(
                        "{}/{}",
                        observation.repo_owner, observation.repo_name
                    ))
                })
            })
            .collect();
        if !observations.is_empty() {
            self.db()
                .upsert_work_scope_pr_observations(scope, &observations)
                .await
                .map_err(|err| err.to_string())?;
        }

        self.db()
            .derive_active_work_scope_pr_selection(
                scope,
                &phoenix_core::domain::active_pr_selection::ActivePrInferenceInput {
                    latest_observed_branch,
                },
                Some(request.terminal_generation),
            )
            .await
            .map_err(|err| err.to_string())?;
        Ok(())
    }

    fn authoritative_worktree_scope_candidate_key(
        conv: &crate::db::Conversation,
    ) -> (u8, u8, String) {
        let owner_rank = u8::from(
            conv.runtime_role != crate::work_scope::RuntimeRole::User
                || matches!(conv.conv_mode, ConvMode::Explore { .. }),
        );
        let inheritor_rank = u8::from(conv.continued_in_conv_id.is_some());
        (owner_rank, inheritor_rank, conv.id.clone())
    }

    async fn authoritative_conversation_for_scope(
        &self,
        work_scope: &phoenix_core::work_scope::WorkScopeId,
    ) -> Result<Option<crate::db::Conversation>, String> {
        let mut convs = self
            .db()
            .list_conversations_for_work_scope(work_scope)
            .await
            .map_err(|err| err.to_string())?;
        convs.sort_by_key(Self::authoritative_worktree_scope_candidate_key);
        if let Some(conv) = convs
            .iter()
            .find(|conv| !conv.state.is_terminal() && !conv.archived)
        {
            return Ok(Some(conv.clone()));
        }
        Ok(convs.into_iter().next())
    }

    fn qualify_observed_branch_for_conversation(
        conv: &crate::db::Conversation,
        worktree: &std::path::Path,
        observed: &phoenix_core::domain::observed_branch::LocalGitHeadObservation,
    ) -> Option<crate::db::WorkScopeObservedBranchUpsert> {
        let base_branch = conv.conv_mode.base_branch()?;
        let comparator = crate::git_ops::effective_base_ref(worktree, base_branch);
        let ahead = crate::git_ops::run_git(
            worktree,
            &["rev-list", "--count", &format!("{comparator}..HEAD")],
        )
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
        if ahead == 0 {
            return None;
        }
        match observed {
            phoenix_core::domain::observed_branch::LocalGitHeadObservation::NamedBranch {
                repository_identity,
                branch_name,
                head_oid,
            } if branch_name != base_branch => Some(crate::db::WorkScopeObservedBranchUpsert {
                repository_identity: repository_identity.clone(),
                branch_name: branch_name.clone(),
                head_oid: head_oid.clone(),
            }),
            _ => None,
        }
    }

    /// Assemble `work_scope`'s inventory and broadcast a `WorkScopeUpdate` to
    /// every live runtime handle whose conversation resolves to it. Factored
    /// out of [`Self::start_work_scope_bridge`] so the bash and browser signal
    /// arms share one routing path.
    pub(crate) async fn broadcast_work_scope_update(&self, work_scope: &ResourceScopeKey) {
        // Same resolution as the browser lifecycle bridge: enumerate live
        // runtime handles, resolve each conversation's scope, match.
        let conv_ids: Vec<String> = {
            let runtimes = self.runtimes.read().await;
            runtimes.keys().cloned().collect()
        };

        let mut delivered = 0usize;
        for conv_id in conv_ids {
            let Ok(conv) = self.db().get_conversation(&conv_id).await else {
                continue;
            };
            let Some(conv_scope) = conversation_resource_scope(&conv) else {
                continue;
            };
            if &conv_scope != work_scope {
                continue;
            }
            let broadcaster = {
                let runtimes = self.runtimes.read().await;
                runtimes.get(&conv_id).map(|h| h.broadcast_tx.clone())
            };
            let Some(broadcaster) = broadcaster else {
                continue;
            };
            let Ok(resolved) =
                crate::resource_authority::resolve_resource_authority(self.db(), &conv).await
            else {
                continue;
            };
            let actor = resolved.actor;
            let inventory = phoenix_tools::work_scope_inventory::assemble_inventory(
                work_scope,
                Some(&actor),
                conv.runtime_role == crate::work_scope::RuntimeRole::User,
                self.bash_handles(),
                self.tmux_registry(),
                self.browser_sessions(),
            )
            .await;
            if broadcaster
                .send_seq(|seq| SseEvent::WorkScopeUpdate {
                    sequence_id: seq,
                    inventory,
                })
                .is_ok()
            {
                delivered += 1;
            }
        }

        if delivered == 0 {
            tracing::debug!(
                work_scope = %work_scope,
                "dropping work-scope update — no live runtime handle on scope"
            );
        }
    }

    /// Whether `work_scope` still owns a non-terminal conversation — the
    /// "is this scope live?" question the browser idle-cleanup hook asks.
    ///
    /// Authority is the DATABASE, not the live-runtime-handle set: a
    /// conversation can be non-terminal in the DB yet carry no runtime handle
    /// (after a server restart, or runtime eviction). Conversations are queried
    /// by durable work-scope identity. A match counts as live only when it is
    /// neither terminal
    /// (`ConvState::is_terminal`) nor archived. REQ-PROJ-025 guarantees at
    /// most one non-terminal conversation per scope, so the first match is
    /// decisive.
    ///
    /// A genuinely absent conversation row (`DbError::ConversationNotFound`)
    /// is `Ok(false)` — that is a definitive "not live", not a failure. Any
    /// other DB error propagates as `Err`: liveness is unknowable, and each
    /// caller picks its own policy (the idle reaper maps `Err` to "live" to
    /// avoid premature teardown; the cleanup cascade fails the operation
    /// rather than archive while skipping resource teardown).
    async fn conversation_is_live_in_scope(
        &self,
        conversation_id: &str,
        work_scope: &ResourceScopeKey,
    ) -> Result<bool, crate::db::DbError> {
        let conversation = self.db().get_conversation(conversation_id).await?;
        Ok(
            conversation_resource_scope(&conversation).as_ref() == Some(work_scope)
                && conversation_retains_work_scope(self.db(), &conversation).await?,
        )
    }

    pub(crate) async fn scope_has_live_conversation(
        &self,
        work_scope: &ResourceScopeKey,
    ) -> Result<bool, crate::db::DbError> {
        self.scope_has_live_conversation_inner(work_scope, None)
            .await
    }

    /// Like [`scope_has_live_conversation`] but skips `excluded_conv_id` when
    /// enumerating. Used by the resource-cleanup cascade to ask "does a
    /// non-terminal, non-archived conversation OTHER THAN the one being
    /// deleted still resolve to this scope?"
    ///
    /// Exclusion is load-bearing: the cascade runs BEFORE the terminal-state
    /// write, so the conversation being deleted/archived still reads
    /// non-terminal in the DB. Without excluding it, the scope would always
    /// look live and never tear down.
    #[cfg(test)]
    pub(crate) async fn scope_has_live_conversation_excluding(
        &self,
        work_scope: &ResourceScopeKey,
        excluded_conv_id: &str,
    ) -> Result<bool, crate::db::DbError> {
        self.scope_has_live_conversation_inner(work_scope, Some(excluded_conv_id))
            .await
    }

    async fn scope_has_live_conversation_inner(
        &self,
        work_scope: &ResourceScopeKey,
        excluded_conv_id: Option<&str>,
    ) -> Result<bool, crate::db::DbError> {
        if let ResourceScopeKey::Unattached(conversation_id) = work_scope {
            if excluded_conv_id == Some(conversation_id.as_str()) {
                return Ok(false);
            }
            let conversation = match self.db().get_conversation(conversation_id).await {
                Ok(conversation) => conversation,
                Err(crate::db::DbError::ConversationNotFound(_)) => return Ok(false),
                Err(error) => return Err(error),
            };
            return Ok(
                conversation_resource_scope(&conversation).as_ref() == Some(work_scope)
                    && conversation_retains_work_scope(self.db(), &conversation).await?,
            );
        }
        let Some(work_scope_id) = work_scope.work_scope_id() else {
            return Ok(false);
        };
        let candidates = self
            .db()
            .list_conversations_for_work_scope(work_scope_id)
            .await?;

        for conv in candidates {
            if excluded_conv_id == Some(conv.id.as_str()) {
                continue;
            }
            if !conversation_retains_work_scope(self.db(), &conv).await? {
                continue;
            }
            if conv.attached_work_scope_id.as_ref() == Some(work_scope_id) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn run_authority_units<T, F, Fut>(
        self: &Arc<Self>,
        units: impl IntoIterator<Item = T>,
        mut run: F,
    ) -> Result<usize, String>
    where
        F: FnMut(T) -> Fut,
        Fut: std::future::Future<Output = Result<bool, String>>,
    {
        let mut completed = 0;
        for unit in units {
            let Ok(_owner) = self.acquire_local_authority_pass() else {
                break;
            };
            if run(unit).await? {
                completed += 1;
            }
        }
        Ok(completed)
    }

    fn close_settlement_actor<'a>(
        &self,
        conversation_id: &str,
        creations: &HashMap<String, Arc<RuntimeMaterializationSlot>>,
        runtimes: &'a HashMap<String, ConversationHandle>,
    ) -> CloseSettlementActor<'a> {
        let actors = self
            .primary_actor_lifetimes
            .lock()
            .expect("actor lifetime registry");
        let count = actors.get(conversation_id).copied().unwrap_or(0);
        match runtimes.get(conversation_id) {
            Some(actor)
                if (count == 1 || (cfg!(test) && count == 0))
                    && !actor.event_tx.is_cancellation_closed() =>
            {
                CloseSettlementActor::Live(actor)
            }
            None if count == 0 && !creations.contains_key(conversation_id) => {
                CloseSettlementActor::Absent
            }
            _ => CloseSettlementActor::Pending,
        }
    }

    async fn settle_close_direct_turn_targets(
        &self,
        settlement: &crate::db::GenericCloseSettlement,
        deliveries: &mut HashMap<u64, CloseSettlementDelivery>,
    ) -> Result<CloseTurnDispatchPass, GenericCloseApplyError> {
        use crate::db::GenericCloseTurnRelease;
        use phoenix_db::workflow::LocalAuthorityResult::{
            DurableFactEstablished, DurableFactUnclassified,
        };

        let attempt_id = settlement.obligation().attempt_id().as_str();
        let targets = self
            .db
            .list_unsettled_close_direct_turn_settlement_targets(attempt_id)
            .await
            .map_err(|error| error.to_string())?;
        for target in targets {
            let creations = self.runtime_creations.lock().await;
            let runtimes = self.runtimes.read().await;
            match self.close_settlement_actor(&target.conversation_id, &creations, &runtimes) {
                CloseSettlementActor::Pending => {}
                CloseSettlementActor::Live(actor) => {
                    if let Some(delivery) = deliveries.get_mut(&target.turn_id) {
                        if Arc::ptr_eq(&delivery.actor, &actor.identity) && delivery.poll_handling()
                        {
                            continue;
                        }
                        match self
                            .db
                            .reconcile_lost_generic_close_turn_offer(settlement, &target)
                            .await
                        {
                            DurableFactEstablished(Ok(GenericCloseTurnRelease::Released)) => {
                                deliveries.remove(&target.turn_id);
                                continue;
                            }
                            DurableFactEstablished(Ok(GenericCloseTurnRelease::NoTransition)) => {
                                return Ok(CloseTurnDispatchPass::NoTransition);
                            }
                            DurableFactEstablished(Ok(GenericCloseTurnRelease::Unclaimed)) => {
                                deliveries.remove(&target.turn_id);
                            }
                            DurableFactEstablished(Err(error)) => {
                                return Err(error.to_string().into())
                            }
                            DurableFactUnclassified => {
                                self.signal_fatal_local_authority(
                                    "generic_close_turn_offer_reconcile_unclassified",
                                );
                                return Err(GenericCloseApplyError::Unclassified);
                            }
                        }
                    }
                    if let Ok(reservation) = actor.event_tx.try_reserve_direct_turn_cancellation() {
                        let offer = settlement.offer_turn(target.clone()).ok_or_else(|| {
                            GenericCloseApplyError::Definite(
                                "Close has no live ingress owner".into(),
                            )
                        })?;
                        let application = reservation.send(
                            cancellation_inbox::CloseSettlementStopOffer::Generic(
                                self.db.clone(),
                                offer,
                            ),
                        );
                        deliveries.insert(
                            target.turn_id,
                            CloseSettlementDelivery {
                                actor: Arc::clone(&actor.identity),
                                application: Some(application),
                            },
                        );
                    }
                }
                CloseSettlementActor::Absent => match self
                    .db
                    .cancel_generic_close_turn_without_actor(settlement, &target)
                    .await
                {
                    DurableFactEstablished(Ok(
                        GenericCloseTurnRelease::Released | GenericCloseTurnRelease::Unclaimed,
                    )) => {}
                    DurableFactEstablished(Ok(GenericCloseTurnRelease::NoTransition)) => {
                        return Ok(CloseTurnDispatchPass::NoTransition);
                    }
                    DurableFactEstablished(Err(error)) => return Err(error.to_string().into()),
                    DurableFactUnclassified => {
                        self.signal_fatal_local_authority(
                            "generic_close_turn_cancellation_unclassified",
                        );
                        return Err(GenericCloseApplyError::Unclassified);
                    }
                },
            }
        }
        Ok(CloseTurnDispatchPass::Dispatched)
    }

    #[allow(clippy::too_many_lines)]
    async fn dispatch_native_close_settlement_work(
        &self,
        command: &phoenix_db::native_close::NativeCloseCommand,
        receipt: &phoenix_db::native_close::NativeCloseReceipt,
        live_source: &ConvState,
        source_entry: &executor::SourceEntryWorker,
        deliveries: &mut HashMap<u64, CloseSettlementDelivery>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<crate::db::DbResult<bool>> {
        use phoenix_db::native_close::{
            NativeCloseInitialTurnDispatch as Offer,
            NativeCloseInitialTurnDispatchResult as Offered,
        };
        use phoenix_db::workflow::LocalAuthorityResult::{
            DurableFactEstablished, DurableFactUnclassified,
        };

        let targets = match self
            .db
            .prepare_native_close_initial_settlement_dispatch(command, receipt, live_source)
            .await
        {
            DurableFactEstablished(Ok(targets)) => targets,
            DurableFactEstablished(Err(error)) => return DurableFactEstablished(Err(error)),
            DurableFactUnclassified => return DurableFactUnclassified,
        };
        self.kick_creation_worker();
        let mut all_released = true;
        for target in targets {
            if let Some(delivery) = deliveries.get_mut(&target.turn_id) {
                let retained = self
                    .runtimes
                    .read()
                    .await
                    .get(&target.conversation_id)
                    .is_some_and(|actor| {
                        Arc::ptr_eq(&actor.identity, &delivery.actor) && !actor.event_tx.is_closed()
                    });
                if !retained || !delivery.poll_handling() {
                    // The prior unsettled snapshot can race a normal terminal write and
                    // actor exit. Reconcile again without offering a duplicate Stop.
                    match self
                        .db
                        .dispatch_native_close_initial_settlement_turn(
                            command,
                            receipt,
                            live_source,
                            &target,
                            || Offer::<()>::Backpressure,
                        )
                        .await
                    {
                        DurableFactEstablished(Ok(Offered::Released)) => continue,
                        DurableFactEstablished(Ok(_)) => {
                            return DurableFactEstablished(Err(crate::db::DbError::CloseFoundationPrecondition(
                                "captured turn's Stop delivery was refused or lost before durable settlement".into(),
                            )));
                        }
                        DurableFactEstablished(Err(error)) => {
                            return DurableFactEstablished(Err(error))
                        }
                        DurableFactUnclassified => return DurableFactUnclassified,
                    }
                }
                all_released = false;
                continue;
            }
            // Materialization reserves its slot before reading the durable turn. Hold
            // admission across a no-actor fallback; an older slot must finish first.
            let creations = self.runtime_creations.lock().await;
            let runtimes = self.runtimes.read().await;
            let actor = self.close_settlement_actor(&target.conversation_id, &creations, &runtimes);
            let result = self
                .db
                .dispatch_native_close_initial_settlement_turn(
                    command,
                    receipt,
                    live_source,
                    &target,
                    || match actor {
                        CloseSettlementActor::Absent => Offer::NoLiveActor,
                        CloseSettlementActor::Pending => Offer::Backpressure,
                        CloseSettlementActor::Live(actor) => {
                            match actor.event_tx.try_reserve_direct_turn_cancellation() {
                                Ok(reservation) => {
                                    Offer::Reserved((Arc::clone(&actor.identity), reservation))
                                }
                                Err(
                                    mpsc::error::TrySendError::Full(())
                                    | mpsc::error::TrySendError::Closed(()),
                                ) => Offer::Backpressure,
                            }
                        }
                    },
                )
                .await;
            match result {
                DurableFactEstablished(Ok(Offered::Released)) => {}
                DurableFactEstablished(Ok(Offered::Backpressure)) => all_released = false,
                DurableFactEstablished(Ok(Offered::Reserved((actor, reservation)))) => {
                    let application =
                        reservation.send(cancellation_inbox::CloseSettlementStopOffer::Native(
                            Box::new(cancellation_inbox::NativeCloseSettlementStopOffer::new(
                                self.db.clone(),
                                command.clone(),
                                receipt.clone(),
                                source_entry.clone(),
                                live_source.clone(),
                                target.clone(),
                            )),
                        ));
                    deliveries.insert(
                        target.turn_id,
                        CloseSettlementDelivery {
                            actor,
                            application: Some(application),
                        },
                    );
                    all_released = false;
                }
                DurableFactEstablished(Err(error)) => return DurableFactEstablished(Err(error)),
                DurableFactUnclassified => return DurableFactUnclassified,
            }
        }
        DurableFactEstablished(Ok(all_released))
    }

    fn schedule_generic_close_recheck(
        self: &Arc<Self>,
        attempt: phoenix_core::domain::close::CloseAttemptId,
    ) {
        if !self
            .scheduled_close_rechecks
            .lock()
            .expect("Close rechecks")
            .insert(attempt.clone())
        {
            return;
        }
        let weak = Arc::downgrade(self);
        let recheck: futures::future::BoxFuture<'static, ()> = Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let Some(manager) = weak.upgrade() else {
                return;
            };
            manager
                .scheduled_close_rechecks
                .lock()
                .expect("Close rechecks")
                .remove(&attempt);
            let result = match manager.start_generic_close_recheck(attempt.clone()) {
                Ok(worker) => match worker.await {
                    Ok(result) => result,
                    Err(error) => Err(error.to_string()),
                },
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                tracing::error!(%attempt, %error, "Close settlement recheck failed");
            }
        });
        tokio::spawn(recheck);
    }

    pub async fn resume_pending_close_settlements(self: &Arc<Self>) -> Result<usize, String> {
        self.resume_close_settlements(None).await
    }

    pub(crate) async fn resume_close_settlements(
        self: &Arc<Self>,
        attempt_id: Option<&phoenix_core::domain::close::CloseAttemptId>,
    ) -> Result<usize, String> {
        let attempts: Vec<_> = self
            .waiting_generic_close_owners
            .lock()
            .await
            .keys()
            .filter(|attempt| attempt_id.is_none_or(|exact| *attempt == exact))
            .cloned()
            .collect();
        let mut completed = 0;
        let mut first_error = None;
        for attempt in attempts {
            let worker = self.start_generic_close_recheck(attempt)?;
            match worker.await {
                Ok(Ok(true)) => completed += 1,
                Ok(Ok(false)) => {}
                Ok(Err(error)) => {
                    first_error.get_or_insert(error);
                }
                Err(error) => {
                    first_error
                        .get_or_insert_with(|| format!("Close settlement worker failed: {error}"));
                }
            }
        }
        first_error.map_or(Ok(completed), Err)
    }

    async fn settle_close_obligation(
        self: &Arc<Self>,
        active: close_authority::ActiveGenericCloseSettlement,
    ) -> Result<bool, String> {
        let (execution, mut owner) = active.into_parts();
        let (settlement, deliveries) = owner.settlement_and_deliveries();
        match self
            .apply_generic_close_settlement(settlement, deliveries)
            .await
        {
            Ok(crate::db::GenericCloseSettlementAdvance::Inspect(inspection)) => {
                self.continue_settled_generic_close(&execution, inspection)
                    .await?;
                Ok(true)
            }
            Ok(crate::db::GenericCloseSettlementAdvance::Interrupted(run)) => {
                self.classify_generic_close_interruption(&run).await?;
                Ok(true)
            }
            Ok(crate::db::GenericCloseSettlementAdvance::Cancelled) => Ok(true),
            Ok(crate::db::GenericCloseSettlementAdvance::NoTransition) => Ok(false),
            Ok(crate::db::GenericCloseSettlementAdvance::WaitingForQuiescence) => {
                let attempt = settlement.obligation().attempt_id().clone();
                self.waiting_generic_close_owners
                    .lock()
                    .await
                    .insert(attempt.clone(), owner);
                self.schedule_generic_close_recheck(attempt);
                Ok(false)
            }
            Err(GenericCloseApplyError::Unclassified) => {
                Err("Close could not classify the captured turn cancellation commit".to_string())
            }
            Err(GenericCloseApplyError::Definite(error)) => {
                use crate::db::GenericCloseSettlementFailure::{Classified, NoTransition};
                use phoenix_core::domain::close::CloseRunStatus::{Completed, Running, Stopped};

                match self
                    .db
                    .fail_generic_close_settlement(settlement, &error)
                    .await
                {
                    Ok(Classified) => {
                        self.kick_direct_turn_worker();
                        Err(error)
                    }
                    Ok(NoTransition(Stopped | Completed)) => Err(error),
                    Ok(NoTransition(Running)) => {
                        // The failed handoff did not deliver an inspection witness to this owner.
                        self.signal_fatal_local_authority("generic_close_settlement_unclassified");
                        Err(format!(
                            "{error}; Close run is still running outside settlement"
                        ))
                    }
                    Err(storage_error) => {
                        self.signal_fatal_local_authority("generic_close_settlement_unclassified");
                        Err(format!("{error}; Close settlement failure could not be recorded: {storage_error}"))
                    }
                }
            }
        }
    }

    async fn apply_generic_close_settlement(
        &self,
        settlement: &crate::db::GenericCloseSettlement,
        deliveries: &mut HashMap<u64, CloseSettlementDelivery>,
    ) -> Result<crate::db::GenericCloseSettlementAdvance, GenericCloseApplyError> {
        use crate::db::GenericCloseSettlementAdvance;

        use phoenix_db::workflow::LocalAuthorityResult::{
            DurableFactEstablished, DurableFactUnclassified,
        };
        match self.db.cancel_generic_close_provisioning(settlement).await {
            DurableFactEstablished(Ok(true)) => {}
            DurableFactEstablished(Ok(false)) => {
                return Ok(GenericCloseSettlementAdvance::NoTransition)
            }
            DurableFactEstablished(Err(error)) => return Err(error.to_string().into()),
            DurableFactUnclassified => {
                self.signal_fatal_local_authority("generic_close_provisioning_unclassified");
                return Err(GenericCloseApplyError::Unclassified);
            }
        }
        self.kick_creation_worker();
        if self
            .settle_close_direct_turn_targets(settlement, deliveries)
            .await?
            == CloseTurnDispatchPass::NoTransition
        {
            return Ok(GenericCloseSettlementAdvance::NoTransition);
        }
        match self
            .db
            .finish_generic_close_settlement_classified(settlement)
            .await
        {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                result.map_err(|error| GenericCloseApplyError::Definite(error.to_string()))
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                self.signal_fatal_local_authority("generic_close_settlement_unclassified");
                Err(GenericCloseApplyError::Unclassified)
            }
        }
    }

    /// Materialize persisted continuation operations so restart recovery does
    /// not depend on a browser reconnecting to each conversation.
    pub async fn resume_pending_continuations(self: &Arc<Self>) -> Result<usize, String> {
        let conversation_ids = self
            .db
            .list_pending_continuation_conversation_ids()
            .await
            .map_err(|error| error.to_string())?;
        let manager = Arc::clone(self);
        self.run_authority_units(conversation_ids, move |conversation_id| {
            let manager = Arc::clone(&manager);
            async move {
                match manager.get_or_create(&conversation_id).await {
                    Ok(_) => Ok(true),
                    Err(error) => {
                        tracing::warn!(
                            %conversation_id,
                            %error,
                            "failed to materialize persisted continuation operation"
                        );
                        Ok(false)
                    }
                }
            }
        })
        .await
    }

    /// Reconcile legacy half-committed continuation rows left behind by older
    /// builds that wrote the continuation message but crashed before flipping
    /// the conversation state to `ContextExhausted`.
    pub async fn reconcile_legacy_half_committed_continuations(
        self: &Arc<Self>,
    ) -> Result<usize, String> {
        let conversation_ids = self
            .db
            .list_pending_continuation_conversation_ids()
            .await
            .map_err(|error| error.to_string())?;
        let repository = self.db.workflow_repository();
        self.run_authority_units(conversation_ids, move |conversation_id| {
            let repository = repository.clone();
            async move {
                let Some(_summary) = repository
                    .reconcile_legacy_continuation_atomically(&conversation_id, Utc::now())
                    .await
                    .map_err(|error| error.to_string())?
                else {
                    return Ok(false);
                };
                tracing::info!(
                    %conversation_id,
                    "reconciled legacy half-committed continuation to context exhausted"
                );
                Ok(true)
            }
        })
        .await
    }

    pub(crate) fn local_authority_is_closed(&self) -> bool {
        self.fatal_local_authority_fence.is_closed()
    }

    pub(crate) fn acquire_local_authority_pass(&self) -> Result<AdmittedOperation, ()> {
        self.fatal_local_authority_fence.try_acquire()
    }

    pub(crate) fn fatal_local_authority_is_latched(&self) -> bool {
        self.fatal_local_authority_fence.is_closed()
    }

    pub(crate) fn fatal_local_authority_deadline(&self) -> Option<tokio::time::Instant> {
        self.fatal_local_authority_fence.fatal_deadline()
    }

    #[cfg(test)]
    #[cfg(test)]
    pub(crate) fn fatal_authority_owners_at_first_close(&self) -> Option<usize> {
        self.fatal_local_authority_fence.owners_at_first_close()
    }

    #[cfg(test)]
    pub(crate) fn fatal_authority_owner_count(&self) -> usize {
        self.fatal_local_authority_fence.owner_count()
    }

    #[cfg(test)]
    pub(crate) async fn run_local_authority_pass<T>(
        &self,
        pass: impl std::future::Future<Output = T>,
    ) -> Result<T, ()> {
        let _owner = self.acquire_local_authority_pass()?;
        Ok(pass.await)
    }

    pub async fn start_creation_worker(
        self: &Arc<Self>,
    ) -> Result<(), crate::FatalLocalAuthorityExit> {
        self.start_creation_worker_with_startup_hook(|| {}).await
    }

    async fn start_creation_worker_with_startup_hook<F>(
        self: &Arc<Self>,
        startup_hook: F,
    ) -> Result<(), crate::FatalLocalAuthorityExit>
    where
        F: FnOnce(),
    {
        let rx = self.creation_kick_rx.write().await.take();
        let Some(mut rx) = rx else {
            tracing::debug!("creation worker already started; skipping");
            return self.require_startup_local_authority();
        };
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let manager = Arc::clone(self);
        let mut fatal_local_authority_rx = self.fatal_local_authority_receiver();
        tokio::spawn(async move {
            let _ = ready_tx.send(());
            loop {
                if let Err(error) = Box::pin(crate::runtime::creation_worker::drain_pending_jobs(
                    &manager,
                ))
                .await
                {
                    tracing::error!(error = %error, "conversation creation worker drain failed");
                }
                if manager.local_authority_is_closed() {
                    break;
                }
                let next_deadline = match (
                    manager.db().next_conversation_creation_deadline().await,
                    manager.db().next_product_creation_deadline().await,
                ) {
                    (Ok(legacy), Ok(product)) => match (legacy, product) {
                        (Some(left), Some(right)) => Some(left.min(right)),
                        (left @ Some(_), None) => left,
                        (None, right) => right,
                    },
                    (legacy, product) => {
                        tracing::error!(?legacy, ?product, "failed to read creation deadline");
                        Some(chrono::Utc::now() + chrono::Duration::seconds(1))
                    }
                };
                #[cfg(test)]
                let no_deadline = next_deadline.is_none();
                let delay = next_deadline.map_or(CREATION_RECONCILE_INTERVAL, |deadline| {
                    (deadline - chrono::Utc::now())
                        .to_std()
                        .unwrap_or(std::time::Duration::ZERO)
                        .min(CREATION_RECONCILE_INTERVAL)
                });
                let reconcile_sleep = tokio::time::sleep(delay);
                #[cfg(test)]
                let reconcile_sleep = async {
                    let mut sleep = std::pin::pin!(reconcile_sleep);
                    std::future::poll_fn(|cx| {
                        let result = std::future::Future::poll(sleep.as_mut(), cx);
                        // The biased select polls this only after fatal/kick waits are pending.
                        if result.is_pending() && no_deadline {
                            if let Some(idle) =
                                manager.creation_worker_idle_signal.lock().unwrap().take()
                            {
                                let _ = idle.send(());
                            }
                        }
                        result
                    })
                    .await;
                };
                tokio::select! {
                    biased;
                    _ = crate::tls::wait_for_fatal_local_authority(&mut fatal_local_authority_rx) => break,
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                    () = reconcile_sleep => {}
                }
            }
            tracing::info!("Conversation creation worker stopped");
        });
        ready_rx.await.map_err(|_| crate::FatalLocalAuthorityExit)?;
        startup_hook();
        self.require_startup_local_authority()?;
        self.kick_creation_worker();
        Ok(())
    }

    pub fn kick_creation_worker(&self) {
        let next = self.creation_kick_tx.borrow().wrapping_add(1);
        let _ = self.creation_kick_tx.send(next);
    }

    pub(crate) async fn dispatch_standalone_turn(
        self: &Arc<Self>,
        conversation_id: &str,
    ) -> Result<(), String> {
        direct_turn_worker::dispatch_standalone(self.clone(), conversation_id).await
    }

    pub fn kick_direct_turn_worker(&self) {
        let next = self.direct_turn_kick_tx.borrow().wrapping_add(1);
        let _ = self.direct_turn_kick_tx.send(next);
    }

    pub async fn set_startup_obligated_conversations(&self, conversation_ids: HashSet<String>) {
        *self.startup_obligated_conversations.write().await = conversation_ids;
    }

    async fn startup_llm_recovery_conversation_ids(&self) -> Result<Vec<String>, String> {
        let mut ids = self
            .db
            .llm_requesting_conversation_ids()
            .await
            .map_err(|error| error.to_string())?;
        ids.extend(
            self.db
                .owed_baton_conversation_ids()
                .await
                .map_err(|error| error.to_string())?,
        );
        ids.extend(
            self.db
                .execution_occurrence_conversation_ids()
                .await
                .map_err(|error| error.to_string())?,
        );
        ids.extend(
            self.db
                .queued_steering_conversation_ids()
                .await
                .map_err(|error| error.to_string())?,
        );

        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    async fn execution_occurrence_recovery(
        &self,
        conversation_id: &str,
    ) -> Result<Option<ExecutionOccurrenceRecovery>, String> {
        let Some(source_message_id) = self
            .db
            .latest_execution_occurrence_message_id(conversation_id)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(None);
        };
        for _ in 0..3 {
            let messages = self
                .db
                .get_recovery_messages_from_source(conversation_id, &source_message_id)
                .await
                .map_err(|error| error.to_string())?;
            if !messages.iter().any(|message| {
                matches!(
                    message.message_type,
                    phoenix_core::domain::db_schema::MessageType::Agent
                )
            }) {
                let disposition = if recovery::restart_recovery_exhausted(&messages) {
                    ExecutionOccurrenceDisposition::RestartLoopDetected
                } else {
                    ExecutionOccurrenceDisposition::Resume
                };
                return Ok(Some(ExecutionOccurrenceRecovery {
                    source_message_id,
                    disposition,
                }));
            }
            let tail = self
                .db
                .get_recovery_tail_status(conversation_id)
                .await
                .map_err(|error| error.to_string())?;
            let decision = recovery::decide_recovery(&messages, &tail);
            let disposition = match decision.reason {
                recovery::RecoveryReason::TranscriptChanged => continue,
                recovery::RecoveryReason::RestartLoopDetected => {
                    ExecutionOccurrenceDisposition::RestartLoopDetected
                }
                _ if decision.needs_auto_continue => ExecutionOccurrenceDisposition::Resume,
                _ => ExecutionOccurrenceDisposition::Completed,
            };
            return Ok(Some(ExecutionOccurrenceRecovery {
                source_message_id,
                disposition,
            }));
        }
        Err(
            "restart transcript changed repeatedly during execution occurrence classification"
                .to_string(),
        )
    }

    async fn startup_resumable_owner(
        &self,
        conversation_id: &str,
        conversation: &crate::db::Conversation,
        baton_recovery: Option<&BatonRecovery>,
        has_resumable_occurrence: bool,
    ) -> Result<bool, String> {
        Ok(
            matches!(conversation.state, ConvState::SeededLlmRequesting { .. })
                || baton_recovery.is_some_and(|recovery| recovery.decision.needs_auto_continue)
                || has_resumable_occurrence
                || self
                    .db
                    .has_pending_approval_request(conversation_id)
                    .await
                    .map_err(|error| error.to_string())?
                || self
                    .db
                    .has_committed_steering_turn(conversation_id)
                    .await
                    .map_err(|error| error.to_string())?,
        )
    }

    pub fn settle_persisted_llm_requests(
        self: &Arc<Self>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + '_>> {
        Box::pin(self.settle_persisted_llm_requests_inner())
    }

    #[allow(clippy::too_many_lines)]
    async fn settle_persisted_llm_requests_inner(self: &Arc<Self>) -> Result<(), String> {
        let conversation_ids = self.startup_llm_recovery_conversation_ids().await?;
        for conversation_id in conversation_ids {
            let conversation = self
                .db
                .get_conversation(&conversation_id)
                .await
                .map_err(|error| error.to_string())?;
            let baton_recovery = self.owned_baton_recovery(&conversation_id).await?;
            let has_queued_steering = self.has_queued_steering(&conversation_id).await?;
            let occurrence_recovery = self.execution_occurrence_recovery(&conversation_id).await?;
            let has_resumable_occurrence = occurrence_recovery
                .as_ref()
                .is_some_and(ExecutionOccurrenceRecovery::needs_resume);
            if self
                .settle_startup_recovery_owners(
                    &conversation_id,
                    &conversation.state,
                    occurrence_recovery.as_ref(),
                    baton_recovery.as_ref(),
                    has_queued_steering,
                    has_resumable_occurrence,
                )
                .await?
            {
                continue;
            }
            let resumable_owner = self
                .startup_resumable_owner(
                    &conversation_id,
                    &conversation,
                    baton_recovery.as_ref(),
                    has_resumable_occurrence,
                )
                .await?;
            if matches!(
                &conversation.state,
                ConvState::ServerOverloadRetrying { retry } if retry.deadline_at <= chrono::Utc::now()
            ) {
                self.settle_persisted_llm_request(&conversation_id).await?;
                continue;
            }
            let stored_model_id = conversation
                .model
                .unwrap_or_else(|| self.llm_registry.default_model_id());
            let persisted_overload_model = persisted_overload_model(&conversation.state);
            let model_to_initialize = persisted_overload_model.unwrap_or(&stored_model_id);
            let model_resolution = self.llm_registry.resolve_model_id(model_to_initialize);
            let initialization_error = match (&model_resolution, persisted_overload_model) {
                (Err(error), _) => Some(error.clone()),
                (Ok(resolved), Some(exact)) if resolved != exact => Some(format!(
                    "Overload recovery cannot replace selected model '{exact}' with '{resolved}'"
                )),
                _ => None,
            };
            if let Some(error) = initialization_error {
                tracing::error!(
                    conv_id = %conversation_id,
                    %error,
                    "Startup cannot initialize the persisted model"
                );
                let _owner = self.acquire_local_authority_pass().map_err(|()| {
                    "local authority closed before startup recovery fallback".to_string()
                })?;
                self.persist_startup_llm_initialization_failure(
                    &conversation_id,
                    &error,
                    resumable_owner,
                    baton_recovery.as_ref(),
                    occurrence_recovery.as_ref(),
                )
                .await?;
                continue;
            }
            if conversation.runtime_role != crate::work_scope::RuntimeRole::Coordinator {
                if let Err(error) = crate::conversation_cwd::validate_conversation_cwd_for_runtime(
                    &conversation_id,
                    &conversation.cwd,
                ) {
                    let _owner = self.acquire_local_authority_pass().map_err(|()| {
                        "local authority closed before startup recovery fallback".to_string()
                    })?;
                    self.persist_startup_llm_initialization_failure(
                        &conversation_id,
                        &error.to_string(),
                        resumable_owner,
                        baton_recovery.as_ref(),
                        occurrence_recovery.as_ref(),
                    )
                    .await?;
                    continue;
                }
            }
            self.settle_persisted_llm_request(&conversation_id).await?;
        }
        Ok(())
    }

    async fn settle_persisted_llm_request(
        self: &Arc<Self>,
        conversation_id: &str,
    ) -> Result<(), String> {
        if self.try_get_handle(conversation_id).await.is_some() {
            return Ok(());
        }
        let handle = self.get_or_create(conversation_id).await?;
        let receipt = handle
            .startup_llm_recovery_ack
            .lock()
            .await
            .take()
            .ok_or_else(|| "startup LLM recovery receipt was already consumed".to_string())?;
        receipt
            .await
            .map_err(|_| "runtime exited before acknowledging startup LLM recovery".to_string())?
    }

    async fn settle_startup_recovery_owners(
        &self,
        conversation_id: &str,
        state: &ConvState,
        occurrence: Option<&ExecutionOccurrenceRecovery>,
        baton: Option<&BatonRecovery>,
        has_queued_steering: bool,
        has_resumable_occurrence: bool,
    ) -> Result<bool, String> {
        if self
            .settle_restart_exhaustion(
                conversation_id,
                occurrence,
                baton,
                has_queued_steering,
                has_resumable_occurrence,
            )
            .await?
        {
            return Ok(true);
        }
        let settled_occurrence = self
            .settle_occurrence_unless_deferred(conversation_id, occurrence, has_queued_steering)
            .await?;
        let Some(baton_state) = self
            .remaining_baton_state(
                conversation_id,
                state,
                settled_occurrence,
                has_queued_steering || baton.is_some(),
            )
            .await?
        else {
            return Ok(true);
        };
        self.settle_nonresumable_idle_baton(
            conversation_id,
            &baton_state,
            baton,
            has_queued_steering || has_resumable_occurrence,
        )
        .await
    }

    async fn remaining_baton_state(
        &self,
        conversation_id: &str,
        prior_state: &ConvState,
        settled_occurrence: bool,
        has_remaining_authority: bool,
    ) -> Result<Option<ConvState>, String> {
        if !settled_occurrence {
            return Ok(Some(prior_state.clone()));
        }
        if !has_remaining_authority {
            return Ok(None);
        }
        self.db
            .get_conversation(conversation_id)
            .await
            .map(|conversation| Some(conversation.state))
            .map_err(|error| error.to_string())
    }

    async fn settle_nonresumable_idle_baton(
        &self,
        conversation_id: &str,
        state: &ConvState,
        baton_recovery: Option<&BatonRecovery>,
        has_newer_authority: bool,
    ) -> Result<bool, String> {
        let Some(recovery) = baton_recovery.filter(|recovery| {
            matches!(state, ConvState::Idle)
                && !has_newer_authority
                && !recovery.decision.needs_auto_continue
        }) else {
            return Ok(false);
        };
        self.persist_nonresumable_baton_settlement(
            conversation_id,
            &recovery.turn,
            recovery.decision.reason.clone(),
        )
        .await?;
        Ok(true)
    }

    async fn settle_restart_exhaustion(
        &self,
        conversation_id: &str,
        occurrence: Option<&ExecutionOccurrenceRecovery>,
        baton_recovery: Option<&BatonRecovery>,
        has_queued_steering: bool,
        has_resumable_occurrence: bool,
    ) -> Result<bool, String> {
        if has_queued_steering {
            return Ok(false);
        }
        let exhausted_occurrence_owns_baton = occurrence
            .is_some_and(ExecutionOccurrenceRecovery::restart_loop_detected)
            && baton_recovery.is_some();
        if let Some(occurrence) = occurrence
            .filter(|occurrence| occurrence.restart_loop_detected() && baton_recovery.is_some())
        {
            let current_source = self
                .db
                .latest_execution_occurrence_message_id(conversation_id)
                .await
                .map_err(|error| error.to_string())?;
            if current_source.as_deref() != Some(occurrence.source_message_id.as_str()) {
                return Ok(true);
            }
        }
        let baton_recovery_exhausted = !has_resumable_occurrence
            && baton_recovery.is_some_and(|recovery| {
                recovery.decision.reason == recovery::RecoveryReason::RestartLoopDetected
            });
        if !exhausted_occurrence_owns_baton && !baton_recovery_exhausted {
            return Ok(false);
        }
        self.persist_restart_loop_failure(
            conversation_id,
            &baton_recovery
                .expect("exhausted baton recovery has an owner")
                .turn,
            occurrence
                .filter(|occurrence| occurrence.restart_loop_detected())
                .map(|occurrence| occurrence.source_message_id.as_str()),
        )
        .await?;
        Ok(true)
    }

    async fn settle_occurrence_unless_deferred(
        &self,
        conversation_id: &str,
        occurrence: Option<&ExecutionOccurrenceRecovery>,
        has_queued_steering: bool,
    ) -> Result<bool, String> {
        if has_queued_steering
            && occurrence.is_some_and(ExecutionOccurrenceRecovery::restart_loop_detected)
        {
            let occurrence = occurrence.expect("guarded exhausted occurrence");
            self.db
                .settle_execution_occurrence(
                    conversation_id,
                    &occurrence.source_message_id,
                    &ExecutionOccurrenceTerminal::Failed {
                        reason: "Restart recovery was superseded by newer accepted steering."
                            .to_string(),
                    },
                    &ConvState::Idle,
                )
                .await
                .map_err(|error| error.to_string())?;
            return Ok(false);
        }
        self.settle_execution_occurrence_recovery(conversation_id, occurrence)
            .await
    }

    async fn settle_execution_occurrence_recovery(
        &self,
        conversation_id: &str,
        occurrence: Option<&ExecutionOccurrenceRecovery>,
    ) -> Result<bool, String> {
        let Some(occurrence) = occurrence else {
            return Ok(false);
        };
        let (terminal, state) = match occurrence.disposition {
            ExecutionOccurrenceDisposition::Resume => return Ok(false),
            ExecutionOccurrenceDisposition::Completed => {
                (ExecutionOccurrenceTerminal::Completed, ConvState::Idle)
            }
            ExecutionOccurrenceDisposition::RestartLoopDetected => {
                let message =
                    "Automatic restart recovery stopped after repeated crashes for this accepted input."
                        .to_string();
                (
                    ExecutionOccurrenceTerminal::Failed {
                        reason: message.clone(),
                    },
                    ConvState::Error {
                        message,
                        error_kind: crate::db::ErrorKind::InvalidRequest,
                        resets_at: None,
                    },
                )
            }
        };
        self.db
            .settle_execution_occurrence(
                conversation_id,
                &occurrence.source_message_id,
                &terminal,
                &state,
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn has_queued_steering(&self, conversation_id: &str) -> Result<bool, String> {
        self.db
            .get_steering_queue(conversation_id)
            .await
            .map(|entries| !entries.is_empty())
            .map_err(|error| error.to_string())
    }

    async fn owed_baton_needs_auto_continue(&self, conversation_id: &str) -> Result<bool, String> {
        Ok(self
            .owned_baton_recovery(conversation_id)
            .await?
            .is_some_and(|recovery| recovery.decision.needs_auto_continue))
    }

    async fn owned_baton_recovery(
        &self,
        conversation_id: &str,
    ) -> Result<Option<BatonRecovery>, String> {
        let storage = DatabaseStorage::new(self.db.clone());
        let Some(turn) = storage.load_active_direct_turn(conversation_id).await? else {
            return Ok(None);
        };
        let LoadedActiveDirectTurn::Materialized { active: turn, .. } = turn else {
            return Ok(None);
        };
        for _ in 0..3 {
            let messages = self
                .db
                .get_recovery_messages(conversation_id)
                .await
                .map_err(|error| error.to_string())?;
            let tail = self
                .db
                .get_recovery_tail_status(conversation_id)
                .await
                .map_err(|error| error.to_string())?;
            let decision = recovery::decide_recovery(&messages, &tail);
            if decision.reason != recovery::RecoveryReason::TranscriptChanged {
                return Ok(Some(BatonRecovery { turn, decision }));
            }
        }
        Err("restart transcript changed repeatedly during durable baton classification".to_string())
    }

    async fn settle_classified_baton(
        &self,
        storage: &DatabaseStorage,
        settlement: ActiveDirectTurnSettlement,
    ) -> Result<(), String> {
        let classified = settlement.turn.clone();
        let conversation_id = settlement.conversation_id.clone();
        if let Err(error) = storage
            .settle_active_direct_turn_if_occurrence_unchanged(&settlement)
            .await
        {
            let active = storage.load_active_direct_turn(&conversation_id).await?;
            if active.is_some_and(|active| {
                let active = active.active();
                active.turn_id == classified.turn_id && active.generation == classified.generation
            }) {
                return Err(error);
            }
        }
        Ok(())
    }

    async fn persist_nonresumable_baton_settlement(
        &self,
        conversation_id: &str,
        turn: &ActiveDirectTurn,
        reason: recovery::RecoveryReason,
    ) -> Result<(), String> {
        let storage = DatabaseStorage::new(self.db.clone());
        let terminal = ActiveDirectTurnTerminal::Failed {
            reason: format!(
                "Restart recovery settled without durable terminal evidence: {reason:?}"
            ),
        };
        self.settle_classified_baton(
            &storage,
            ActiveDirectTurnSettlement {
                conversation_id: conversation_id.to_string(),
                turn: turn.clone(),
                terminal,
                state: ConvState::Idle,
                state_updated_at: Utc::now(),
                execution_occurrence_message_id: None,
            },
        )
        .await
    }

    async fn persist_restart_loop_failure(
        &self,
        conversation_id: &str,
        turn: &ActiveDirectTurn,
        execution_occurrence_message_id: Option<&str>,
    ) -> Result<(), String> {
        let storage = DatabaseStorage::new(self.db.clone());
        let message =
            "Automatic restart recovery stopped after repeated crashes in the same user turn."
                .to_string();
        self.settle_classified_baton(
            &storage,
            ActiveDirectTurnSettlement {
                conversation_id: conversation_id.to_string(),
                turn: turn.clone(),
                terminal: ActiveDirectTurnTerminal::Failed {
                    reason: message.clone(),
                },
                state: ConvState::Error {
                    message,
                    error_kind: crate::db::ErrorKind::InvalidRequest,
                    resets_at: None,
                },
                state_updated_at: Utc::now(),
                execution_occurrence_message_id: execution_occurrence_message_id
                    .map(str::to_string),
            },
        )
        .await
    }

    async fn persist_startup_llm_initialization_failure(
        &self,
        conversation_id: &str,
        initialization_error: &str,
        resumable_owner: bool,
        baton_recovery: Option<&BatonRecovery>,
        occurrence_recovery: Option<&ExecutionOccurrenceRecovery>,
    ) -> Result<(), String> {
        let state_updated_at = Utc::now();
        let error_state = ConvState::Error {
            message: format!(
                "The server restarted while this accepted request was pending, and recovery could not initialize: {initialization_error}"
            ),
            error_kind: crate::db::ErrorKind::InvalidRequest,
            resets_at: None,
        };
        let occurrence_recovery = if let Some(classified) = occurrence_recovery {
            let current_source = self
                .db
                .latest_execution_occurrence_message_id(conversation_id)
                .await
                .map_err(|error| error.to_string())?;
            if current_source.as_deref() != Some(classified.source_message_id.as_str()) {
                return Ok(());
            }
            Some(classified)
        } else {
            None
        };
        if let Some(baton_recovery) = baton_recovery {
            let settlement = ActiveDirectTurnSettlement {
                conversation_id: conversation_id.to_string(),
                turn: baton_recovery.turn.clone(),
                terminal: ActiveDirectTurnTerminal::Failed {
                    reason: initialization_error.to_string(),
                },
                state: if self.has_queued_steering(conversation_id).await? {
                    ConvState::Idle
                } else if resumable_owner {
                    error_state
                } else {
                    ConvState::Idle
                },
                state_updated_at,
                execution_occurrence_message_id: occurrence_recovery
                    .map(|occurrence| occurrence.source_message_id.clone()),
            };
            return self
                .settle_classified_baton(&DatabaseStorage::new(self.db.clone()), settlement)
                .await;
        }
        if let Some(occurrence) = occurrence_recovery {
            let committed = self
                .db
                .get_conversation(conversation_id)
                .await
                .map_err(|error| error.to_string())?;
            let settlement_state =
                if matches!(committed.state, ConvState::AwaitingUserResponse { .. })
                    || self.has_queued_steering(conversation_id).await?
                {
                    committed.state
                } else {
                    error_state.clone()
                };
            self.db
                .settle_execution_occurrence(
                    conversation_id,
                    &occurrence.source_message_id,
                    &ExecutionOccurrenceTerminal::Failed {
                        reason: initialization_error.to_string(),
                    },
                    &settlement_state,
                )
                .await
                .map_err(|error| error.to_string())?;
            return Ok(());
        }
        let fallback_state = if self.has_queued_steering(conversation_id).await? {
            ConvState::Idle
        } else {
            error_state
        };
        DatabaseStorage::new(self.db.clone())
            .update_state(conversation_id, &fallback_state, state_updated_at)
            .await
    }

    pub(crate) fn start_coordinator_scanner(self: &Arc<Self>) {
        crate::coordinator_scanner::start(self.clone(), &self.coordinator_scanner);
    }

    pub async fn start_direct_turn_worker(
        self: &Arc<Self>,
    ) -> Result<(), crate::FatalLocalAuthorityExit> {
        self.start_direct_turn_worker_with_startup_hook(|| {}).await
    }

    async fn start_direct_turn_worker_with_startup_hook(
        self: &Arc<Self>,
        after_ready: impl FnOnce(),
    ) -> Result<(), crate::FatalLocalAuthorityExit> {
        let rx = self.direct_turn_kick_rx.write().await.take();
        let Some(rx) = rx else {
            tracing::debug!("direct-turn worker already started; skipping");
            return Ok(());
        };
        let manager = Arc::clone(self);
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let supervisor = Arc::clone(self);
        tokio::spawn(async move {
            let task = tokio::spawn(crate::runtime::direct_turn_worker::run(
                manager, rx, ready_tx,
            ));
            match task.await {
                Ok(()) => {
                    tracing::error!("direct-turn authority worker exited unexpectedly");
                    supervisor.signal_fatal_local_authority("direct_turn_worker_exit");
                }
                Err(error) => {
                    tracing::error!(%error, "direct-turn authority worker panicked or was cancelled");
                    supervisor.signal_fatal_local_authority("direct_turn_worker_join");
                }
            }
        });
        if ready_rx.await.is_err() {
            return Err(crate::FatalLocalAuthorityExit);
        }
        after_ready();
        if self.fatal_local_authority_is_latched() {
            return Err(crate::FatalLocalAuthorityExit);
        }
        self.kick_direct_turn_worker();
        Ok(())
    }

    /// Start the background task that handles sub-agent spawn/cancel requests
    /// Must be called once after creating the `RuntimeManager`
    pub async fn start_sub_agent_handler(self: &Arc<Self>) {
        let manager = Arc::clone(self);

        // Take the receivers (can only be done once)
        let spawn_rx = self.spawn_rx.write().await.take();
        let cancel_rx = self.cancel_rx.write().await.take();

        if let (Some(mut spawn_rx), Some(mut cancel_rx)) = (spawn_rx, cancel_rx) {
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        Some(req) = spawn_rx.recv() => {
                            let manager = Arc::clone(&manager);
                            tokio::spawn(async move { manager.handle_spawn_request(req).await; });
                        }
                        Some(req) = cancel_rx.recv() => {
                            let manager = Arc::clone(&manager);
                            tokio::spawn(async move { manager.handle_cancel_request(req).await; });
                        }
                        else => break,
                    }
                }
                tracing::info!("Sub-agent handler stopped");
            });
        }
    }

    async fn handle_runtime_exit(
        &self,
        conv: &crate::db::Conversation,
        disposition: executor::RuntimeExitDisposition,
    ) {
        if disposition != executor::RuntimeExitDisposition::Terminal
            || conv.runtime_role != crate::work_scope::RuntimeRole::SubAgent
        {
            return;
        }
        let Ok(_owner) = self.acquire_local_authority_pass() else {
            tracing::debug!(conv_id = %conv.id, "skipping terminal sub-agent cleanup after fatal local authority loss");
            return;
        };
        #[cfg(test)]
        if let Some(barrier) = self.terminal_cleanup_barrier.lock().await.take() {
            barrier.wait().await;
            barrier.wait().await;
        }
        if conv.attached_work_scope_id.is_none() {
            if let Some(parent_id) = &conv.parent_conversation_id {
                match self.db.get_conversation(parent_id).await {
                    Ok(parent)
                        if parent.runtime_role == crate::work_scope::RuntimeRole::Coordinator =>
                    {
                        retire_inline_child_bash_controller(&self.bash_handles, &conv.id).await;
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(conv_id = %conv.id, %parent_id, %error, "Cannot classify terminal child Bash controller cleanup");
                    }
                }
            }
        }
        let deleting_conversation_ids = std::collections::HashSet::from([conv.id.clone()]);
        if let Err(error) = crate::api::handlers::run_runtime_resource_cleanup_cascade(
            self,
            conv,
            &deleting_conversation_ids,
        )
        .await
        {
            tracing::warn!(
                conv_id = %conv.id,
                ?error,
                "Sub-agent terminal resource cleanup failed"
            );
        }
    }

    async fn handle_spawn_request(self: &Arc<Self>, req: SubAgentSpawnRequest) {
        let SubAgentSpawnRequest {
            invocation,
            specs,
            parent_scope,
            parallel_work_qualified,
            parent_turn_link,
            response_tx,
            activation_rx,
            control,
        } = req;
        let mut lifecycle = native_spawn::NativeSpawnLifecycleOwner::new(Arc::clone(&control));
        let batch = phoenix_db::SubAgentBatchAdmission {
            batch_id: invocation.batch_id.clone(),
            parent_conversation_id: invocation.parent_conversation_id.clone(),
            parallel_work_qualified,
            runs: specs
                .iter()
                .map(|spec| phoenix_db::SubAgentRunAdmission {
                    child_conversation_id: spec.agent_id.clone(),
                    execution_authority: match spec.mode {
                        SubAgentMode::Explore => phoenix_db::SubAgentExecutionAuthority::ReadOnly,
                        SubAgentMode::Work => phoenix_db::SubAgentExecutionAuthority::WriteCapable,
                    },
                })
                .collect(),
        };
        match self
            .admit_sub_agent_batch(
                &invocation.batch_id,
                &specs,
                &invocation.parent_conversation_id,
                parent_scope,
                parallel_work_qualified,
                &mut lifecycle,
            )
            .await
        {
            Ok(()) => {
                #[cfg(test)]
                control.mark_batch_admitted();
                let response_lost = response_tx
                    .send(SubAgentAdmissionReceipt {
                        invocation: invocation.clone(),
                        outcome: SubAgentAdmissionResponse::Admitted,
                    })
                    .is_err();
                let activate = if response_lost {
                    false
                } else {
                    tokio::select! {
                        biased;
                        () = control.cancelled() => false,
                        activation = activation_rx => activation.is_ok() && !control.is_cancelled(),
                    }
                };
                if activate {
                    control.activated();
                    self.kick_admitted_sub_agent_batch(specs, parent_turn_link);
                } else {
                    let evidence = self.close_native_spawn_batch(&batch, &mut lifecycle).await;
                    if !control.publish(evidence) {
                        tracing::error!(batch_id = %batch.batch_id, "native spawn closure owner disappeared; terminal evidence retained without parent acceptance");
                    }
                }
            }
            Err(error) if error.starts_with("FATAL_LOCAL_AUTHORITY_UNCLASSIFIED:") => {
                self.signal_fatal_local_authority("sub_agent_batch_admission");
                let _ = response_tx.send(SubAgentAdmissionReceipt {
                    invocation: invocation.clone(),
                    outcome: SubAgentAdmissionResponse::Unclassified,
                });
                control.publish(NativeSpawnTerminalEvidence::Unclassified);
            }
            Err(error) => {
                let _ = response_tx.send(SubAgentAdmissionReceipt {
                    invocation: invocation.clone(),
                    outcome: SubAgentAdmissionResponse::Rejected(error),
                });
                control.publish(NativeSpawnTerminalEvidence::NotAdmitted);
            }
        }
    }

    fn sub_agent_child_mode(spec: &SubAgentSpec, parent_mode: &ConvMode) -> ConvMode {
        match spec.mode {
            SubAgentMode::Explore => ConvMode::Explore {
                worktree_path: None,
                next_taskmd_id_hint: None,
            },
            SubAgentMode::Work if matches!(parent_mode, ConvMode::Direct) => ConvMode::Direct,
            SubAgentMode::Work => ConvMode::AttachedWorkChild,
        }
    }

    async fn prepare_sub_agent_batch_admission(
        &self,
        batch_id: &str,
        specs: &[SubAgentSpec],
        parent_conversation_id: &str,
        parent_scope: Option<WorkScopeId>,
        parallel_work_qualified: bool,
    ) -> Result<phoenix_db::AtomicSubAgentBatchAdmission, String> {
        use phoenix_db::SubAgentExecutionAuthority::{ReadOnly, WriteCapable};

        let parent = self
            .db
            .get_conversation(parent_conversation_id)
            .await
            .map_err(|error| format!("Failed to load sub-agent parent: {error}"))?;
        if parent.attached_work_scope_id != parent_scope {
            return Err("Parent WorkScope changed before sub-agent admission".to_string());
        }
        let has_work = specs.iter().any(|spec| spec.mode == SubAgentMode::Work);
        let parent_authority =
            crate::resource_authority::resolve_resource_authority(&self.db, &parent)
                .await
                .map_err(|error| error.to_string())?;
        if has_work && parent_authority.authority != crate::work_scope::ResourceAuthority::Work {
            return Err("Work sub-agents require parent Work authority".to_string());
        }
        if has_work
            && matches!(
                parent.conv_mode,
                ConvMode::Explore { .. } | ConvMode::DetachedProductCreation { .. }
            )
            && self
                .db
                .get_approved_task_objective(parent_conversation_id)
                .await
                .map_err(|error| error.to_string())?
                .is_none()
        {
            return Err(
                "Work sub-agents require an approved objective for this managed scope".to_string(),
            );
        }
        if has_work
            && !matches!(parent.conv_mode, ConvMode::Direct)
            && parent_authority.worktree_path().is_none()
        {
            return Err("Attached Work child requires an allocated WorkScope worktree".to_string());
        }
        let children = specs
            .iter()
            .map(|spec| {
                let conv_mode = Self::sub_agent_child_mode(spec, &parent.conv_mode);
                Ok(phoenix_db::SubAgentChildAdmission {
                    run: phoenix_db::SubAgentRunAdmission {
                        child_conversation_id: spec.agent_id.clone(),
                        execution_authority: match spec.mode {
                            SubAgentMode::Explore => ReadOnly,
                            SubAgentMode::Work => WriteCapable,
                        },
                    },
                    slug: format!("sub-{}", spec.agent_id),
                    environment: spec.environment.clone(),
                    model: spec.model_id.clone(),
                    conv_mode,
                    llm_language: parent.llm_language,
                    connection: spec.connection.clone(),
                    effort: spec.effort,
                    persona: spec.persona.clone(),
                    initial_message_id: uuid::Uuid::new_v4().to_string(),
                    initial_task: spec.task.clone(),
                    max_turns: spec.max_turns,
                    timeout_millis: u64::try_from(spec.timeout.as_millis())
                        .map_err(|_| "sub-agent timeout is too large".to_string())?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(phoenix_db::AtomicSubAgentBatchAdmission {
            batch_id: batch_id.to_string(),
            parent_conversation_id: parent_conversation_id.to_string(),
            parent_scope,
            parallel_work_qualified,
            children,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn admit_sub_agent_batch(
        self: &Arc<Self>,
        batch_id: &str,
        specs: &[SubAgentSpec],
        parent_conversation_id: &str,
        parent_scope: Option<WorkScopeId>,
        parallel_work_qualified: bool,
        lifecycle: &mut native_spawn::NativeSpawnLifecycleOwner,
    ) -> Result<(), String> {
        let admission = self
            .prepare_sub_agent_batch_admission(
                batch_id,
                specs,
                parent_conversation_id,
                parent_scope,
                parallel_work_qualified,
            )
            .await?;
        #[cfg(test)]
        if let Some(barrier) = self.native_admission_prewrite_barrier.lock().await.take() {
            barrier.wait().await;
            barrier.wait().await;
        }
        let owner = self.acquire_local_authority_pass().map_err(|()| {
            "native spawn admission was not issued because local write admission is closed"
                .to_string()
        })?;
        let control = Arc::clone(&lifecycle.control);
        if !control.try_issue() {
            return Err("native spawn admission was revoked before its database command".into());
        }
        let authority = lifecycle.arm_write(owner);
        match self
            .db
            .establish_live_parent_reconcile_action(parent_conversation_id)
            .await
        {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(())) => {}
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(Err(error)) => {
                authority.classified();
                return Err(format!(
                    "failed to persist parent recovery authority: {error}"
                ));
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                self.signal_fatal_local_authority("native_spawn_parent_reconcile_action");
                authority.classified();
                return Err(
                    "FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: native parent reconciliation authority"
                        .into(),
                );
            }
        }
        if self.fatal_local_authority_fence.is_closed() || control.is_cancelled() {
            authority.classified();
            return Err("native spawn batch was not issued after parent authority settled because admission closed or cancellation was requested".into());
        }
        let result = self.db.admit_sub_agent_batch_atomically(&admission).await;
        if matches!(
            result,
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified
        ) {
            self.signal_fatal_local_authority("sub_agent_batch_admission");
        }
        authority.classified();
        match result {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                result.map(|_| ()).map_err(|error| error.to_string())
            }
            phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                Err("FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: sub-agent batch admission commit could not be classified".to_string())
            }
        }
    }

    fn kick_admitted_sub_agent_batch(
        self: &Arc<Self>,
        specs: Vec<SubAgentSpec>,
        parent_turn_link: opentelemetry::trace::SpanContext,
    ) {
        for (spec, turn_link) in specs.into_iter().zip(std::iter::repeat(parent_turn_link)) {
            let manager = Arc::clone(self);
            tokio::spawn(async move {
                if let Err(error) = manager.kick_admitted_sub_agent(spec, turn_link).await {
                    tracing::error!(agent_id = %error.0, error = %error.1, "failed to kick admitted sub-agent");
                }
            });
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn kick_admitted_sub_agent(
        self: &Arc<Self>,
        spec: SubAgentSpec,
        parent_turn_link: opentelemetry::trace::SpanContext,
    ) -> Result<(), (String, String)> {
        let agent_id = spec.agent_id.clone();
        let gate = self.subagent_dispatch.lock(&agent_id).await;
        if self.llm_registry.get(&spec.model_id).is_none() {
            return Err((
                agent_id,
                format!(
                    "Admitted sub-agent model '{}' is no longer available",
                    spec.model_id
                ),
            ));
        }
        let handle = self
            .get_or_create(&agent_id)
            .await
            .map_err(|error| (agent_id.clone(), error))?;
        if parent_turn_link.is_valid() {
            if let Ok(mut slot) = handle.turn_trigger.lock() {
                *slot = Some(parent_turn_link);
            }
        }
        let dispatch = match self
            .db
            .claim_sub_agent_initial_dispatch(&agent_id, Utc::now())
            .await
        {
            phoenix_db::SubAgentInitialDispatchAuthority::Established(dispatch) => dispatch,
            phoenix_db::SubAgentInitialDispatchAuthority::Rejected(error) => {
                return Err((agent_id, error));
            }
            phoenix_db::SubAgentInitialDispatchAuthority::Unclassified => {
                self.signal_fatal_local_authority("sub_agent_initial_dispatch");
                return Err((
                    agent_id,
                    "FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: sub-agent initial dispatch commit could not be classified".to_string(),
                ));
            }
        };
        if dispatch.outcome != phoenix_db::SubAgentInitialDispatchOutcome::Claimed {
            if matches!(
                dispatch.outcome,
                phoenix_db::SubAgentInitialDispatchOutcome::CancelledBeforeDispatch
                    | phoenix_db::SubAgentInitialDispatchOutcome::AlreadyTerminal
            ) {
                drop(gate);
                self.evict_runtime(&agent_id, EvictionReason::SubAgentTerminalBeforeDispatch)
                    .await;
            }
            return Ok(());
        }
        if let Err(error) = handle
            .event_tx
            .send(Event::PersistedSubAgentBootstrap)
            .await
        {
            let terminal_at = Utc::now();
            let failed = ConvState::Failed {
                error: error.to_string(),
                error_kind: crate::db::ErrorKind::SubAgentError,
            };
            match self
                .db
                .update_child_state_and_record_sub_agent_terminal(
                    &agent_id,
                    &failed,
                    terminal_at,
                    phoenix_db::SubAgentTerminalCause::RuntimeFailure,
                    terminal_at,
                )
                .await
            {
                phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result) => {
                    result
                        .map_err(|persist_error| (agent_id.clone(), persist_error.to_string()))?;
                }
                phoenix_db::workflow::LocalAuthorityResult::DurableFactUnclassified => {
                    self.signal_fatal_local_authority("sub_agent_bootstrap_terminal");
                    return Err((agent_id, "FATAL_LOCAL_AUTHORITY_UNCLASSIFIED: bootstrap failure terminal commit could not be classified".to_string()));
                }
            }
            let parent_id = self
                .db
                .sub_agent_parent_conversation_id(&agent_id)
                .await
                .map_err(|persist_error| (agent_id.clone(), persist_error.to_string()))?;
            let dispatcher = AddressedConversationEventDispatcher::new(Arc::clone(self));
            let outcome = SubAgentOutcome::Failure {
                error: error.to_string(),
                error_kind: phoenix_core::domain::db_schema::ErrorKind::SubAgentError,
            };
            if let Err(dispatch_error) = dispatcher
                .dispatch(
                    &parent_id,
                    Event::SubAgentResult {
                        agent_id: agent_id.clone(),
                        outcome,
                    },
                )
                .await
            {
                dispatcher
                    .reconcile(&parent_id)
                    .await
                    .map_err(|reconcile_error| (agent_id.clone(), reconcile_error))?;
                tracing::warn!(%agent_id, %parent_id, %dispatch_error, "parent delivery deferred to durable reconciliation");
            }
            return Err((agent_id, error.to_string()));
        }
        drop(gate);

        let manager = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(dispatch.timeout_millis)).await;
            match manager
                .request_sub_agent_cancellation(
                    &agent_id,
                    phoenix_db::SubAgentTerminalCause::TimedOut,
                    Utc::now(),
                )
                .await
            {
                Ok((phoenix_db::SubAgentCancellationOutcome::DeliverToRuntime(cause), _)) => {
                    let _ = AddressedConversationEventDispatcher::new(Arc::clone(&manager))
                        .dispatch(
                            &agent_id,
                            Event::UserCancel {
                                reason: Some("Sub-agent timed out".to_string()),
                                cause: match cause {
                                    phoenix_db::SubAgentTerminalCause::TimedOut => {
                                        crate::state_machine::event::CancelCause::Timeout
                                    }
                                    _ => crate::state_machine::event::CancelCause::UserRequested,
                                },
                            },
                        )
                        .await;
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, %agent_id, "failed to persist sub-agent timeout");
                }
            }
        });
        Ok(())
    }

    async fn request_sub_agent_cancellation(
        &self,
        agent_id: &str,
        cause: phoenix_db::SubAgentTerminalCause,
        requested_at: DateTime<Utc>,
    ) -> Result<(phoenix_db::SubAgentCancellationOutcome, bool), crate::db::DbError> {
        let inline_child = self.is_inline_coordinator_child(agent_id).await?;
        let outcome = self
            .db
            .request_sub_agent_cancellation(agent_id, cause, requested_at)
            .await?;
        if inline_child {
            self.bash_handles
                .begin_unattached_controller_retirement(agent_id)
                .await;
        }
        Ok((outcome, inline_child))
    }

    async fn is_inline_coordinator_child(
        &self,
        agent_id: &str,
    ) -> Result<bool, crate::db::DbError> {
        let child = self.db.get_conversation(agent_id).await?;
        if child.runtime_role != crate::work_scope::RuntimeRole::SubAgent
            || child.attached_work_scope_id.is_some()
        {
            return Ok(false);
        }
        let Some(parent_id) = child.parent_conversation_id else {
            return Ok(false);
        };
        let parent = self.db.get_conversation(&parent_id).await?;
        Ok(parent.runtime_role == crate::work_scope::RuntimeRole::Coordinator)
    }

    /// Handle a sub-agent cancel request
    async fn handle_cancel_request(self: &Arc<Self>, req: SubAgentCancelRequest) {
        let dispatcher = AddressedConversationEventDispatcher::new(Arc::clone(self));
        let mut dispositions = Vec::with_capacity(req.ids.len());
        for agent_id in req.ids {
            let outcome = self
                .request_sub_agent_cancellation(
                    &agent_id,
                    match req.cause {
                        crate::state_machine::event::CancelCause::Timeout => {
                            phoenix_db::SubAgentTerminalCause::TimedOut
                        }
                        crate::state_machine::event::CancelCause::UserRequested => {
                            phoenix_db::SubAgentTerminalCause::Cancelled
                        }
                    },
                    Utc::now(),
                )
                .await;
            dispositions.push((agent_id, outcome));
        }
        let mut runtime_deliveries = Vec::new();
        for (agent_id, outcome) in dispositions {
            match outcome {
                Ok((
                    phoenix_db::SubAgentCancellationOutcome::CancelledBeforeDispatch,
                    inline_child,
                )) => {
                    let dispatcher = dispatcher.clone();
                    let registry = self.bash_handles.clone();
                    let parent_id = req.parent_conversation_id.clone();
                    runtime_deliveries.push(tokio::spawn(async move {
                        if inline_child {
                            retire_inline_child_bash_controller(&registry, &agent_id).await;
                        }
                        if let Err(error) = dispatcher
                            .dispatch(
                                &parent_id,
                                Event::SubAgentResult {
                                    agent_id,
                                    outcome: match req.cause {
                                        crate::state_machine::event::CancelCause::Timeout => {
                                            SubAgentOutcome::TimedOut
                                        }
                                        crate::state_machine::event::CancelCause::UserRequested => {
                                            SubAgentOutcome::Failure {
                                                error: "Sub-agent cancelled before initial dispatch"
                                                    .to_string(),
                                                error_kind: crate::db::ErrorKind::Cancelled,
                                            }
                                        }
                                    },
                                },
                            )
                            .await
                        {
                            tracing::warn!(%error, %parent_id, "pre-dispatch cancellation delivery deferred to durable reconciliation");
                            let _ = dispatcher.reconcile(&parent_id).await;
                        }
                    }));
                }
                Ok((phoenix_db::SubAgentCancellationOutcome::DeliverToRuntime(cause), _)) => {
                    let dispatcher = dispatcher.clone();
                    runtime_deliveries.push(tokio::spawn(async move {
                        if let Err(error) = dispatcher
                            .dispatch(
                                &agent_id,
                                Event::UserCancel {
                                    reason: None,
                                    cause: match cause {
                                        phoenix_db::SubAgentTerminalCause::TimedOut => crate::state_machine::event::CancelCause::Timeout,
                                        _ => crate::state_machine::event::CancelCause::UserRequested,
                                    },
                                },
                            )
                            .await
                        {
                            tracing::warn!(%error, %agent_id, "child cancellation delivery deferred to durable terminal backstop");
                        }
                    }));
                }
                Ok((
                    phoenix_db::SubAgentCancellationOutcome::AlreadyRequested
                    | phoenix_db::SubAgentCancellationOutcome::AlreadyTerminal,
                    _,
                )) => {}
                Err(error) => {
                    tracing::error!(%error, %agent_id, "failed to request sub-agent cancellation");
                }
            }
        }
        for delivery in runtime_deliveries {
            let _ = delivery.await;
        }
    }

    pub(crate) async fn coordinator_tool_registry(
        self: &Arc<Self>,
        conversation_id: &str,
        catalog: Option<crate::skills::AuthenticatedCoordinatorSkillCatalog>,
    ) -> Result<ToolRegistry, String> {
        self.db
            .require_current_coordinator_transcript(conversation_id)
            .await
            .map_err(|error| error.to_string())?;
        let service = crate::api::global_read::GlobalReadService::new(
            self.db.clone(),
            self.message_retriever.clone(),
        );
        let send_chat = Arc::new(crate::send_chat_service::SendChatApplicationService::new(
            self.db.clone(),
            self.clone(),
        ));
        let mut coordinator_tools = crate::coordinator_tools::tools(
            service,
            send_chat,
            self.work_scope_load.clone(),
            &self.db,
        );
        coordinator_tools.extend(
            crate::conversation_action_tools::tools(self.clone(), conversation_id)
                .await
                .map_err(|error| error.to_string())?,
        );
        coordinator_tools.extend(crate::coordinator_tools::goal_tools(self));
        coordinator_tools.extend(crate::coordinator_tools::authority_tools(self));
        coordinator_tools.push(crate::coordinator_tools::tracking_tool(self));
        coordinator_tools.push(crate::reminder_service::tool(
            self,
            conversation_id.to_owned(),
        ));
        Ok(ToolRegistry::coordinator(coordinator_tools, catalog))
    }

    /// Get or materialize the in-memory runtime for a durable conversation.
    ///
    /// Materialization is single-flight per conversation. Unrelated conversations
    /// do not share a construction lock, while concurrent callers for one absent
    /// runtime receive the same typed result.
    pub async fn get_or_create(
        self: &Arc<Self>,
        conversation_id: &str,
    ) -> Result<ConversationHandle, String> {
        self.require_local_authority_admission()?;
        if let Some(handle) = self.runtimes.read().await.get(conversation_id).cloned() {
            return Ok(handle);
        }
        let conversation = self
            .db
            .get_conversation(conversation_id)
            .await
            .map_err(|error| error.to_string())?;
        if let Some(parent_id) = conversation.parent_conversation_id.as_deref() {
            Box::pin(self.get_or_create(parent_id)).await?;
        }
        self.get_or_create_inner(conversation_id, None).await
    }

    #[cfg(test)]
    async fn get_or_create_with_authority(
        self: &Arc<Self>,
        conversation_id: &str,
        owner: AdmittedOperation,
    ) -> Result<ConversationHandle, String> {
        self.get_or_create_inner(conversation_id, Some(owner)).await
    }

    async fn get_or_create_inner(
        self: &Arc<Self>,
        conversation_id: &str,
        inherited_authority: Option<AdmittedOperation>,
    ) -> Result<ConversationHandle, String> {
        self.get_or_create_inner_with_maintenance(conversation_id, inherited_authority, false)
            .await
    }

    async fn get_or_create_continuation_maintenance(
        self: &Arc<Self>,
        conversation_id: &str,
    ) -> Result<ConversationHandle, String> {
        self.require_local_authority_admission()?;
        if self
            .try_get_handle(conversation_id)
            .await
            .is_some_and(|handle| {
                matches!(
                    *handle.state_rx.borrow(),
                    ConvState::ContextExhausted { .. }
                )
            })
        {
            self.evict_runtime(conversation_id, EvictionReason::RecoveryReconciliation)
                .await;
        }
        self.get_or_create_inner_with_maintenance(conversation_id, None, true)
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn get_or_create_inner_with_maintenance(
        self: &Arc<Self>,
        conversation_id: &str,
        inherited_authority: Option<AdmittedOperation>,
        exhausted_maintenance: bool,
    ) -> Result<ConversationHandle, String> {
        let mut inherited_authority = inherited_authority;
        loop {
            if let Some(handle) = self.runtimes.read().await.get(conversation_id).cloned() {
                return Ok(handle);
            }

            let (slot, mut result_rx, is_owner, rejected_authority) = {
                let mut creations = self.runtime_creations.lock().await;
                if let Some(slot) = creations.get(conversation_id) {
                    let rejected_authority = inherited_authority
                        .take()
                        .and_then(|authority| slot.transfer_authority(authority).err());
                    #[cfg(test)]
                    if rejected_authority.is_none() {
                        if let Some(barrier) =
                            self.runtime_authority_transfer_barrier.lock().await.take()
                        {
                            barrier.wait().await;
                            barrier.wait().await;
                        }
                    }
                    (
                        Arc::clone(slot),
                        slot.result_tx.subscribe(),
                        false,
                        rejected_authority,
                    )
                } else {
                    let (result_tx, result_rx) = watch::channel(None);
                    let slot = Arc::new(RuntimeMaterializationSlot {
                        result_tx,
                        authority: std::sync::Mutex::new(RuntimeMaterializationAuthority {
                            inherited: inherited_authority.take(),
                            accepting_transfers: true,
                        }),
                    });
                    creations.insert(conversation_id.to_string(), Arc::clone(&slot));
                    (slot, result_rx, true, None)
                }
            };

            if is_owner {
                let manager = Arc::clone(self);
                let conversation_id = conversation_id.to_string();
                tokio::spawn(async move {
                    let worker_manager = Arc::clone(&manager);
                    let worker_conversation_id = conversation_id.clone();
                    let worker_slot = Arc::clone(&slot);
                    let worker = tokio::spawn(async move {
                        let span = tracing::info_span!(
                            target: "phoenix_ide::otel",
                            "conversation.runtime.materialize",
                            "runtime.materialization_ms" = tracing::field::Empty,
                            "runtime.recovery_projection_ms" = tracing::field::Empty,
                            "otel.status_code" = tracing::field::Empty,
                        );
                        let started = std::time::Instant::now();
                        let result = Box::pin(worker_manager.materialize_runtime(
                            &worker_conversation_id,
                            Arc::clone(&worker_slot),
                            exhausted_maintenance,
                        ))
                        .instrument(span.clone())
                        .await;
                        worker_slot.seal_authority_transfers();
                        span.record(
                            "runtime.materialization_ms",
                            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        );
                        if result.is_err() {
                            span.record("otel.status_code", "ERROR");
                        }
                        result
                    });
                    let result = worker.await.unwrap_or_else(|error| {
                        Err(format!("runtime materialization task failed: {error}"))
                    });
                    slot.seal_authority_transfers();
                    #[cfg(test)]
                    if let Some(barrier) = manager.runtime_result_fixed_barrier.lock().await.take()
                    {
                        barrier.wait().await;
                        barrier.wait().await;
                    }

                    if let Err(error) = &result {
                        if is_invalid_runtime_cwd_error(error) {
                            tracing::warn!(conv_id = %conversation_id, error = %error, "Serving static SSE transcript without starting runtime because persisted cwd is invalid");
                        } else {
                            tracing::error!(conv_id = %conversation_id, error = %error, "Runtime materialization failed after conversation stream opened");
                            let broadcaster =
                                manager.conversation_broadcaster(&conversation_id).await;
                            let _ = broadcaster.send_seq(|sequence_id| SseEvent::Error {
                                sequence_id,
                                error: user_facing_error::UserFacingError::internal(),
                            });
                        }
                    }

                    let removed_slot = {
                        let mut creations = manager.runtime_creations.lock().await;
                        let slot = creations.get(&conversation_id).expect(
                            "runtime materialization supervisor retains its single-flight slot",
                        );
                        slot.result_tx.send_replace(Some(result));
                        creations
                            .remove(&conversation_id)
                            .expect("published runtime materialization slot remains owned")
                    };
                    drop(removed_slot);
                });
            }

            loop {
                if let Some(result) = result_rx.borrow().clone() {
                    if let Some(authority) = rejected_authority {
                        if let Ok(handle) = result {
                            return Ok(handle);
                        }
                        inherited_authority = Some(authority);
                        break;
                    }
                    return result;
                }
                result_rx.changed().await.map_err(|_| {
                    "runtime materialization task exited without publishing a result".to_string()
                })?;
            }
        }
    }

    async fn persist_and_broadcast_system_message(
        &self,
        admitted: &mut AdmittedOperation,
        broadcaster: &SseBroadcaster,
        conversation_id: &str,
        text: String,
    ) -> Result<(), String> {
        use crate::db::SystemContent;

        let (reserved_range, reserved_sequences) = broadcaster
            .persisted_message_reservation_authority()
            .await
            .reserve_next_range(1)
            .expect("single checkpoint reservation");

        let message = self
            .db
            .add_message_with_seq(
                &uuid::Uuid::new_v4().to_string(),
                conversation_id,
                reserved_sequences[0],
                &crate::db::MessageContent::System(SystemContent { text }),
                None,
                None,
            )
            .await
            .map_err(|error| error.to_string())?;
        let _ = broadcaster
            .admitted_publication(admitted)
            .persisted_message(message);
        drop(reserved_range);
        Ok(())
    }

    pub(crate) async fn complete_database_terminal_recovery(
        &self,
        conversation_id: &str,
        recovery: DatabaseTerminalRecovery,
    ) {
        let DatabaseTerminalRecovery::Committed { projection } = recovery else {
            return;
        };
        if !projection.state.is_terminal() {
            if let Some(broadcaster) = self
                .existing_conversation_broadcaster(conversation_id)
                .await
            {
                let _ = broadcaster.send_seq(|seq| SseEvent::StateChange {
                    sequence_id: seq,
                    presentation_mode: projection.state.presentation_mode().to_string(),
                    state: projection.state.clone(),
                    state_updated_at: projection.state_updated_at,
                });
            }
            return;
        }
        if let Some(broadcaster) = self
            .existing_conversation_broadcaster(conversation_id)
            .await
        {
            let _ = broadcaster.send_seq(|seq| SseEvent::StateChange {
                sequence_id: seq,
                presentation_mode: projection.state.presentation_mode().to_string(),
                state: projection.state.clone(),
                state_updated_at: projection.state_updated_at,
            });
            let _ = broadcaster
                .send_seq(|seq| SseEvent::ConversationBecameTerminal { sequence_id: seq });
        }
    }

    async fn retire_coordinator_children_before_reconciliation(
        &self,
        conversation_id: &str,
    ) -> Result<(), DatabaseTerminalRecoveryError> {
        let parent = match self.db.get_conversation(conversation_id).await {
            Ok(parent) => parent,
            Err(crate::db::DbError::ConversationNotFound(_)) => return Ok(()),
            Err(error) => return Err(DatabaseTerminalRecoveryError::Retryable(error.to_string())),
        };
        if parent.runtime_role != crate::work_scope::RuntimeRole::Coordinator {
            return Ok(());
        }
        let pending = match &parent.state {
            ConvState::AwaitingSubAgents { pending, .. }
            | ConvState::CancellingSubAgents { pending, .. } => pending,
            ConvState::ToolExecuting {
                pending_sub_agents, ..
            }
            | ConvState::CancellingTool {
                pending_sub_agents, ..
            } => pending_sub_agents,
            _ => return Ok(()),
        };
        for pending_child in pending {
            let child = match self.db.get_conversation(&pending_child.agent_id).await {
                Ok(child) => child,
                Err(crate::db::DbError::ConversationNotFound(_)) => continue,
                Err(error) => {
                    return Err(DatabaseTerminalRecoveryError::Retryable(error.to_string()));
                }
            };
            if child.runtime_role == crate::work_scope::RuntimeRole::SubAgent
                && child.parent_conversation_id.as_deref() == Some(conversation_id)
                && child.attached_work_scope_id.is_none()
            {
                retire_inline_child_bash_controller(&self.bash_handles, &child.id).await;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) async fn reconcile_startup_obligated_parents(
        self: &Arc<Self>,
    ) -> Result<(), DatabaseTerminalRecoveryError> {
        let conversation_ids = self.startup_obligated_conversations.read().await.clone();
        for conversation_id in conversation_ids {
            let Ok(_owner) = self.acquire_local_authority_pass() else {
                return Ok(());
            };
            self.retire_coordinator_children_before_reconciliation(&conversation_id)
                .await?;
            let ids = HashSet::from([conversation_id]);
            let reconciled = self
                .db
                .reconcile_startup_obligated_parents(&ids)
                .await
                .map_err(|error| DatabaseTerminalRecoveryError::Retryable(error.to_string()))?;
            for reconciliation in reconciled {
                self.startup_obligated_conversations
                    .write()
                    .await
                    .remove(&reconciliation.conversation_id);
            }
        }
        let repo = self.db.workflow_repository();
        let mut consumed_action_ids = HashSet::new();
        loop {
            let actions = self
                .db
                .list_startup_parent_actions()
                .await
                .map_err(|error| DatabaseTerminalRecoveryError::Retryable(error.to_string()))?;
            if actions.is_empty() {
                break;
            }
            for action_record in actions {
                if !consumed_action_ids.insert(action_record.action_id) {
                    return Err(DatabaseTerminalRecoveryError::Unclassifiable(format!(
                        "startup parent action {} for {} did not advance",
                        action_record.action_id, action_record.conversation_id
                    )));
                }
                let Ok(_owner) = self.acquire_local_authority_pass() else {
                    return Ok(());
                };
                let conversation_id = action_record.conversation_id.clone();
                match action_record.action {
                    phoenix_db::StartupParentAction::Reconcile => {
                        self.retire_coordinator_children_before_reconciliation(&conversation_id)
                            .await?;
                        let ids = HashSet::from([conversation_id.clone()]);
                        let reconciled = self
                            .db
                            .reconcile_startup_obligated_parents(&ids)
                            .await
                            .map_err(|error| {
                                DatabaseTerminalRecoveryError::Retryable(error.to_string())
                            })?;
                        let _ = reconciled;
                        self.db
                            .delete_startup_parent_action(&conversation_id, action_record.action_id)
                            .await
                            .map_err(|error| {
                                DatabaseTerminalRecoveryError::Retryable(error.to_string())
                            })?;
                    }
                    phoenix_db::StartupParentAction::Resume => {
                        let current = repo
                            .load_owning_authoritative_turn(
                                &phoenix_workflow::ConversationAuthority(conversation_id.clone()),
                            )
                            .await
                            .map_err(|error| {
                                DatabaseTerminalRecoveryError::Retryable(error.to_string())
                            })?;
                        if current.as_ref().map(|turn| turn.id) != action_record.turn_id
                            || current.as_ref().map(|turn| turn.generation)
                                != action_record.turn_generation
                        {
                            self.db
                                .delete_startup_parent_action(
                                    &conversation_id,
                                    action_record.action_id,
                                )
                                .await
                                .map_err(|error| {
                                    DatabaseTerminalRecoveryError::Retryable(error.to_string())
                                })?;
                            continue;
                        }
                        let projection =
                            self.db
                                .get_conversation(&conversation_id)
                                .await
                                .map_err(|error| {
                                    DatabaseTerminalRecoveryError::Retryable(error.to_string())
                                })?;
                        if projection.state.is_terminal() {
                            if let Some(turn) = current {
                                repo.terminalize_authoritative_turn(
                                    &phoenix_db::workflow::TerminalizeAuthoritativeTurnInput {
                                        command: phoenix_workflow::TurnCommand::Cancel {
                                            turn_id: turn.id,
                                            expected_generation: turn.generation,
                                        },
                                        projection: Some(
                                            phoenix_db::workflow::PersistedConversationProjection {
                                                state: projection.state.clone(),
                                                state_updated_at: projection.state_updated_at,
                                            },
                                        ),
                                        provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement::for_conversation_state(
                                            &conversation_id,
                                            &projection.state,
                                        ),
                                    },
                                )
                                .await
                                .map_err(|error| {
                                    DatabaseTerminalRecoveryError::Retryable(error.to_string())
                                })?;
                            }
                            self.db
                                .delete_startup_parent_action(
                                    &conversation_id,
                                    action_record.action_id,
                                )
                                .await
                                .map_err(|error| {
                                    DatabaseTerminalRecoveryError::Retryable(error.to_string())
                                })?;
                            continue;
                        }
                        self.evict_runtime(
                            &conversation_id,
                            EvictionReason::RecoveryReconciliation,
                        )
                        .await;
                        self.get_or_create(&conversation_id)
                            .await
                            .map_err(|error| {
                                DatabaseTerminalRecoveryError::Retryable(format!(
                                    "failed to resume reconciled parent {conversation_id}: {error}"
                                ))
                            })?;
                        self.db
                            .delete_startup_parent_action(&conversation_id, action_record.action_id)
                            .await
                            .map_err(|error| {
                                DatabaseTerminalRecoveryError::Retryable(error.to_string())
                            })?;
                    }
                    phoenix_db::StartupParentAction::Cancel => {
                        let authority =
                            phoenix_workflow::ConversationAuthority(conversation_id.clone());
                        if let Some(turn) = repo
                            .load_owning_authoritative_turn(&authority)
                            .await
                            .map_err(|error| {
                                DatabaseTerminalRecoveryError::Retryable(error.to_string())
                            })?
                        {
                            if action_record.turn_id != Some(turn.id)
                                || action_record.turn_generation != Some(turn.generation)
                            {
                                self.db
                                    .delete_startup_parent_action(
                                        &conversation_id,
                                        action_record.action_id,
                                    )
                                    .await
                                    .map_err(|error| {
                                        DatabaseTerminalRecoveryError::Retryable(error.to_string())
                                    })?;
                                continue;
                            }
                            let conversation =
                                self.db.get_conversation(&conversation_id).await.map_err(
                                    |error| {
                                        DatabaseTerminalRecoveryError::Retryable(error.to_string())
                                    },
                                )?;
                            repo.terminalize_authoritative_turn(
                                &phoenix_db::workflow::TerminalizeAuthoritativeTurnInput {
                                    command: phoenix_workflow::TurnCommand::Cancel {
                                        turn_id: turn.id,
                                        expected_generation: turn.generation,
                                    },
                                    projection: Some(
                                        phoenix_db::workflow::PersistedConversationProjection {
                                            state: conversation.state.clone(),
                                            state_updated_at: conversation.state_updated_at,
                                        },
                                    ),
                                    provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement::for_conversation_state(
                                        &conversation_id,
                                    &conversation.state,
                                    ),
                                },
                            )
                            .await
                            .map_err(|error| {
                                DatabaseTerminalRecoveryError::Retryable(error.to_string())
                            })?;
                        }
                        self.evict_runtime(
                            &conversation_id,
                            EvictionReason::RecoveryReconciliation,
                        )
                        .await;
                        self.db
                            .delete_startup_parent_action(&conversation_id, action_record.action_id)
                            .await
                            .map_err(|error| {
                                DatabaseTerminalRecoveryError::Retryable(error.to_string())
                            })?;
                    }
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) async fn settle_database_terminal_obligation(
        &self,
        conversation_id: &str,
    ) -> Result<DatabaseTerminalRecovery, DatabaseTerminalRecoveryError> {
        let repo = self.db.workflow_repository();
        let Some(obligation) = repo
            .load_active_terminal_obligation(&phoenix_workflow::ConversationAuthority(
                conversation_id.to_string(),
            ))
            .await
            .map_err(|error| DatabaseTerminalRecoveryError::Retryable(error.to_string()))?
        else {
            return Ok(DatabaseTerminalRecovery::NoObligation);
        };
        let turn_id = obligation.turn_id;
        let projection = obligation.projection.clone();
        let conversation = self
            .db
            .get_conversation(conversation_id)
            .await
            .map_err(|error| {
                DatabaseTerminalRecoveryError::Retryable(format!(
                    "terminal obligation exists but conversation metadata is unreadable ({error})"
                ))
            })?;
        let parent_conversation_id = conversation.parent_conversation_id.clone();
        let command = match obligation.terminal {
            phoenix_workflow::TurnTerminal::Completed => phoenix_workflow::TurnCommand::Complete {
                turn_id: obligation.turn_id,
                expected_generation: obligation.expected_generation,
            },
            phoenix_workflow::TurnTerminal::Cancelled => phoenix_workflow::TurnCommand::Cancel {
                turn_id: obligation.turn_id,
                expected_generation: obligation.expected_generation,
            },
            phoenix_workflow::TurnTerminal::Failed { ref reason } => {
                phoenix_workflow::TurnCommand::Fail {
                    turn_id: obligation.turn_id,
                    expected_generation: obligation.expected_generation,
                    reason: reason.clone(),
                }
            }
        };
        let recovery = match repo
            .terminalize_authoritative_turn(
                &phoenix_db::workflow::TerminalizeAuthoritativeTurnInput {
                    command,
                    projection: Some(obligation.projection.clone()),
                    provider_replay_settlement: phoenix_core::domain::provider_replay::ProviderReplaySettlement::for_conversation_state(
                        conversation_id,
                        &obligation.projection.state,
                    ),
                },
            )
            .await
        {
            Ok(step)
                if matches!(
                    step.outcome,
                    phoenix_workflow::TurnOutcome::TerminalReplay { .. }
                ) =>
            {
                Ok(DatabaseTerminalRecovery::AlreadyCommitted)
            }
            Ok(_) => {
                if let Some(parent_id) = parent_conversation_id {
                    self.startup_obligated_conversations
                        .write()
                        .await
                        .insert(parent_id);
                }
                Ok(DatabaseTerminalRecovery::Committed {
                    projection: Box::new(projection),
                })
            }
            Err(settlement_error) => {
                match repo
                    .probe_terminal_projection(&obligation)
                    .await
                    .map_err(|probe_error| {
                        DatabaseTerminalRecoveryError::Unclassifiable(format!(
                            "terminal settlement failed ({settlement_error}); exact projection probe failed ({probe_error})"
                        ))
                    })?
                {
                    phoenix_db::workflow::TerminalProjectionProbe::Missing => {
                        if repo
                            .exact_turn_retired(turn_id, conversation_id)
                            .await
                            .map_err(|probe_error| {
                                DatabaseTerminalRecoveryError::Unclassifiable(format!(
                                    "terminal settlement failed ({settlement_error}); retirement probe failed ({probe_error})"
                                ))
                            })?
                        {
                            Ok(DatabaseTerminalRecovery::AlreadyCommitted)
                        } else {
                            Err(DatabaseTerminalRecoveryError::Unclassifiable(format!(
                                "terminal settlement failed ({settlement_error}); authoritative turn {turn_id:?} disappeared without exact retirement"
                            )))
                        }
                    }
                    phoenix_db::workflow::TerminalProjectionProbe::Current => {
                        Ok(DatabaseTerminalRecovery::Committed {
                            projection: Box::new(projection),
                        })
                    }
                    phoenix_db::workflow::TerminalProjectionProbe::Superseded => {
                        Ok(DatabaseTerminalRecovery::AlreadyCommitted)
                    }
                    phoenix_db::workflow::TerminalProjectionProbe::StillOwed => {
                        Err(DatabaseTerminalRecoveryError::StillOwed(
                            settlement_error.to_string(),
                        ))
                    }
                    phoenix_db::workflow::TerminalProjectionProbe::Unclassifiable => {
                        Err(DatabaseTerminalRecoveryError::Unclassifiable(format!(
                            "terminal settlement failed ({settlement_error}); authoritative turn no longer matches the exact obligation"
                        )))
                    }
                }
            }
        }?;
        if recovery.committed() {
            self.startup_obligated_conversations
                .write()
                .await
                .remove(conversation_id);
        }
        Ok(recovery)
    }

    #[allow(clippy::too_many_lines)]
    async fn materialize_runtime(
        self: &Arc<Self>,
        conversation_id: &str,
        slot: Arc<RuntimeMaterializationSlot>,
        exhausted_maintenance: bool,
    ) -> Result<ConversationHandle, String> {
        if let Some(handle) = self.runtimes.read().await.get(conversation_id).cloned() {
            return Ok(handle);
        }

        #[cfg(test)]
        if self
            .runtime_materialization_panics
            .lock()
            .await
            .remove(conversation_id)
        {
            panic!("injected runtime materialization panic");
        }

        // Reserve the broadcaster before any slow DB/filesystem discovery. SSE
        // subscribers and the eventual runtime therefore share one channel even
        // when they arrive while materialization is in flight.
        let broadcaster = self.conversation_broadcaster(conversation_id).await;

        #[cfg(test)]
        if let Some(barrier) = self
            .runtime_materialization_barriers
            .lock()
            .await
            .remove(conversation_id)
        {
            barrier.wait().await;
            barrier.wait().await;
        }

        let (materialization_admission, inherited_materialization) = match slot.take_authority() {
            Some(owner) => (owner, true),
            None => (
                self.acquire_local_authority_pass().map_err(|()| {
                    "runtime admission closed after fatal local authority loss".to_string()
                })?,
                false,
            ),
        };
        let mut conv = self
            .db
            .get_conversation(conversation_id)
            .await
            .map_err(|e| e.to_string())?;
        let terminal_recovery = match self
            .settle_database_terminal_obligation(conversation_id)
            .await
        {
            Ok(recovery) => recovery,
            Err(DatabaseTerminalRecoveryError::Unclassifiable(error)) => {
                self.signal_fatal_local_authority("runtime_materialization_terminal_recovery");
                return Err(format!(
                    "fatal local terminal authority is unclassifiable: {error}"
                ));
            }
            Err(error) => return Err(error.to_string()),
        };
        let terminal_committed = terminal_recovery.committed();
        self.complete_database_terminal_recovery(conversation_id, terminal_recovery)
            .await;
        if terminal_committed {
            conv = self
                .db
                .get_conversation(conversation_id)
                .await
                .map_err(|e| e.to_string())?;
        }

        let cleanup_conversation = conv.clone();

        let is_sub_agent = conv.parent_conversation_id.is_some();
        let is_coordinator =
            !is_sub_agent && conv.runtime_role == crate::work_scope::RuntimeRole::Coordinator;
        let is_coordinator_research = if let Some(parent_id) = &conv.parent_conversation_id {
            self.db
                .get_conversation(parent_id)
                .await
                .map_err(|error| error.to_string())?
                .runtime_role
                == crate::work_scope::RuntimeRole::Coordinator
        } else {
            false
        };
        let conv_cwd = if is_coordinator || is_coordinator_research {
            None
        } else {
            Some(
                crate::conversation_cwd::validate_conversation_cwd_for_runtime(
                    conversation_id,
                    &conv.cwd,
                )
                .map_err(|e| {
                    format!(
                        "Conversation '{conversation_id}' has an invalid working directory: {e}"
                    )
                })?,
            )
        };

        // An overload incident owns its already-resolved model identity. Do not
        // run that identity through catalog replacement after restart: doing so
        // would silently move the admitted request to another selected model.
        let persisted_overload_model = persisted_overload_model(&conv.state);
        let model_id = if let Some(model_id) = persisted_overload_model {
            model_id.to_string()
        } else {
            let stored_model_id = conv
                .model
                .clone()
                .unwrap_or_else(|| self.llm_registry.default_model_id());
            self.llm_registry.resolve_model_id(&stored_model_id)?
        };
        let context_window = self.llm_registry.context_window(&model_id);
        let output_budget = usize::try_from(
            self.llm_registry
                .output_token_limit(&model_id)
                .ok_or_else(|| {
                    format!("Model '{model_id}' has no declared output-token maximum")
                })?,
        )
        .unwrap_or(usize::MAX);
        let approved_task_objective = self
            .db
            .get_approved_task_objective(conversation_id)
            .await
            .map_err(|error| format!("Failed to load approved-task objective: {error}"))?;

        let mode_context = conv_mode_to_context(&conv.conv_mode);
        let mut context = if is_sub_agent {
            let root_id = find_root_conversation_id(&self.db, conversation_id).await;
            ConvContext::sub_agent_with_environment(
                &conv.id,
                conv_cwd
                    .as_ref()
                    .map_or(phoenix_core::domain::sm_state::ConversationExecutionEnvironment::NoFilesystem,
                        |cwd| phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem { working_dir: cwd.path_buf() }),
                &model_id,
                context_window,
                output_budget,
                root_id,
            )
        } else if is_coordinator {
            ConvContext::coordinator(&conv.id, &model_id, context_window, output_budget)
        } else {
            ConvContext::new(
                &conv.id,
                conv_cwd
                    .as_ref()
                    .expect("ordinary conversation has filesystem environment")
                    .path_buf(),
                &model_id,
                context_window,
                output_budget,
            )
        };
        context.resource_scope = match conv.attached_work_scope_id.clone() {
            Some(scope) => crate::work_scope::ResourceScopeKey::Work(scope),
            None if conv.runtime_role == crate::work_scope::RuntimeRole::Coordinator => {
                crate::work_scope::ResourceScopeKey::Coordinator
            }
            None if is_sub_agent => {
                crate::work_scope::ResourceScopeKey::Unattached(conv.id.clone())
            }
            None => return Err("ordinary conversation is missing its work scope".to_string()),
        };
        let authority_resolution =
            crate::resource_authority::resolve_resource_authority(self.db(), &conv)
                .await
                .map_err(|error| format!("Failed to load resource authority: {error}"))?;
        context.resource_authority = authority_resolution.authority;
        context.mode_context = Some(mode_context);
        context.effort = conv.effort;
        context.service_tier = self
            .llm_registry
            .effective_service_tier(&model_id, conv.service_tier)
            .into();
        context.effective_effort = self.llm_registry.effective_effort(&model_id, conv.effort);
        context.explore_bash = ExploreToolPolicy::from_platform(&self.platform).bash();
        context.desired_base_branch = conv.desired_base_branch.clone();
        context.mode = match &conv.conv_mode {
            ConvMode::Direct => ModeKind::Direct,
            ConvMode::Explore { .. }
            | ConvMode::AttachedWorkChild
            | ConvMode::Work { .. }
            | ConvMode::DetachedProductCreation { .. }
            | ConvMode::DetachedApprovedTask { .. } => ModeKind::Managed,
            ConvMode::Branch { .. } => ModeKind::Branch,
        };
        context.work_scope_worktree = authority_resolution.worktree_path().map(PathBuf::from);
        if matches!(conv.conv_mode, ConvMode::AttachedWorkChild)
            && context.work_scope_worktree.is_none()
        {
            return Err("Attached Work child requires an allocated WorkScope worktree".to_string());
        }
        // Discover the project's tasks directory once at conversation
        // startup; cached for the lifetime of this runtime so state machine,
        // executor, patch tool registration, and system prompt all agree on
        // the same name without re-walking the worktree.
        if let Some(root) = context.execution_environment.working_dir() {
            context.tasks_dir_name = taskmd_core::discover::discover_or_default(root)
                .to_string_lossy()
                .into_owned();
        }
        // Pin the LLM-facing language for the lifetime of this runtime so
        // the system prompt and tool descriptions stay consistent across all
        // turns even if the global default changes mid-conversation.
        context.llm_language = conv.llm_language;
        // Restore a named-agent persona (REQ-AG-006) on the resume path: it is
        // set at spawn on the fresh ConvContext, but a runtime recreated mid-run
        // (e.g. model-upgrade eviction) rebuilds the context from the DB, so the
        // persona must be re-read here or remaining turns lose it.
        if is_sub_agent {
            match self.db.get_sub_agent_persona(conversation_id).await {
                Ok(persona) => context.persona = persona,
                Err(e) => tracing::warn!(
                    error = %e,
                    conv_id = %conversation_id,
                    "Failed to read sub-agent persona on resume; falling back to the generic prompt"
                ),
            }
        }
        if is_sub_agent {
            context.max_turns = self
                .db
                .sub_agent_dispatch_config(conversation_id)
                .await
                .map_err(|error| error.to_string())?
                .0;
        }

        let (event_tx, event_rx) = mpsc::channel(32);
        let (acknowledged_event_tx, acknowledged_event_rx) = mpsc::channel(1);
        tracing::debug!(
            conv_id = %conversation_id,
            receivers = broadcaster.receiver_count(),
            "Runtime adopting reserved broadcaster; SSE clients stay connected"
        );

        // Consume any recorded model-upgrade eviction for this conversation.
        // Drives the wording of the auto-continue recovery message below
        // (task 02710).
        let model_upgrade = self
            .evicted_model_upgrades
            .write()
            .await
            .remove(conversation_id);
        let evicted_for_model_upgrade = model_upgrade.is_some();

        // Create production adapters
        let storage = DatabaseStorage::new(self.db.clone());
        let pinned_connection = if is_sub_agent {
            self.db
                .get_sub_agent_execution_connection(conversation_id)
                .await
                .map_err(|error| error.to_string())?
        } else {
            None
        };
        let llm_client = RegistryLlmClient::new(self.llm_registry.clone(), model_id)
            .with_connection(pinned_connection);

        let agent_config = if is_sub_agent {
            phoenix_agents::AgentConfig::default()
        } else {
            phoenix_agents::load_user_config().unwrap_or_else(|error| {
                tracing::error!(%error, "Phoenix agent configuration unavailable; using generic workers only");
                phoenix_agents::AgentConfig::default()
            })
        };
        let agent_catalog: Arc<[phoenix_agents::AgentDefinition]> =
            Arc::from(agent_config.agents.clone());
        context.is_coordinator = is_coordinator;

        let tool_executor = if is_sub_agent {
            if is_coordinator_research {
                ToolRegistryExecutor::builtin_only(
                    ToolRegistry::coordinator_research(crate::coordinator_tools::research_tools(
                        crate::api::global_read::GlobalReadService::new(
                            self.db.clone(),
                            self.message_retriever.clone(),
                        ),
                        self.db.clone(),
                    )),
                    agent_catalog.clone(),
                )
            } else {
                let registry = sub_agent_registry_for_authority(
                    context.resource_authority,
                    ExploreToolPolicy::from_platform(&self.platform),
                );
                ToolRegistryExecutor::with_mcp(
                    registry,
                    self.mcp_manager.clone(),
                    agent_catalog.clone(),
                )
            }
        } else {
            use crate::db::ConvMode;
            if is_coordinator {
                let coordinator_catalog =
                    crate::skills::AuthenticatedCoordinatorSkillCatalog::discover(
                        crate::skills::builtin::default_extract_dir().as_deref(),
                    );
                ToolRegistryExecutor::builtin_only(
                    self.coordinator_tool_registry(conversation_id, coordinator_catalog.clone())
                        .await?,
                    agent_catalog.clone(),
                )
                .with_coordinator_skill_catalog(coordinator_catalog)
            } else {
                let global_read = crate::api::global_read::GlobalReadService::new(
                    self.db.clone(),
                    self.message_retriever.clone(),
                );
                if conv.runtime_role != crate::work_scope::RuntimeRole::User {
                    return Err("ordinary parent tool registry requires user runtime role".into());
                }
                let send_chat =
                    Arc::new(crate::send_chat_service::SendChatApplicationService::new(
                        self.db.clone(),
                        self.clone(),
                    ));
                let writing_tools =
                    crate::coordinator_tools::writing_tools(global_read.clone(), send_chat);
                let predecessor_tool = crate::coordinator_tools::previous_transcripts_tool(
                    global_read,
                    conv.product_conversation_id.clone(),
                    conv.id.clone(),
                );
                let approved_registry = approved_managed_registry(
                    &conv.conv_mode,
                    context.resource_authority,
                    approved_task_objective.as_ref(),
                    agent_catalog.to_vec(),
                    writing_tools.clone(),
                )?;
                let (registry, upgrade_writing_tools) = match (approved_registry, conv.conv_mode) {
                    (Some(registry), _) => (registry, None),
                    (None, ConvMode::Explore { .. } | ConvMode::DetachedProductCreation { .. }) => {
                        (
                            ToolRegistry::explore(
                                &context.tasks_dir_name,
                                agent_catalog.to_vec(),
                                ExploreToolPolicy::from_platform(&self.platform),
                            ),
                            Some(writing_tools),
                        )
                    }
                    (None, ConvMode::AttachedWorkChild) => {
                        return Err(
                            "Attached Work child requires sub-agent runtime role".to_string()
                        );
                    }
                    (None, ConvMode::Direct) => (
                        ToolRegistry::direct(agent_catalog.to_vec())
                            .try_with_writing_conversation_tools(writing_tools)?,
                        None,
                    ),
                    (
                        None,
                        ConvMode::Work { .. }
                        | ConvMode::Branch { .. }
                        | ConvMode::DetachedApprovedTask { .. },
                    ) => (
                        ToolRegistry::git_backed_writing_parent(
                            agent_catalog.to_vec(),
                            writing_tools,
                        )?,
                        None,
                    ),
                };
                let reminder_tool = crate::reminder_service::tool(self, conv.id.clone());
                let registry = registry
                    .try_with_host_bound_tool(predecessor_tool.clone())?
                    .try_with_host_bound_tool(reminder_tool.clone())?;
                let registry = if crate::slack_gateway::has_explicit_binding(
                    &self.db,
                    conv.product_conversation_id.as_str(),
                )
                .await?
                {
                    registry.try_with_host_bound_tool(crate::slack_gateway::reply::tool(
                        self.db.clone(),
                        conv.product_conversation_id.to_string(),
                    ))?
                } else {
                    registry
                };
                ToolRegistryExecutor::with_mcp(
                    registry,
                    self.mcp_manager.clone(),
                    agent_catalog.clone(),
                )
                .with_writing_tools(upgrade_writing_tools)
                .with_predecessor_tool(predecessor_tool)
                .with_host_bound_tool(reminder_tool)
            }
        };

        let recovery_started = std::time::Instant::now();
        let mut active_direct_turn = crate::runtime::traits::MessageStore::load_active_direct_turn(
            &storage,
            conversation_id,
        )
        .await?;
        let mut recovered_terminal_obligation = self
            .load_active_direct_turn_terminal_obligation(conversation_id)
            .await?
            .filter(|obligation| {
                active_direct_turn.as_ref().is_some_and(|loaded| {
                    loaded.active().turn_id == obligation.turn_id
                        && loaded.active().generation == obligation.expected_generation
                })
            });
        let occurrence_recovery = self.execution_occurrence_recovery(conversation_id).await?;
        let mut has_resumable_occurrence = occurrence_recovery
            .as_ref()
            .is_some_and(ExecutionOccurrenceRecovery::needs_resume);
        if has_resumable_occurrence {
            recovered_terminal_obligation = None;
        }
        // Determine initial state: check if conversation needs auto-continuation
        // REQ-BED-007 says resume from idle, but we need to handle interrupted turns
        let (startup_llm_recovery_ack_tx, startup_llm_recovery_ack_rx) = oneshot::channel();
        let startup_llm_recovery_ack = Arc::new(AsyncMutex::new(Some(startup_llm_recovery_ack_rx)));
        let (mut initial_state, mut initial_state_updated_at, mut needs_auto_continue) =
            if let Some(obligation) = &recovered_terminal_obligation {
                (
                    obligation.projection.state.clone(),
                    obligation.projection.state_updated_at,
                    false,
                )
            } else {
                self.determine_resume_state(conversation_id).await?
            };
        if recovered_terminal_obligation.is_none() && initial_state != conv.state {
            let projected = if has_resumable_occurrence {
                self.db
                    .project_execution_occurrence_requesting(
                        conversation_id,
                        &occurrence_recovery
                            .as_ref()
                            .ok_or_else(|| {
                                "resumable execution occurrence lost its source identity"
                                    .to_string()
                            })?
                            .source_message_id,
                        &initial_state,
                        &initial_state_updated_at,
                    )
                    .await
                    .map_err(|error| error.to_string())?
            } else if needs_auto_continue {
                if let Some(turn) = active_direct_turn.as_ref() {
                    self.db
                        .project_active_direct_turn_requesting(
                            conversation_id,
                            turn.active().turn_id.0,
                            turn.active().generation,
                            &initial_state,
                            &initial_state_updated_at,
                        )
                        .await
                        .map_err(|error| error.to_string())?
                } else {
                    false
                }
            } else {
                true
            };
            if !projected {
                let committed = self
                    .db
                    .get_conversation(conversation_id)
                    .await
                    .map_err(|error| error.to_string())?;
                initial_state = committed.state;
                initial_state_updated_at = committed.state_updated_at;
                needs_auto_continue = false;
                has_resumable_occurrence = false;
                active_direct_turn = crate::runtime::traits::MessageStore::load_active_direct_turn(
                    &storage,
                    conversation_id,
                )
                .await?;
                recovered_terminal_obligation = self
                    .load_active_direct_turn_terminal_obligation(conversation_id)
                    .await?
                    .filter(|obligation| {
                        active_direct_turn.as_ref().is_some_and(|loaded| {
                            loaded.active().turn_id == obligation.turn_id
                                && loaded.active().generation == obligation.expected_generation
                        })
                    });
            }
        }
        tracing::Span::current().record(
            "runtime.recovery_projection_ms",
            u64::try_from(recovery_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        );
        let startup_creation_completion =
            if matches!(initial_state, ConvState::LlmRequesting { .. }) {
                self.db
                    .get_conversation_creation_job_for_conversation(conversation_id)
                    .await
                    .map_err(|e| e.to_string())?
                    .and_then(|job| match job.protocol.status {
                        phoenix_core::domain::creation_protocol::CreationStatus::Claimed(claim) => {
                            Some((job.id, claim))
                        }
                        _ => None,
                    })
            } else {
                None
            };
        let resumable_owner = startup_creation_completion.is_some()
            || matches!(initial_state, ConvState::SeededLlmRequesting { .. })
            || needs_auto_continue
            || has_resumable_occurrence
            || self
                .db
                .has_pending_approval_request(conversation_id)
                .await
                .map_err(|error| error.to_string())?
            || self
                .db
                .has_committed_steering_turn(conversation_id)
                .await
                .map_err(|error| error.to_string())?;
        let materialized_baton = matches!(
            active_direct_turn,
            Some(LoadedActiveDirectTurn::Materialized { .. })
        );
        let startup_llm_recovery = if needs_auto_continue && materialized_baton {
            crate::runtime::executor::StartupLlmRecovery::ResumeOwedBaton
        } else if resumable_owner {
            crate::runtime::executor::StartupLlmRecovery::ResumeCommittedSteering
        } else {
            crate::runtime::executor::StartupLlmRecovery::SettleInterrupted
        };

        let active_direct_turn = if let Some(loaded) = active_direct_turn {
            let is_materialized = matches!(loaded, LoadedActiveDirectTurn::Materialized { .. });
            let active = loaded.into_active();
            if let Some(obligation) = recovered_terminal_obligation {
                let terminal = match obligation.terminal {
                    phoenix_workflow::TurnTerminal::Completed => {
                        crate::runtime::traits::ActiveDirectTurnTerminal::Completed
                    }
                    phoenix_workflow::TurnTerminal::Cancelled => {
                        crate::runtime::traits::ActiveDirectTurnTerminal::Cancelled
                    }
                    phoenix_workflow::TurnTerminal::Failed { reason } => {
                        crate::runtime::traits::ActiveDirectTurnTerminal::Failed { reason }
                    }
                };
                crate::runtime::traits::MessageStore::settle_active_direct_turn(
                    &storage,
                    &crate::runtime::traits::ActiveDirectTurnSettlement {
                        conversation_id: conversation_id.to_string(),
                        turn: active,
                        terminal,
                        state: obligation.projection.state,
                        state_updated_at: obligation.projection.state_updated_at,
                        execution_occurrence_message_id: None,
                    },
                )
                .await?;
                None
            } else if is_materialized {
                Some(active)
            } else {
                None
            }
        } else {
            None
        };

        let (handoff_review_tx, handoff_review_rx) = mpsc::channel(1);
        let runtime: ProductionRuntime = ConversationRuntime::new(
            context,
            initial_state.clone(),
            storage,
            llm_client,
            tool_executor,
            self.browser_sessions.clone(),
            self.bash_handles.clone(),
            self.tmux_registry.clone(),
            self.llm_registry.clone(),
            self.terminals.clone(),
            event_rx,
            event_tx.clone(),
            broadcaster.clone(),
        );
        let (event_tx, acknowledged_event_tx, cancellation_input_rx) =
            cancellation_inbox::channel(event_tx, acknowledged_event_tx);
        let runtime = runtime
            .with_cancellation_input_receiver(cancellation_input_rx)
            .with_acknowledged_event_receiver(acknowledged_event_rx)
            .with_actor_database(self.db.clone())
            .with_handoff_review_receiver(handoff_review_rx);
        let runtime = runtime
            .with_model_route_switch(model_upgrade.unwrap_or(false))
            .with_exhausted_maintenance(exhausted_maintenance)
            .with_startup_llm_recovery(startup_llm_recovery)
            .with_startup_llm_recovery_ack(startup_llm_recovery_ack_tx)
            .with_state_updated_at(initial_state_updated_at)
            .with_active_direct_turn(active_direct_turn)
            .with_spawn_channels(self.spawn_tx.clone(), self.cancel_tx.clone())
            .with_credential_helper(self.credential_helper.clone())
            .with_agent_config(agent_config);
        let runtime = if !is_sub_agent && !is_coordinator {
            runtime.with_previous_transcripts(
                crate::api::global_read::GlobalReadService::new(
                    self.db.clone(),
                    self.message_retriever.clone(),
                ),
                crate::api::global_read::PreviousTranscriptsBinding::new(
                    conv.product_conversation_id.clone(),
                    conv.id.clone(),
                ),
            )
        } else {
            runtime
        };
        let runtime = if let Some(parent_conversation_id) = conv.parent_conversation_id.clone() {
            runtime.with_parent_dispatch(
                parent_conversation_id,
                Arc::new(AddressedConversationEventDispatcher::new(Arc::clone(self))),
            )
        } else {
            runtime
        };

        let runtime = if let Some((job_id, claim)) = startup_creation_completion {
            runtime.with_startup_creation_completion(job_id, claim)
        } else {
            runtime
        };

        // Create the live-state watch channel seeded with the initial state.
        // The executor writes to `state_tx` on every transition; the handle
        // exposes `state_rx` to HTTP handlers via `effective_conversation_state`.
        let (state_tx, state_rx) = watch::channel(initial_state);
        let runtime = runtime
            .with_state_watcher(state_tx)
            .with_fatal_local_authority_fence(Arc::clone(&self.fatal_local_authority_fence));

        // If auto-continuing, inject a system message so the LLM knows a restart
        // happened. This also serves as the restart loop counter — recovery.rs
        // counts consecutive restart system messages at the tail of the history.
        if needs_auto_continue {
            use crate::runtime::recovery::RESTART_SYSTEM_MESSAGE_MARKER;

            // Keep the marker prefix regardless of cause: recovery.rs counts
            // consecutive marker messages at the tail as the restart-loop
            // guard. Only the human-readable cause differs (task 02710).
            let restart_msg = if evicted_for_model_upgrade {
                format!(
                    "{RESTART_SYSTEM_MESSAGE_MARKER} This conversation was resumed \
                     because its model was upgraded. The last tool execution was \
                     interrupted by the model switch. Review the tool results \
                     above before deciding what to do next. Do NOT re-execute the \
                     same command that was just running."
                )
            } else {
                format!(
                    "{RESTART_SYSTEM_MESSAGE_MARKER} This conversation was interrupted \
                     by a server restart. The last tool execution may have caused the \
                     restart. Review the tool results above before deciding what to do \
                     next. Do NOT re-execute the same command that was just running."
                )
            };
            let mut restart_admission = self.acquire_local_authority_pass().map_err(|()| {
                "runtime admission closed before restart marker persistence".to_string()
            })?;
            self.persist_and_broadcast_system_message(
                &mut restart_admission,
                &broadcaster,
                conversation_id,
                restart_msg,
            )
            .await
            .map_err(|error| {
                format!("failed to persist required restart recovery marker: {error}")
            })?;
            tracing::info!(conv_id = %conversation_id, "Will auto-continue interrupted conversation");
        }

        // Fence the final durable queue snapshot through live-handle
        // publication and executor spawn. Queue mutations use the same gate,
        // so either they commit first and this reload observes them, or the
        // live executor is published first and receives their channel event.
        let steering_projection_gate = self.steering_projection.gate_for(conversation_id).await;
        let steering_projection_guard = steering_projection_gate.clone().lock_owned().await;
        let steering_queue = self
            .db
            .get_steering_queue(conversation_id)
            .await
            .map_err(|e| e.to_string())?;
        let runtime = runtime
            .with_steering_queue(steering_queue)
            .with_steering_projection_gate(steering_projection_gate);

        // Start runtime in background
        let conv_id = conversation_id.to_string();
        let manager_for_cleanup = Arc::clone(self);
        // Shared with the executor: event senders deposit their ambient span
        // here so the turn it starts can link back to the triggering request.
        let turn_trigger = runtime.turn_trigger_slot();
        // Unique token for this runtime instance. Cleanup guards against
        // removing a replacement entry created after eviction.
        let identity = Arc::new(());
        let cleanup_identity = identity.clone();
        let handle = ConversationHandle {
            event_tx: event_tx.clone(),
            acknowledged_event_tx: acknowledged_event_tx.clone(),
            handoff_review_tx: Some(handoff_review_tx.clone()),
            turn_trigger: turn_trigger.clone(),
            broadcast_tx: broadcaster.clone(),
            identity: identity.clone(),
            state_rx: state_rx.clone(),
            startup_llm_recovery_ack: Arc::clone(&startup_llm_recovery_ack),
        };
        // Another caller may have completed construction while this caller was
        // awaiting DB/tool setup. Publish exactly one runtime and discard the
        // losing, not-yet-spawned executor.
        {
            let materialization_admission =
                inherited_materialization.then_some(materialization_admission);
            let mut runtimes = self.runtimes.write().await;
            let mut reservations = self.evicted_broadcasters.write().await;
            let sealed_authority = slot.seal_authority_transfers();
            #[cfg(test)]
            if let Some(barrier) = self.runtime_authority_sealed_barrier.lock().await.take() {
                barrier.wait().await;
                barrier.wait().await;
            }
            let _publication_admission = match sealed_authority.or(materialization_admission) {
                Some(admitted) => admitted,
                None => self.acquire_local_authority_pass().map_err(|()| {
                    broadcaster.close_publication();
                    reservations.remove(conversation_id);
                    "runtime admission closed after fatal local authority loss".to_string()
                })?,
            };
            if let Some(existing) = runtimes.get(conversation_id) {
                let existing = existing.clone();
                reservations.remove(conversation_id);
                return Ok(existing);
            }
            *self
                .primary_actor_lifetimes
                .lock()
                .expect("actor lifetime registry")
                .entry(conversation_id.to_string())
                .or_default() += 1;
            runtimes.insert(
                conversation_id.to_string(),
                ConversationHandle {
                    event_tx,
                    acknowledged_event_tx,
                    handoff_review_tx: Some(handoff_review_tx),
                    turn_trigger,
                    broadcast_tx: broadcaster,
                    identity,
                    state_rx,
                    startup_llm_recovery_ack: Arc::clone(&startup_llm_recovery_ack),
                },
            );
            // The live handle and reservation hand-off change atomically under
            // the same lock order used by `conversation_broadcaster`.
            reservations.remove(conversation_id);
        }

        tokio::spawn(async move {
            let disposition = runtime.run().await;
            manager_for_cleanup
                .handle_primary_runtime_exit(&cleanup_conversation, disposition)
                .await;

            // Only remove this runtime's HashMap entry. After evict_runtime()
            // a new runtime may have been inserted under the same key; we must
            // not evict that replacement.
            let mut recreation_broadcaster = None;
            let removed = {
                let mut runtimes = manager_for_cleanup.runtimes.write().await;
                {
                    let mut actors = manager_for_cleanup
                        .primary_actor_lifetimes
                        .lock()
                        .expect("actor lifetime registry");
                    let count = actors.get_mut(&conv_id).expect("published actor lifetime");
                    *count -= 1;
                    if *count == 0 {
                        actors.remove(&conv_id);
                    }
                }
                if runtimes
                    .get(&conv_id)
                    .is_some_and(|h| Arc::ptr_eq(&h.identity, &cleanup_identity))
                {
                    let retired = runtimes.remove(&conv_id).expect("identity-checked runtime");
                    if disposition == executor::RuntimeExitDisposition::RecreateFromDatabase {
                        let broadcaster = retired.broadcast_tx;
                        manager_for_cleanup
                            .evicted_broadcasters
                            .write()
                            .await
                            .insert(conv_id.clone(), broadcaster.clone());
                        recreation_broadcaster = Some(broadcaster);
                    }
                    true
                } else {
                    false
                }
            };
            if removed {
                tracing::info!(conv_id = %conv_id, "Conversation runtime finished and cleaned up");
            } else {
                tracing::debug!(
                    conv_id = %conv_id,
                    "Runtime cleanup: entry replaced after eviction, skipping remove"
                );
            }
            if disposition != executor::RuntimeExitDisposition::FatalLocalAuthorityLoss {
                if let Err(error) = manager_for_cleanup.resume_pending_close_settlements().await {
                    tracing::error!(%error, conv_id = %conv_id, "failed to re-evaluate Close settlement after runtime exit");
                }
            }
            if let Some(broadcaster) = recreation_broadcaster {
                manager_for_cleanup.schedule_runtime_recreation(conv_id, broadcaster);
            }
        });

        drop(steering_projection_guard);

        Ok(handle)
    }

    fn schedule_runtime_recreation(
        self: &Arc<Self>,
        conversation_id: String,
        stale_broadcaster: SseBroadcaster,
    ) -> tokio::task::JoinHandle<()> {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(error) = manager.get_or_create(&conversation_id).await {
                tracing::warn!(%error, conversation_id,
                    "Runtime reconstruction failed; scheduling one bounded retry");
                let _ = manager
                    .schedule_runtime_reconstruction_retry(conversation_id, stale_broadcaster)
                    .await;
            }
        })
    }

    /// Inject a fake live handle carrying a specific `ConvState` into the
    /// handle map.  Test-only: simulates the post-restart auto-resume window
    /// where the executor has entered a transient state that has not yet been
    /// persisted to the DB row.
    #[cfg(test)]
    pub(crate) async fn inject_handle_for_test(&self, conv_id: &str, live_state: ConvState) {
        let (event_tx, event_rx) = mpsc::channel(32);
        let (acknowledged_event_tx, _acknowledged_event_rx) = mpsc::channel(1);
        // Keep the receiver alive so sends into event_tx succeed (a dropped
        // receiver closes the channel and causes `enqueue_steer_message` to err).
        tokio::spawn(async move {
            let mut rx = event_rx;
            while rx.recv().await.is_some() {}
        });
        let (_state_tx, state_rx) = watch::channel(live_state);
        self.runtimes.write().await.insert(
            conv_id.to_string(),
            ConversationHandle {
                event_tx: crate::runtime::ConversationEventSender::for_test_receiver(event_tx),
                acknowledged_event_tx:
                    crate::runtime::cancellation_inbox::AcknowledgedEventSender::for_test_receiver(
                        acknowledged_event_tx,
                    ),
                handoff_review_tx: None,
                turn_trigger: TurnTriggerSlot::default(),
                broadcast_tx: SseBroadcaster::new(SSE_BROADCAST_CAPACITY, 0),
                identity: Arc::new(()),
                state_rx,
                startup_llm_recovery_ack: Arc::new(AsyncMutex::new(None)),
            },
        );
    }

    /// Inject a fake live handle and return its event receiver so a handler
    /// test can assert executor notifications directly.
    #[cfg(test)]
    pub(crate) async fn inject_handle_with_event_capture_for_test(
        &self,
        conv_id: &str,
        live_state: ConvState,
    ) -> mpsc::Receiver<Event> {
        let (event_tx, event_rx) = mpsc::channel(32);
        let (acknowledged_event_tx, _acknowledged_event_rx) = mpsc::channel(1);
        let (_state_tx, state_rx) = watch::channel(live_state);
        self.runtimes.write().await.insert(
            conv_id.to_string(),
            ConversationHandle {
                event_tx: crate::runtime::ConversationEventSender::for_test_receiver(event_tx),
                acknowledged_event_tx:
                    crate::runtime::cancellation_inbox::AcknowledgedEventSender::for_test_receiver(
                        acknowledged_event_tx,
                    ),
                handoff_review_tx: None,
                turn_trigger: TurnTriggerSlot::default(),
                broadcast_tx: SseBroadcaster::new(SSE_BROADCAST_CAPACITY, 0),
                identity: Arc::new(()),
                state_rx,
                startup_llm_recovery_ack: Arc::new(AsyncMutex::new(None)),
            },
        );
        event_rx
    }

    /// Evict an active runtime so it gets recreated with fresh config on next access.
    /// Used after model upgrades to pick up the new model and context window.
    ///
    /// The old broadcaster is preserved in `evicted_broadcasters` so the new
    /// runtime can inherit it — existing SSE clients remain subscribed to the
    /// same channel without needing to reconnect. A `Shutdown` event is sent
    /// to the old runtime so it exits cleanly and releases its broadcaster
    /// clone, completing the hand-off.
    pub async fn evict_runtime(&self, conversation_id: &str, reason: EvictionReason) {
        let old = {
            let mut runtimes = self.runtimes.write().await;
            let mut reservations = self.evicted_broadcasters.write().await;
            let old = runtimes.remove(conversation_id);
            if let Some(handle) = &old {
                reservations.insert(conversation_id.to_string(), handle.broadcast_tx.clone());
            }
            old
        };

        // Record the cause unconditionally (even if no runtime was live): the
        // next get_or_create recreates the conversation with the new model and
        // its recovery message should name the real cause (task 02710).
        match reason {
            EvictionReason::ModelUpgrade { model_changed } => {
                self.evicted_model_upgrades
                    .write()
                    .await
                    .entry(conversation_id.to_string())
                    .and_modify(|changed| *changed |= model_changed)
                    .or_insert(model_changed);
            }
            EvictionReason::CreationProvisioned
            | EvictionReason::LanguageChanged
            | EvictionReason::SteeringReconciliation
            | EvictionReason::RecoveryReconciliation
            | EvictionReason::SubAgentTerminalBeforeDispatch => {}
        }

        if let Some(handle) = old {
            let receivers = handle.broadcast_tx.receiver_count();
            // Signal old runtime to exit cleanly. It drops its broadcaster
            // clone on exit, completing the reference hand-off.
            let _ = handle.event_tx.send(Event::Shutdown).await;
            tracing::info!(
                conv_id = %conversation_id,
                sse_receivers = receivers,
                "Runtime evicted; shutdown signal sent, broadcaster preserved for new runtime"
            );
        }
    }

    // REQ-LL-003
    pub(crate) async fn change_idle_coordinator_language(
        &self,
        id: &str,
        language: crate::llm_language::LlmLanguage,
    ) -> Result<bool, phoenix_db::DbError> {
        let _messages = self.lock_message_acceptance(id).await;
        let creations = self.runtime_creations.lock().await;
        if creations.contains_key(id)
            || self
                .effective_conversation_state(id)
                .await
                .is_some_and(|state| !matches!(state, ConvState::Idle))
        {
            return Ok(false);
        }
        let applied = self.db.set_idle_coordinator_language(id, language).await?;
        if applied {
            self.evict_runtime(id, EvictionReason::LanguageChanged)
                .await;
        }
        Ok(applied)
    }

    pub(crate) async fn lock_remote_goal_apply(
        &self,
        action_reference: uuid::Uuid,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = self
            .remote_goal_apply
            .gate_for(&action_reference.to_string())
            .await;
        #[cfg(test)]
        if let Some(arrival) = self
            .remote_goal_apply_arrivals
            .lock()
            .await
            .remove(&action_reference)
        {
            arrival.notify_one();
        }
        gate.lock_owned().await
    }

    #[cfg(test)]
    pub(crate) async fn observe_next_remote_goal_apply_gate_arrival(
        &self,
        action_reference: uuid::Uuid,
    ) -> Arc<Notify> {
        let arrival = Arc::new(Notify::new());
        self.remote_goal_apply_arrivals
            .lock()
            .await
            .insert(action_reference, arrival.clone());
        arrival
    }

    pub(crate) async fn lock_message_acceptance(
        &self,
        conversation_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.message_acceptance.lock(conversation_id).await
    }

    pub(crate) async fn lock_product_message_admission(
        &self,
        product_conversation_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.product_message_admission
            .lock(product_conversation_id)
            .await
    }

    pub(crate) async fn try_lock_message_acceptance(
        &self,
        conversation_id: &str,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.message_acceptance.try_lock(conversation_id).await
    }

    pub(crate) async fn try_lock_product_message_admission(
        &self,
        product_conversation_id: &str,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.product_message_admission
            .try_lock(product_conversation_id)
            .await
    }

    pub(crate) async fn lock_steering_projection(
        &self,
        conversation_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.steering_projection.lock(conversation_id).await
    }

    pub async fn send_event(
        self: &Arc<Self>,
        conversation_id: &str,
        event: Event,
    ) -> Result<(), String> {
        self.send_acknowledged_event(conversation_id, event)
            .await
            .map(|_| ())
    }

    /// Internal command only; no tool registration or HTTP route is installed.
    #[allow(dead_code)]
    async fn send_acknowledged_event(
        self: &Arc<Self>,
        conversation_id: &str,
        event: Event,
    ) -> Result<AcknowledgedEventOutcome, String> {
        let handle = self.get_or_create(conversation_id).await?;
        if matches!(event, Event::UserCancel { .. })
            && self
                .is_inline_coordinator_child(conversation_id)
                .await
                .map_err(|error| error.to_string())?
        {
            self.bash_handles
                .begin_unattached_controller_retirement(conversation_id)
                .await;
        }
        deposit_turn_trigger(&handle);
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let (retirement_tx, retirement_rx) = tokio::sync::oneshot::channel();
        handle
            .acknowledged_event_tx
            .send(AcknowledgedRuntimeRequest::Event(Box::new(
                AcknowledgedEventRequest {
                    event,
                    acknowledgement: ack_tx,
                    retirement: retirement_rx,
                },
            )))
            .await
            .map_err(|error| error.to_string())?;
        let outcome = ack_rx
            .await
            .map_err(|_| "runtime stopped before event settled".to_string())??;
        if outcome == AcknowledgedEventOutcome::StaleAuthority {
            let mut runtimes = self.runtimes.write().await;
            let mut reservations = self.evicted_broadcasters.write().await;
            if runtimes
                .get(conversation_id)
                .is_some_and(|current| Arc::ptr_eq(&current.identity, &handle.identity))
            {
                let stale = runtimes
                    .remove(conversation_id)
                    .expect("identity-guarded stale runtime exists");
                reservations.insert(conversation_id.to_string(), stale.broadcast_tx);
                let _ = retirement_tx.send(());
            }
        }
        Ok(outcome)
    }

    pub(crate) async fn wake_deferred_steering(
        self: &Arc<Self>,
        conversation_id: &str,
    ) -> Result<SteeringWakeOutcome, String> {
        let _acceptance_guard = self.lock_message_acceptance(conversation_id).await;
        if !self
            .db
            .has_steering_entries(conversation_id)
            .await
            .map_err(|error| error.to_string())?
        {
            return Ok(SteeringWakeOutcome::NothingToDrain);
        }

        let AcknowledgedEventOutcome::SteeringWake(outcome) = self
            .send_acknowledged_event(conversation_id, Event::SteeringQueueChanged)
            .await?
        else {
            return Err("steering wake received a non-steering acknowledgement".to_string());
        };
        if outcome == SteeringWakeOutcome::NothingToDrain {
            self.evict_runtime(conversation_id, EvictionReason::SteeringReconciliation)
                .await;
        }
        Ok(outcome)
    }

    pub(crate) async fn review_reserved_continuation_opening(
        self: &Arc<Self>,
        intent: phoenix_db::ContinuationDispatchIntent,
    ) -> Result<HandoffReviewResponse, String> {
        let _owner = self.acquire_local_authority_pass().map_err(|()| {
            "runtime admission closed after fatal local authority loss".to_string()
        })?;
        let persisted = self
            .db()
            .continuation_dispatch_intent(&intent.parent_conversation_id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or("reserved opening is no longer pending")?;
        if persisted.successor_conversation_id != intent.successor_conversation_id
            || persisted.message_id != intent.message_id
            || persisted.handoff != intent.handoff
            || persisted.opening_authority != intent.opening_authority
            || persisted.user_agent != intent.user_agent
        {
            return Err("reserved opening changed before capacity review".to_string());
        }
        let handle = self
            .get_or_create_continuation_maintenance(&intent.successor_conversation_id)
            .await?;
        let sender = handle
            .handoff_review_tx
            .as_ref()
            .ok_or("handoff review unavailable")?;
        let (response, receipt) = oneshot::channel();
        sender
            .send(HandoffReviewRequest {
                input: HandoffReviewInput::ReservedGeneratedOpening(intent),
                response,
            })
            .await
            .map_err(|_| "handoff review runtime stopped".to_string())?;
        receipt
            .await
            .map_err(|_| "handoff review runtime stopped".to_string())?
    }

    /// Evaluate a continuation with the current ordinary successor projection.
    ///
    /// # Errors
    /// Returns admission, preparation, provider or local persistence failures.
    pub async fn review_continuation_handoff(
        self: &Arc<Self>,
        id: &str,
        handoff: String,
        shorten: bool,
    ) -> Result<HandoffReviewResponse, String> {
        self.review_continuation_handoff_with_source(id, handoff, shorten, None, phoenix_core::domain::product_conversation::ContinuationOpeningAuthority::GeneratedPredecessorContext)
            .await
    }

    /// Evaluate a continuation with the current ordinary successor projection.
    ///
    /// # Errors
    /// Returns admission, preparation, provider or local persistence failures.
    pub async fn review_continuation_handoff_with_source(
        self: &Arc<Self>,
        id: &str,
        handoff: String,
        shorten: bool,
        source_candidate_id: Option<String>,
        opening_authority: phoenix_core::domain::product_conversation::ContinuationOpeningAuthority,
    ) -> Result<HandoffReviewResponse, String> {
        self.execute_handoff_review(id, handoff, shorten, source_candidate_id, opening_authority)
            .await
    }

    /// Evaluate a continuation with the current ordinary successor projection.
    ///
    /// # Errors
    /// Returns admission, preparation, provider or local persistence failures.
    pub async fn review_continuation_admission(
        self: &Arc<Self>,
        id: &str,
        handoff: String,
        opening_authority: phoenix_core::domain::product_conversation::ContinuationOpeningAuthority,
    ) -> Result<HandoffReviewResponse, String> {
        self.execute_handoff_review(id, handoff, false, None, opening_authority)
            .await
    }

    async fn execute_handoff_review(
        self: &Arc<Self>,
        id: &str,
        handoff: String,
        shorten: bool,
        source_candidate_id: Option<String>,
        opening_authority: phoenix_core::domain::product_conversation::ContinuationOpeningAuthority,
    ) -> Result<HandoffReviewResponse, String> {
        let conversation = self
            .db()
            .get_conversation(id)
            .await
            .map_err(|error| error.to_string())?;
        if conversation.continued_in_conv_id.is_some() {
            return Err(
                "A successor already exists; review its accepted opening instead".to_string(),
            );
        }
        let handle = self.get_or_create_continuation_maintenance(id).await?;
        let sender = handle
            .handoff_review_tx
            .as_ref()
            .ok_or("handoff review unavailable")?;
        let (response, receipt) = oneshot::channel();
        sender
            .send(HandoffReviewRequest {
                input: HandoffReviewInput::ProspectiveSuccessor {
                    handoff,
                    shorten,
                    source_candidate_id,
                    opening_authority,
                },
                response,
            })
            .await
            .map_err(|_| "handoff review runtime stopped".to_string())?;
        let result = receipt
            .await
            .map_err(|_| "handoff review runtime stopped".to_string())?;
        if matches!(conversation.state, ConvState::ContextExhausted { .. }) {
            self.evict_runtime(id, EvictionReason::RecoveryReconciliation)
                .await;
            let runtimes = self.runtimes.read().await;
            if !runtimes.contains_key(id) {
                self.evicted_broadcasters
                    .write()
                    .await
                    .entry(id.to_string())
                    .or_insert_with(|| handle.broadcast_tx.clone());
            }
        }
        result
    }

    pub async fn admit_continuation_retry(
        self: &Arc<Self>,
        conversation_id: &str,
        operation_id: String,
    ) -> Result<(), String> {
        let conversation = self
            .db()
            .get_conversation(conversation_id)
            .await
            .map_err(|error| error.to_string())?;
        if conversation.continued_in_conv_id.is_some() {
            return Err(
                "Cannot regenerate a handoff after a successor has been reserved".to_string(),
            );
        }
        let handle = self
            .get_or_create_continuation_maintenance(conversation_id)
            .await?;
        let initial_state = handle.state_rx.borrow().clone();
        if matches!(&initial_state, ConvState::RecoverableContinuationFailure { failure }
            if failure.error_kind == crate::db::ErrorKind::ContextCapacityConflict )
        {
            return Err("This capacity plan cannot fit unchanged. Review a revised handoff or explicitly change the model before replanning.".to_string());
        }
        let eligible = matches!(
            initial_state,
            ConvState::Idle | ConvState::ContextExhausted { .. }
        ) || matches!(
            &initial_state,
            ConvState::RecoverableContinuationFailure { failure }
                if failure.request.operation_id == operation_id
        );
        if !eligible {
            return Err(format!(
                "Cannot trigger continuation while conversation is {}",
                initial_state.variant_name()
            ));
        }
        deposit_turn_trigger(&handle);
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let (_retirement_tx, retirement_rx) = tokio::sync::oneshot::channel();
        handle
            .acknowledged_event_tx
            .send(AcknowledgedRuntimeRequest::Event(Box::new(
                AcknowledgedEventRequest {
                    event: Event::UserTriggerContinuation { operation_id },
                    acknowledgement: ack_tx,
                    retirement: retirement_rx,
                },
            )))
            .await
            .map_err(|error| format!("Failed to send continuation admission: {error}"))?;
        ack_rx
            .await
            .map_err(|_| "Continuation runtime stopped before admission settled".to_string())?
            .map(|_| ())
    }

    /// Queue a steering message to be delivered when the conversation next
    /// reaches `Idle`. Persists the entry to DB **before** sending to the
    /// executor channel, so the entry survives a crash between acceptance
    /// and executor processing.
    #[allow(clippy::too_many_lines)]
    pub async fn enqueue_steer_message(
        self: &Arc<Self>,
        conversation_id: &str,
        event: Event,
        request_fingerprint: &str,
    ) -> Result<(), SteeringAdmissionError> {
        self.enqueue_steer_message_with_authority(
            conversation_id,
            event,
            request_fingerprint,
            SteeringAppendAuthority::Ordinary,
        )
        .await
    }

    pub async fn enqueue_federated_steer_message(
        self: &Arc<Self>,
        conversation_id: &str,
        event: Event,
        request_fingerprint: &str,
        authority: &crate::db::FederationSendAuthority,
    ) -> Result<(), SteeringAdmissionError> {
        self.enqueue_steer_message_with_authority(
            conversation_id,
            event,
            request_fingerprint,
            SteeringAppendAuthority::Federation(authority),
        )
        .await
    }

    pub async fn enqueue_product_creation_steer_message(
        self: &Arc<Self>,
        delivery: &crate::db::ClaimedProductCreationJob,
        event: Event,
        request_fingerprint: &str,
    ) -> Result<(), SteeringAdmissionError> {
        let conversation_id = delivery
            .job
            .published_conversation_id
            .as_deref()
            .ok_or(SteeringAdmissionError::ProductCreationClaimLost)?;
        self.enqueue_steer_message_with_authority(
            conversation_id,
            event,
            request_fingerprint,
            SteeringAppendAuthority::ProductCreation(delivery),
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn enqueue_steer_message_with_authority(
        self: &Arc<Self>,
        conversation_id: &str,
        event: Event,
        request_fingerprint: &str,
        authority: SteeringAppendAuthority<'_>,
    ) -> Result<(), SteeringAdmissionError> {
        let Event::SteerMessage {
            ref text,
            ref origin,
            ref llm_text,
            ref images,
            ref files,
            ref message_id,
            ref user_agent,
            ref skill_invocation,
        } = event
        else {
            return Err(SteeringAdmissionError::Internal(
                "enqueue_steer_message expects Event::SteerMessage".into(),
            ));
        };

        #[cfg(test)]
        crate::opening_qualifier::before_reserved_message(&self.db, conversation_id, message_id)
            .await
            .map_err(SteeringAdmissionError::Internal)?;

        // Build SteerEntry and persist before touching the executor channel.
        let new_entry = crate::state_machine::event::SteerEntry {
            text: text.clone(),
            origin: origin.clone(),
            llm_text: llm_text.clone(),
            images: images.clone(),
            files: files.clone(),
            message_id: message_id.clone(),
            user_agent: user_agent.clone(),
            skill_invocation: skill_invocation.clone(),
        };
        let queue_position = loop {
            // Materialize before persistence so a newly-created executor loads
            // the old queue rather than the entry delivered below.
            let handle = self.get_or_create(conversation_id).await?;
            let steering_owner = self
                .fatal_local_authority_fence
                .try_acquire()
                .map_err(|()| {
                    "runtime admission closed after fatal local authority loss".to_string()
                })?;
            #[cfg(test)]
            if let Some(barrier) = self
                .steering_enqueue_handle_barriers
                .lock()
                .await
                .remove(conversation_id)
            {
                barrier.wait().await;
                barrier.wait().await;
            }
            let projection_guard = self.lock_steering_projection(conversation_id).await;
            let runtimes = self.runtimes.read().await;
            let handle_is_current = runtimes
                .get(conversation_id)
                .is_some_and(|current| Arc::ptr_eq(&current.identity, &handle.identity));
            if !handle_is_current {
                drop(runtimes);
                drop(projection_guard);
                drop(steering_owner);
                continue;
            }

            let append_result = match &authority {
                SteeringAppendAuthority::Ordinary => {
                    self.db()
                        .append_steering_entry(conversation_id, &new_entry, request_fingerprint)
                        .await
                }
                SteeringAppendAuthority::Federation(authority) => {
                    self.db()
                        .append_federated_steering_entry(
                            conversation_id,
                            &new_entry,
                            request_fingerprint,
                            authority,
                        )
                        .await
                }
                SteeringAppendAuthority::ProductCreation(delivery) => {
                    self.db()
                        .append_product_creation_steering_entry(
                            delivery,
                            &new_entry,
                            request_fingerprint,
                        )
                        .await
                }
            };
            let queue_position = append_result.map_err(|error| match error {
                crate::db::DbError::ProductCreationClaimLost => {
                    SteeringAdmissionError::ProductCreationClaimLost
                }
                crate::db::DbError::CloseAdmissionFenced(_) => {
                    SteeringAdmissionError::CloseAdmissionFenced
                }
                crate::db::DbError::ProductConversationUnavailable(_) => {
                    SteeringAdmissionError::HistoryUnavailable
                }
                crate::db::DbError::FederationSendAuthorityInactive => {
                    SteeringAdmissionError::FederationSendAuthorityInactive
                }
                crate::db::DbError::FederationSendIdentityConflict => {
                    SteeringAdmissionError::FederationSendIdentityConflict
                }
                crate::db::DbError::FederationSteeringDuplicate => {
                    SteeringAdmissionError::FederationSteeringDuplicate
                }
                crate::db::DbError::SteeringQueueFull => SteeringAdmissionError::QueueFull,
                error => SteeringAdmissionError::Internal(format!(
                    "Failed to persist steering queue before enqueue: {error}"
                )),
            })?;
            let _ = handle.broadcast_tx.send_live_projection(|sequence_id| {
                SseEvent::SteerMessageQueued {
                    sequence_id,
                    message: new_entry,
                    queue_position,
                }
            });
            drop(projection_guard);

            // Keep the current-runtime read guard through channel admission so
            // eviction cannot retire this handle between commit and delivery.
            deposit_turn_trigger(&handle);
            let send_result = handle.event_tx.send(event.clone()).await.map_err(|error| {
                SteeringAdmissionError::Internal(format!("Failed to send steer message: {error}"))
            });
            drop(runtimes);
            drop(steering_owner);
            if let Err(error) = send_result {
                let stale_broadcaster = handle.broadcast_tx.clone();
                tracing::warn!(
                    conversation_id,
                    message_id,
                    %error,
                    "Steering executor delivery failed after commit; reconstructing from database"
                );
                self.evict_runtime(conversation_id, EvictionReason::SteeringReconciliation)
                    .await;
                if let Err(reconstruction_error) = self.get_or_create(conversation_id).await {
                    tracing::warn!(
                        conversation_id,
                        message_id,
                        %reconstruction_error,
                        "Steering runtime reconstruction failed after durable admission; scheduling one bounded retry"
                    );
                    self.schedule_runtime_reconstruction_retry(
                        conversation_id.to_string(),
                        stale_broadcaster,
                    );
                }
            }
            break queue_position;
        };
        tracing::info!(
            conversation_id,
            message_id,
            queue_depth = queue_position + 1,
            "Persisted steering message before executor delivery"
        );

        Ok(())
    }

    fn schedule_runtime_reconstruction_retry(
        self: &Arc<Self>,
        conversation_id: String,
        stale_broadcaster: SseBroadcaster,
    ) -> tokio::task::JoinHandle<()> {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            if let Err(error) = manager.get_or_create(&conversation_id).await {
                let released = manager
                    .release_failed_reconstruction_broadcaster(&conversation_id, &stale_broadcaster)
                    .await;
                tracing::warn!(
                    conversation_id,
                    %error,
                    released_stale_broadcaster = released,
                    "Bounded runtime reconstruction retry failed"
                );
            }
        })
    }

    async fn release_failed_reconstruction_broadcaster(
        &self,
        conversation_id: &str,
        expected: &SseBroadcaster,
    ) -> bool {
        loop {
            let mut in_flight_result = {
                let creations = self.runtime_creations.lock().await;
                if let Some(slot) = creations.get(conversation_id) {
                    Some(slot.result_tx.subscribe())
                } else {
                    let runtimes = self.runtimes.read().await;
                    if runtimes.contains_key(conversation_id) {
                        return false;
                    }
                    let mut reservations = self.evicted_broadcasters.write().await;
                    let is_expected = reservations
                        .get(conversation_id)
                        .is_some_and(|current| current.same_channel(expected));
                    if is_expected {
                        reservations.remove(conversation_id);
                    }
                    return is_expected;
                }
            }
            .expect("in-flight result exists when runtime construction is active");

            let construction_succeeded = loop {
                if let Some(result) = in_flight_result.borrow().clone() {
                    break result.is_ok();
                }
                if in_flight_result.changed().await.is_err() {
                    break false;
                }
            };
            if construction_succeeded {
                return false;
            }
        }
    }

    /// Subscribe to conversation updates.
    #[cfg_attr(not(test), allow(dead_code))]
    pub async fn subscribe(
        self: &Arc<Self>,
        conversation_id: &str,
    ) -> Result<broadcast::Receiver<SseEvent>, String> {
        let handle = self.get_or_create(conversation_id).await?;
        Ok(handle.broadcast_tx.subscribe())
    }

    /// Peek at the runtime handle for a conversation without starting one.
    /// Returns `None` if no runtime is currently registered for `conversation_id`.
    ///
    pub async fn try_get_handle(&self, conversation_id: &str) -> Option<ConversationHandle> {
        let runtimes = self.runtimes.read().await;
        runtimes.get(conversation_id).map(|h| ConversationHandle {
            event_tx: h.event_tx.clone(),
            acknowledged_event_tx: h.acknowledged_event_tx.clone(),
            handoff_review_tx: h.handoff_review_tx.clone(),
            turn_trigger: h.turn_trigger.clone(),
            broadcast_tx: h.broadcast_tx.clone(),
            identity: h.identity.clone(),
            state_rx: h.state_rx.clone(),
            startup_llm_recovery_ack: Arc::clone(&h.startup_llm_recovery_ack),
        })
    }

    /// Subscribe to the authoritative in-memory state for one conversation.
    ///
    /// This is the non-HTTP completion boundary used by one-shot runtime drivers.
    /// It starts the same production runtime as [`RuntimeManager::send_event`]
    /// and observes the same state channel used by API routing decisions.
    pub(crate) async fn subscribe_state(
        self: &Arc<Self>,
        conversation_id: &str,
    ) -> Result<watch::Receiver<ConvState>, String> {
        Ok(self.get_or_create(conversation_id).await?.state_rx)
    }

    /// Return the authoritative `ConvState` for routing decisions.
    ///
    /// If a live runtime exists for `conv_id`, its in-memory executor state is
    /// returned — this is the **only** authority for transient in-flight states
    /// (`LlmRequesting`, `ToolExecuting`, etc.) that have not yet been persisted
    /// to the DB row.  Falls through to `None` when no handle is present;
    /// callers are expected to fall back to the DB row in that case.
    ///
    /// # Authority invariant
    ///
    /// HTTP handlers that make event-routing decisions (e.g. `UserMessage` vs.
    /// `SteerMessage`) **must** call this instead of reading `conversation.state`
    /// directly.  A persisted `Idle` row during restart auto-resume is correct
    /// (it is the safe rest-state before any transition is persisted) but
    /// misleading to a handler that consults only the DB.
    pub async fn effective_conversation_state(&self, conv_id: &str) -> Option<ConvState> {
        let runtimes = self.runtimes.read().await;
        runtimes.get(conv_id).map(|h| h.state_rx.borrow().clone())
    }

    /// Return the durable live-update channel for a conversation without starting its runtime.
    pub async fn conversation_broadcaster(&self, conversation_id: &str) -> SseBroadcaster {
        if let Some(handle) = self.try_get_handle(conversation_id).await {
            return handle.broadcast_tx;
        }
        let initial_last_seq = self
            .db
            .get_last_sequence_id(conversation_id)
            .await
            .unwrap_or(0);
        let candidate = SseBroadcaster::new(SSE_BROADCAST_CAPACITY, initial_last_seq)
            .with_fatal_local_authority_fence(Arc::clone(&self.fatal_local_authority_fence))
            .with_scanner_kick(self.coordinator_scanner.notifier());
        if self.fatal_local_authority_fence.is_closed() {
            candidate.close_publication();
        }
        // Keep the live-handle check and reservation insertion atomic with
        // runtime publication. Otherwise a caller can reserve a new orphan
        // channel in the narrow gap between handle publication and reservation
        // cleanup, stranding a cross-client event on the wrong broadcaster.
        let runtimes = self.runtimes.read().await;
        if let Some(handle) = runtimes.get(conversation_id) {
            return handle.broadcast_tx.clone();
        }
        let mut reservations = self.evicted_broadcasters.write().await;
        if self.fatal_local_authority_is_latched() {
            candidate.close_publication();
            return candidate;
        }
        reservations
            .entry(conversation_id.to_string())
            .or_insert(candidate)
            .clone()
    }

    async fn existing_conversation_broadcaster(
        &self,
        conversation_id: &str,
    ) -> Option<SseBroadcaster> {
        let runtimes = self.runtimes.read().await;
        if let Some(handle) = runtimes.get(conversation_id) {
            return Some(handle.broadcast_tx.clone());
        }
        self.evicted_broadcasters
            .read()
            .await
            .get(conversation_id)
            .cloned()
    }

    pub(crate) async fn publish_continuation_link(&self, predecessor_id: &str, successor_id: &str) {
        let Ok(mut admitted) = self.acquire_local_authority_pass() else {
            tracing::debug!(
                predecessor_id,
                successor_id,
                "continuation link live publication skipped after authority closed"
            );
            return;
        };
        let Some(broadcaster) = self.existing_conversation_broadcaster(predecessor_id).await else {
            return;
        };
        if broadcaster
            .admitted_publication(&mut admitted)
            .event(|sequence_id| SseEvent::ConversationUpdate {
                sequence_id,
                update: ConversationMetadataUpdate {
                    slug: None,
                    title: None,
                    cwd: None,
                    project_id: None,
                    project_name: None,
                    updated_at: None,
                    branch_name: None,
                    worktree_path: None,
                    conv_mode_label: None,
                    base_branch: None,
                    task_title: None,
                    work_scope_key: None,
                    model: None,
                    archived: None,
                    continued_in_conv_id: Some(successor_id.to_string()),
                },
            })
            .is_err()
        {
            tracing::debug!(
                predecessor_id,
                successor_id,
                "continuation link live publication was rejected"
            );
        }
    }

    pub fn subscribe_aggregate_events(&self) -> broadcast::Receiver<SseEvent> {
        self.aggregate_event_tx.subscribe()
    }

    /// Determine the resume state for a conversation.
    ///
    /// Delegates to `recovery::should_auto_continue` for the actual logic.
    /// See that module for comprehensive tests.
    ///
    /// Returns `(state, state_updated_at, needs_auto_continue)`. The
    /// `state_updated_at` is the row's value when the resumed state matches
    /// the persisted row, or `Utc::now()` when auto-continue synthesises a
    /// different state (whose entry time is resume-time). The executor uses
    /// it to seed `ConversationRuntime.state_updated_at` so the first
    /// post-resume `SseEvent::StateChange` carries the real entry time, not
    /// the runtime-construction time (specs/working-phase-visibility/
    /// REQ-WPV-001).
    async fn persisted_llm_auto_continue(
        &self,
        conversation_id: &str,
        state: &ConvState,
    ) -> Result<Option<bool>, String> {
        if matches!(state, ConvState::Idle) && self.has_queued_steering(conversation_id).await? {
            return Ok(Some(true));
        }
        if !matches!(state, ConvState::LlmRequesting { .. }) {
            return Ok(None);
        }
        if self.owed_baton_needs_auto_continue(conversation_id).await? {
            return Ok(Some(true));
        }
        self.has_persisted_llm_request_owner(conversation_id)
            .await
            .map(|owned| owned.then_some(false))
    }

    async fn preserved_restart_state(
        &self,
        conversation_id: &str,
        state: &ConvState,
        state_updated_at: DateTime<Utc>,
    ) -> Option<(ConvState, DateTime<Utc>, bool)> {
        if state.is_terminal() {
            return Some((state.clone(), state_updated_at, false));
        }
        let startup_obligated = self
            .startup_obligated_conversations
            .read()
            .await
            .contains(conversation_id);
        let preserved = match state {
            ConvState::ToolExecuting { .. } | ConvState::CancellingTool { .. } => startup_obligated,
            ConvState::Provisioning { .. }
            | ConvState::AwaitingContinuation { .. }
            | ConvState::RecoverableContinuationFailure { .. }
            | ConvState::AwaitingRecovery { .. }
            | ConvState::AwaitingTaskApproval { .. }
            | ConvState::AwaitingUserResponse { .. }
            | ConvState::SeededLlmRequesting { .. }
            | ConvState::ServerOverloadRetrying { .. } => true,
            ConvState::Error { error_kind, .. } => error_kind.is_user_resumable(),
            _ => false,
        };
        preserved.then(|| (state.clone(), state_updated_at, false))
    }

    async fn determine_resume_state(
        &self,
        conversation_id: &str,
    ) -> Result<(ConvState, DateTime<Utc>, bool), String> {
        // States that survive restart (preserved by reset_all_to_idle) must be
        // restored from the DB, not derived from message history. The recovery
        // heuristic only applies to transient states that were reset to Idle.
        let conv = self
            .db
            .get_conversation(conversation_id)
            .await
            .map_err(|e| e.to_string())?;

        let row_state_updated_at = conv.state_updated_at;
        if matches!(conv.state, ConvState::AwaitingUserResponse { .. })
            && self
                .db
                .has_interaction_response_execution_occurrence(conversation_id)
                .await
                .map_err(|error| error.to_string())?
            && !self
                .db
                .interaction_response_has_post_source_agent(conversation_id)
                .await
                .map_err(|error| error.to_string())?
        {
            return Ok((ConvState::LlmRequesting { attempt: 1 }, Utc::now(), true));
        }

        if let Some(auto_continue) = self
            .persisted_llm_auto_continue(conversation_id, &conv.state)
            .await?
        {
            return Ok((conv.state, row_state_updated_at, auto_continue));
        }

        if let Some(preserved) = self
            .preserved_restart_state(conversation_id, &conv.state, row_state_updated_at)
            .await
        {
            return Ok(preserved);
        }

        if self
            .execution_occurrence_recovery(conversation_id)
            .await?
            .is_some_and(|occurrence| occurrence.needs_resume())
        {
            return Ok((ConvState::LlmRequesting { attempt: 1 }, Utc::now(), true));
        }

        let messages = self
            .db
            .get_recovery_messages(conversation_id)
            .await
            .map_err(|e| e.to_string())?;

        let tail_status = self
            .db
            .get_recovery_tail_status(conversation_id)
            .await
            .map_err(|e| e.to_string())?;
        let decision = recovery::decide_recovery(&messages, &tail_status);
        if decision.needs_auto_continue
            && !self.owed_baton_needs_auto_continue(conversation_id).await?
            && !self
                .execution_occurrence_recovery(conversation_id)
                .await?
                .is_some_and(|occurrence| occurrence.needs_resume())
        {
            return Ok((conv.state, row_state_updated_at, false));
        }

        tracing::debug!(
            conv_id = %conversation_id,
            msg_count = messages.len(),
            reason = ?decision.reason,
            needs_auto_continue = decision.needs_auto_continue,
            "determine_resume_state"
        );

        if decision.needs_auto_continue {
            tracing::info!(
                conv_id = %conversation_id,
                "Detected interrupted conversation - will auto-continue"
            );
        }

        // When auto-continue synthesises a resume state that differs from the
        // persisted (restart-reset) row state, its entry time is *now* — the
        // synthesised phase is entered at resume, not whenever the row was
        // last written. Seeding the row's stamp would make the client's
        // elapsed counter (REQ-WPV-001) run from the prior state's time
        // (potentially hours, for a long-interrupted conversation). When the
        // decision leaves the state unchanged, the row stamp is the true
        // entry time.
        let resume_state_updated_at = if decision.state == conv.state {
            row_state_updated_at
        } else {
            Utc::now()
        };
        Ok((
            decision.state,
            resume_state_updated_at,
            decision.needs_auto_continue,
        ))
    }

    async fn load_active_direct_turn_terminal_obligation(
        &self,
        conversation_id: &str,
    ) -> Result<Option<phoenix_db::workflow::DirectTurnTerminalObligation>, String> {
        let obligation = self
            .db
            .workflow_repository()
            .load_active_terminal_obligation(&phoenix_workflow::ConversationAuthority(
                conversation_id.to_string(),
            ))
            .await
            .map_err(|error| error.to_string())?;
        if let Some(obligation) = &obligation {
            tracing::warn!(
                conv_id = %conversation_id,
                turn_id = obligation.turn_id.0,
                generation = obligation.expected_generation,
                "Recovering exact direct-turn terminal obligation"
            );
        }
        Ok(obligation)
    }

    async fn has_persisted_llm_request_owner(&self, conversation_id: &str) -> Result<bool, String> {
        let active_creation_job =
            self.db
                .get_conversation_creation_job_for_conversation(conversation_id)
                .await
                .map_err(|e| e.to_string())?
                .is_some_and(|job| {
                    matches!(
                    job.protocol.status,
                    phoenix_core::domain::creation_protocol::CreationStatus::Accepted
                        | phoenix_core::domain::creation_protocol::CreationStatus::Claimed(_)
                        | phoenix_core::domain::creation_protocol::CreationStatus::RetryScheduled {
                            ..
                        }
                )
                });
        if active_creation_job {
            return Ok(true);
        }

        if self
            .db
            .has_pending_approval_request(conversation_id)
            .await
            .map_err(|e| e.to_string())?
        {
            return Ok(true);
        }

        if self
            .db
            .has_committed_steering_turn(conversation_id)
            .await
            .map_err(|e| e.to_string())?
        {
            return Ok(true);
        }

        self.db
            .workflow_repository()
            .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
                conversation_id.to_string(),
            ))
            .await
            .map_err(|e| e.to_string())
            .map(|turn| {
                turn.is_some_and(|turn| {
                    matches!(
                        turn.materialization,
                        phoenix_workflow::Materialization::Materialized { .. }
                    )
                })
            })
    }

    pub(crate) async fn mutation_admission(
        &self,
        conversation_id: &str,
    ) -> Result<Arc<AsyncMutex<()>>, phoenix_db::DbError> {
        let conversation = self.db.get_conversation(conversation_id).await?;
        let key = match self.db.message_target_admission(conversation_id).await? {
            phoenix_db::MessageTargetAdmission::Aggregate(_) => {
                conversation.product_conversation_id.to_string()
            }
            phoenix_db::MessageTargetAdmission::StandaloneAvailable
            | phoenix_db::MessageTargetAdmission::StandaloneArchived => conversation_id.to_string(),
        };
        Ok(self.conversation_admission(&key).await)
    }

    pub(crate) async fn conversation_admission(
        &self,
        conversation_id: &str,
    ) -> Arc<AsyncMutex<()>> {
        let mut admissions = self.conversation_admissions.lock().await;
        if let Some(admission) = admissions
            .get(conversation_id)
            .and_then(std::sync::Weak::upgrade)
        {
            return admission;
        }
        let admission = Arc::new(AsyncMutex::new(()));
        admissions.insert(conversation_id.to_string(), Arc::downgrade(&admission));
        admissions.retain(|_, entry| entry.strong_count() > 0);
        admission
    }

    pub fn db(&self) -> &Database {
        &self.db
    }

    pub fn model_registry(&self) -> &ModelRegistry {
        &self.llm_registry
    }

    /// Get the LLM registry
    #[allow(dead_code)] // For future API use
    pub fn llm_registry(&self) -> &Arc<ModelRegistry> {
        &self.llm_registry
    }
}

/// Walk up the parent chain to find the root (top-level) conversation id.
///
/// For a root conversation the function returns immediately. For deeply nested
/// sub-agents it follows `parent_conversation_id` links until it reaches a
/// conversation with no parent, or until the 10-iteration guard fires on
/// corrupt data.
async fn find_root_conversation_id(db: &Database, conversation_id: &str) -> String {
    let mut current_id = conversation_id.to_string();
    for _ in 0..10 {
        match db.get_conversation(&current_id).await {
            Ok(conv) => match conv.parent_conversation_id {
                None => return current_id,
                Some(parent_id) => current_id = parent_id,
            },
            Err(_) => return current_id,
        }
    }
    current_id
}

fn persisted_overload_model(state: &ConvState) -> Option<&str> {
    match state {
        ConvState::ServerOverloadRetrying { retry }
        | ConvState::AwaitingRecovery {
            resume:
                phoenix_core::domain::sm_state::RecoveryResumeTarget::ServerOverloadRetry { retry },
            ..
        } => Some(retry.model_id.as_str()),
        _ => None,
    }
}

/// Convert a database `ConvMode` into a `ModeContext` for the system prompt.
pub(crate) fn conv_mode_to_context(mode: &ConvMode) -> ModeContext {
    match mode {
        ConvMode::Explore {
            next_taskmd_id_hint,
            ..
        } => ModeContext::Explore {
            next_taskmd_id_hint: next_taskmd_id_hint.as_ref().map(ToString::to_string),
        },
        ConvMode::Work {
            branch_name,
            base_branch,
            worktree_path,
            ..
        } => ModeContext::Work {
            branch_name: branch_name.to_string(),
            base_branch: base_branch.to_string(),
            worktree_path: worktree_path.to_string(),
        },
        ConvMode::AttachedWorkChild => ModeContext::AttachedWorkChild,
        ConvMode::DetachedProductCreation { .. } => ModeContext::Explore {
            next_taskmd_id_hint: None,
        },
        ConvMode::DetachedApprovedTask {
            base_branch,
            worktree_path,
            task_id,
            task_title,
        } => ModeContext::DetachedApprovedTask {
            base_branch: base_branch.to_string(),
            worktree_path: worktree_path.to_string(),
            task_id: task_id.to_string(),
            task_title: task_title.to_string(),
        },
        ConvMode::Branch {
            branch_name,
            base_branch,
            worktree_path,
        } => ModeContext::Branch {
            branch_name: branch_name.to_string(),
            base_branch: base_branch.to_string(),
            worktree_path: worktree_path.to_string(),
        },
        ConvMode::Direct => ModeContext::Direct,
    }
}

#[cfg(test)]
mod bash_lifecycle_bridge_tests {
    use super::{BashLifecycleBridgeAction, RuntimeManager};
    use crate::tools::{BashLifecycleEvent, BashLifecyclePhase, BashTerminalEffect};
    use phoenix_core::work_scope::{ResourceScopeKey, WorkScopeId};
    use phoenix_tools::bash::HandleId;

    #[test]
    fn coordinator_lifecycle_is_not_sent_to_work_scope_reconciliation() {
        for phase in [
            BashLifecyclePhase::Spawned,
            BashLifecyclePhase::KillPendingKernel,
            BashLifecyclePhase::Terminal,
        ] {
            assert_eq!(
                RuntimeManager::bash_lifecycle_bridge_action(&BashLifecycleEvent {
                    owner: ResourceScopeKey::Coordinator,
                    handle_id: None,
                    phase,
                    cause: None,
                    terminal_effect: None,
                }),
                BashLifecycleBridgeAction::Ignore
            );
        }
    }

    #[test]
    fn work_lifecycle_retains_broadcast_and_reconciliation() {
        let scope = ResourceScopeKey::Work(WorkScopeId::parse("scope").unwrap());
        assert_eq!(
            RuntimeManager::bash_lifecycle_bridge_action(&BashLifecycleEvent {
                owner: scope.clone(),
                handle_id: Some(HandleId::new("b-1")),
                phase: BashLifecyclePhase::Spawned,
                cause: None,
                terminal_effect: None,
            }),
            BashLifecycleBridgeAction::Broadcast
        );
        assert_eq!(
            RuntimeManager::bash_lifecycle_bridge_action(&BashLifecycleEvent {
                owner: scope.clone(),
                handle_id: Some(HandleId::new("b-1")),
                phase: BashLifecyclePhase::Terminal,
                terminal_effect: Some(BashTerminalEffect::InventoryAndBranchReconcile),
                cause: Some(phoenix_tools::bash::FinalCause::Exited { exit_code: Some(0) }),
            }),
            BashLifecycleBridgeAction::Reconcile
        );
        assert_eq!(
            RuntimeManager::bash_lifecycle_bridge_action(&BashLifecycleEvent {
                owner: scope.clone(),
                handle_id: Some(HandleId::new("b-1")),
                phase: BashLifecyclePhase::Terminal,
                terminal_effect: Some(BashTerminalEffect::InventoryOnly),
                cause: Some(phoenix_tools::bash::FinalCause::Killed {
                    exit_code: Some(137),
                    signal_number: Some(9),
                }),
            }),
            BashLifecycleBridgeAction::Broadcast
        );
    }
}

#[cfg(test)]
mod approved_objective_registry_tests {
    use super::approved_managed_registry;
    use crate::tools::{ToolContext, ToolOutput};
    use crate::work_scope::ResourceAuthority;
    use async_trait::async_trait;
    use phoenix_core::domain::db_schema::{ConvMode, NonEmptyString};
    use serde_json::{json, Value};
    use std::sync::Arc;

    struct WritingMarker(&'static str);

    fn approved_objective() -> phoenix_core::task_handoff::ApprovedTaskSnapshot {
        phoenix_core::task_handoff::ApprovedTaskSnapshot {
            task_id: "06009".to_string(),
            task_title: "Approved objective".to_string(),
            title: "Approved objective".to_string(),
            priority: crate::task_source::Priority::P1,
            plan: "Execute the approved objective".to_string(),
            task_file: "tasks/06009-p1-ready--approved-objective.md".to_string(),
            artifact_body: "# Approved objective\n".to_string(),
        }
    }

    #[async_trait]
    impl crate::tools::Tool for WritingMarker {
        fn foreground_execution(&self) -> crate::tools::ForegroundExecution {
            crate::tools::ForegroundExecution::Serial
        }

        fn name(&self) -> &'static str {
            self.0
        }

        fn description(&self) -> String {
            "marker".to_string()
        }

        fn input_schema(&self) -> Value {
            json!({"type": "object"})
        }

        async fn run(&self, _input: Value, _ctx: ToolContext) -> ToolOutput {
            ToolOutput::success("ok")
        }
    }

    #[test]
    fn detached_product_creation_with_approved_objective_rematerializes_as_work() {
        let mode = ConvMode::DetachedProductCreation {
            worktree_path: NonEmptyString::new("/tmp/product-worktree").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
        };
        let writing_tools = crate::tools::WritingConversationTools::new(
            Arc::new(WritingMarker("search_conversations")),
            Arc::new(WritingMarker("read_conversation")),
            Arc::new(WritingMarker("query_database")),
            Arc::new(WritingMarker("send_conversation_message")),
        )
        .unwrap();
        assert!(approved_managed_registry(
            &mode,
            ResourceAuthority::Work,
            Some(&approved_objective()),
            vec![],
            writing_tools,
        )
        .unwrap()
        .is_some());
    }

    #[test]
    fn detached_product_creation_restart_projects_work_filesystem_and_network_capability() {
        let mode = ConvMode::DetachedProductCreation {
            worktree_path: NonEmptyString::new("/tmp/product-worktree").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
        };
        let registry = approved_managed_registry(
            &mode,
            ResourceAuthority::Work,
            Some(&approved_objective()),
            vec![],
            crate::tools::WritingConversationTools::new(
                Arc::new(WritingMarker("search_conversations")),
                Arc::new(WritingMarker("read_conversation")),
                Arc::new(WritingMarker("query_database")),
                Arc::new(WritingMarker("send_conversation_message")),
            )
            .unwrap(),
        )
        .unwrap()
        .expect("approved persisted authority projects a Work registry");
        let names: std::collections::HashSet<_> = registry
            .definitions()
            .into_iter()
            .map(|definition| definition.name)
            .collect();
        assert!(names.contains("patch"));
        assert!(names.contains("bash"));
        assert!(!names.contains("sandboxed_bash"));
        assert!(names.contains("send_conversation_message"));
        assert_eq!(mode.worktree_path(), Some("/tmp/product-worktree"));
    }

    #[test]
    fn detached_product_creation_without_objective_remains_restricted() {
        let mode = ConvMode::DetachedProductCreation {
            worktree_path: NonEmptyString::new("/tmp/product-worktree").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
        };
        let writing_tools = crate::tools::WritingConversationTools::new(
            Arc::new(WritingMarker("search_conversations")),
            Arc::new(WritingMarker("read_conversation")),
            Arc::new(WritingMarker("query_database")),
            Arc::new(WritingMarker("send_conversation_message")),
        )
        .unwrap();

        assert!(approved_managed_registry(
            &mode,
            ResourceAuthority::Work,
            None,
            vec![],
            writing_tools,
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn detached_product_creation_requires_work_authority() {
        let mode = ConvMode::DetachedProductCreation {
            worktree_path: NonEmptyString::new("/tmp/product-worktree").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
        };
        let writing_tools = || {
            crate::tools::WritingConversationTools::new(
                Arc::new(WritingMarker("search_conversations")),
                Arc::new(WritingMarker("read_conversation")),
                Arc::new(WritingMarker("query_database")),
                Arc::new(WritingMarker("send_conversation_message")),
            )
            .unwrap()
        };
        assert!(approved_managed_registry(
            &mode,
            ResourceAuthority::Restricted,
            Some(&approved_objective()),
            vec![],
            writing_tools(),
        )
        .unwrap()
        .is_none());
    }
}

#[cfg(test)]
mod browser_scope_event_authority_tests {
    use super::*;

    #[tokio::test]
    async fn approved_explore_accepts_scope_event_but_restricted_explore_does_not() {
        let db = crate::db::Database::open_in_memory().await.expect("db");
        let restricted = db
            .create_conversation(
                "restricted-browser",
                "restricted",
                "/tmp",
                false,
                None,
                None,
            )
            .await
            .expect("restricted conversation");
        assert!(!accepts_browser_scope_event(&db, &restricted).await);

        let worktree = tempfile::TempDir::new().expect("worktree");
        let approved = db
            .create_conversation_with_project(
                "approved-browser",
                "approved",
                worktree.path().to_str().unwrap(),
                false,
                None,
                None,
                None,
                &crate::db::ConvMode::Explore {
                    worktree_path: Some(
                        phoenix_core::domain::db_schema::NonEmptyString::new(
                            worktree.path().to_str().unwrap(),
                        )
                        .unwrap(),
                    ),
                    next_taskmd_id_hint: None,
                },
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .expect("approved conversation");
        sqlx::query("UPDATE work_scopes SET authority_kind = 'work' WHERE id = ?1")
            .bind(approved.attached_work_scope_id.as_ref().unwrap().as_str())
            .execute(db.pool())
            .await
            .unwrap();
        assert!(accepts_browser_scope_event(&db, &approved).await);
    }
}

#[cfg(test)]
mod sub_agent_registry_resume_tests {
    use super::sub_agent_registry_for_authority;
    use crate::platform::PlatformCapability;
    use crate::tools::ExploreToolPolicy;
    use crate::work_scope::ResourceAuthority;

    fn registry_has(authority: ResourceAuthority, tool: &str) -> bool {
        sub_agent_registry_for_authority(
            authority,
            ExploreToolPolicy::from_platform(&PlatformCapability::None {
                details: "test".into(),
            }),
        )
        .definitions()
        .iter()
        .any(|definition| definition.name == tool)
    }

    #[test]
    fn restricted_subagent_resume_excludes_patch() {
        assert!(!registry_has(ResourceAuthority::Restricted, "patch"));
        assert!(registry_has(ResourceAuthority::Restricted, "submit_result"));
    }

    #[test]
    fn work_authority_subagent_resume_keeps_patch() {
        assert!(registry_has(ResourceAuthority::Work, "patch"));
    }
}

#[cfg(test)]
mod broadcaster_tests {
    use super::*;

    #[tokio::test]
    async fn queued_publication_retains_admission_but_future_publication_is_rejected() {
        let fence = FatalLocalAuthorityFence::new();
        let broadcaster =
            SseBroadcaster::new(16, 0).with_fatal_local_authority_fence(Arc::clone(&fence));
        let mut events = broadcaster.subscribe();
        let (reserved, reserved_seq) = broadcaster
            .persisted_message_reservation_authority()
            .await
            .reserve_next_after(0)
            .expect("reserve one seq");
        let queued_seq = broadcaster.next_seq();
        broadcaster
            .send_reserved_seq(reserved_seq, |sequence_id| SseEvent::Token {
                sequence_id,
                text: "reserved".to_string(),
                request_id: "reserved-request".to_string(),
            })
            .unwrap();
        broadcaster
            .send_with_ring(
                SseEvent::Token {
                    sequence_id: queued_seq,
                    text: "queued".to_string(),
                    request_id: "queued-request".to_string(),
                },
                queued_seq,
                RingOp::Append,
            )
            .unwrap();

        fence.close("test_authority_boundary");
        assert_eq!(fence.owner_count(), 1);
        drop(reserved);

        assert!(broadcaster
            .send_seq(|sequence_id| SseEvent::Token {
                sequence_id,
                text: "after-fatal".to_string(),
                request_id: "after-fatal-request".to_string(),
            })
            .is_err());
        assert!(matches!(
            events.try_recv(),
            Ok(SseEvent::Token { sequence_id, .. }) if sequence_id == reserved_seq
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(SseEvent::Token { sequence_id, .. }) if sequence_id == queued_seq
        ));
        assert_eq!(fence.owner_count(), 0);
    }

    #[test]
    fn fatal_authority_latch_rejects_broadcast_only_publication() {
        let fence = FatalLocalAuthorityFence::new();
        let broadcaster =
            SseBroadcaster::new(16, 7).with_fatal_local_authority_fence(Arc::clone(&fence));
        let mut events = broadcaster.subscribe();
        fence.close("test_authority_boundary");

        assert!(broadcaster
            .send_live_progress(|sequence_id| SseEvent::BashToolProgress {
                sequence_id,
                tool_use_id: "tool-1".to_string(),
                progress: BashToolProgress {
                    handle: "bash-handle".to_string(),
                    start_offset: 0,
                    end_offset: 0,
                    truncated_before: false,
                    lines: Vec::new(),
                    partial: None,
                },
            })
            .is_err());
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert_eq!(broadcaster.current_seq(), 7);
    }

    #[tokio::test]
    async fn fatal_authority_close_discards_queued_and_future_publication() {
        let broadcaster = SseBroadcaster::new(16, 0);
        let mut events = broadcaster.subscribe();
        let (reserved, _) = broadcaster
            .persisted_message_reservation_authority()
            .await
            .reserve_next_after(0)
            .expect("reserve one seq");
        broadcaster
            .send_seq(|sequence_id| SseEvent::Token {
                sequence_id,
                text: "queued".to_string(),
                request_id: "queued-request".to_string(),
            })
            .unwrap();

        broadcaster.close_publication();
        drop(reserved);

        assert!(broadcaster
            .send_seq(|sequence_id| SseEvent::Token {
                sequence_id,
                text: "after-fatal".to_string(),
                request_id: "after-fatal-request".to_string(),
            })
            .is_err());
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    /// Regression for task 02679: when a caller pre-allocates a message's
    /// `sequence_id` from the broadcaster *before* writing to the DB, the
    /// message's seq is strictly greater than any ephemeral event emitted
    /// earlier on the same broadcaster. A concurrent reader (the client's
    /// `applyIfNewer` guard) will accept the message rather than dropping
    /// it as stale.
    ///
    /// The failure shape this guards against:
    /// - pre-fix, `add_message` allocated its own seq via `SELECT MAX+1`.
    /// - After several ephemeral events (tokens advance `SseBroadcaster`'s
    ///   counter to N ≫ DB message count), an assistant message persists
    ///   with DB seq = (count+1) ≪ N.
    /// - `send_message` broadcasts it with that stale seq; the client's
    ///   `lastSequenceId ≥ N` causes `applyIfNewer` to drop it; the
    ///   assistant's response visibly disappears.
    ///
    /// See `specs/sse_wire/sse_wire.allium`, invariant `PersistBeforeBroadcast`.
    #[test]
    fn next_seq_after_ephemeral_events_exceeds_prior_events() {
        let b = SseBroadcaster::new(16, 0);

        // Simulate many ephemeral events (token stream, state changes)
        // each consuming one seq from the counter.
        let mut last_ephemeral = 0;
        for _ in 0..50 {
            last_ephemeral = b.next_seq();
        }

        // Pre-allocate a seq for a message that's about to be persisted.
        let message_seq = b.next_seq();

        // The message seq must be strictly greater than every ephemeral
        // event emitted before it. This is the structural property the
        // client's applyIfNewer guard relies on.
        assert!(
            message_seq > last_ephemeral,
            "pre-allocated message seq ({message_seq}) must exceed all prior \
             ephemeral seqs ({last_ephemeral})"
        );
        assert_eq!(message_seq, last_ephemeral + 1);
    }

    #[tokio::test]
    async fn reserved_message_range_queues_higher_sequence_broadcasts_until_released() {
        use tokio::sync::broadcast::error::TryRecvError;

        let b = SseBroadcaster::new(16, 0);
        let mut rx = b.subscribe();

        let (guard, reserved_seqs) = b
            .persisted_message_reservation_authority()
            .await
            .reserve_next_range(2)
            .expect("reserve two seqs");
        let first_seq = reserved_seqs[0];
        let second_seq = reserved_seqs[1];

        let _ = b.send_seq(|seq| token_event(seq, "queued"));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

        let _ = b.send_message(test_message(first_seq, "reserved-1"));
        let _ = b.send_message(test_message(second_seq, "reserved-2"));
        drop(guard);

        let first = rx.try_recv().expect("first reserved message");
        let second = rx.try_recv().expect("second reserved message");
        let queued = rx.try_recv().expect("queued higher-sequence event");

        assert!(matches!(
            first,
            SseEvent::Message { ref message, .. } if message.message_id == "reserved-1"
        ));
        assert!(matches!(
            second,
            SseEvent::Message { ref message, .. } if message.message_id == "reserved-2"
        ));
        assert!(matches!(
            queued,
            SseEvent::Token { sequence_id, ref text, .. } if sequence_id == second_seq + 1 && text == "queued"
        ));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    }

    #[tokio::test]
    async fn persisted_message_reservation_queues_concurrent_event_above_db_floor() {
        use tokio::sync::broadcast::error::TryRecvError;

        let b = SseBroadcaster::new(16, 7);
        let mut rx = b.subscribe();
        let (guard, message_seq) = b
            .persisted_message_reservation_authority()
            .await
            .reserve_next_after(42)
            .expect("reserve one seq above floor");
        let competing = {
            let b = b.clone();
            tokio::spawn(async move {
                b.persisted_message_reservation_authority()
                    .await
                    .reserve_next_after(42)
                    .expect("competing reservation progresses after release")
            })
        };
        tokio::task::yield_now().await;
        assert!(!competing.is_finished());

        let _ = b.send_seq(|seq| token_event(seq, "concurrent"));
        assert_eq!(message_seq, 43);
        assert_eq!(b.current_seq(), 44);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

        let _ = b.send_message(test_message(message_seq, "persisted"));
        drop(guard);
        let (competing_guard, competing_seq) = competing.await.expect("competing task completes");
        assert_eq!(competing_seq, 45);
        drop(competing_guard);

        assert!(matches!(
            rx.try_recv().expect("reserved message arrives first"),
            SseEvent::Message { ref message, .. }
                if message.message_id == "persisted" && message.sequence_id == 43
        ));
        assert!(matches!(
            rx.try_recv().expect("concurrent event follows message"),
            SseEvent::Token { sequence_id: 44, ref text, .. } if text == "concurrent"
        ));
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    }

    /// `observe_seq` is idempotent when the broadcaster's counter is
    /// already past the supplied seq — this is the normal path once
    /// `send_message` runs with a pre-allocated seq (broadcaster counter
    /// already = seq after `next_seq()`).
    #[test]
    fn observe_seq_is_idempotent_when_counter_already_past() {
        let b = SseBroadcaster::new(16, 0);
        let seq = b.next_seq();
        b.observe_seq(seq);
        assert_eq!(
            b.current_seq(),
            seq,
            "observe_seq must not bump the counter past seq when already at seq"
        );

        // A subsequent next_seq advances by exactly one.
        let next = b.next_seq();
        assert_eq!(next, seq + 1);
    }

    /// `observe_seq` still catches up when a DB-allocated message seq
    /// leapfrogs the broadcaster — the pre-fix path. Kept as a belt-and-
    /// braces check: non-broadcasting paths (sub-agent bootstrap, crash
    /// recovery) still use `add_message`, and the first `send_message` on
    /// a restarted conversation must fold their DB seqs back in.
    #[test]
    fn observe_seq_catches_up_when_db_seq_leapfrogs() {
        let b = SseBroadcaster::new(16, 0);
        // Simulate: two direct-DB writes (bootstrap + restart marker)
        // occurred before the broadcaster emitted anything; broadcaster
        // is at 0, DB MAX is 2.
        b.observe_seq(2);
        let next = b.next_seq();
        assert_eq!(next, 3, "broadcaster must allocate past the DB watermark");
    }

    // ── ReplayRing ──────────────────────────────────────────────────────

    /// Make a test `Token` event with the given seq. Token is the
    /// dominant ring entry in practice; using it keeps the byte-size
    /// estimate small and the assertions readable.
    fn token_event(seq: i64, text: &str) -> SseEvent {
        SseEvent::Token {
            sequence_id: seq,
            text: text.to_string(),
            request_id: "test-req".to_string(),
        }
    }

    /// Build a minimal `crate::db::Message` for ring tests. Persisted vs
    /// ephemeral selection happens at the broadcaster API layer, not via
    /// any field on the struct itself.
    fn test_message(seq: i64, message_id: &str) -> crate::db::Message {
        use crate::db::{MessageContent, MessageType};
        use chrono::Utc;
        crate::db::Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            message_id: message_id.to_string(),
            conversation_id: "test-conv".to_string(),
            sequence_id: seq,
            message_type: MessageType::Agent,
            content: MessageContent::agent(vec![phoenix_llm::ContentBlock::text("hi")]),
            display_data: None,
            usage_data: None,
            created_at: Utc::now(),
        }
    }

    /// Fresh broadcaster: ring is empty, anchor matches `initial_last_seq`,
    /// truncated is false.
    #[test]
    fn replay_ring_starts_empty_and_anchored_at_initial_seq() {
        let b = SseBroadcaster::new(16, 5);
        let (anchor, truncated, highest, events) = b.snapshot_pending();
        assert_eq!(anchor, 5, "anchor should match initial_last_seq");
        assert!(!truncated);
        assert_eq!(
            highest, 5,
            "empty ring reports highest_seq equal to the anchor"
        );
        assert!(events.is_empty());
        assert_eq!(b.replay_ring_bytes(), 0);
    }

    #[test]
    fn live_progress_broadcasts_without_consuming_replay_capacity() {
        use phoenix_core::domain::bash_progress::BashToolProgress;

        let b = SseBroadcaster::new(16, 0);
        let mut rx = b.subscribe();
        let _ = b.send_live_progress(|sequence_id| SseEvent::BashToolProgress {
            sequence_id,
            tool_use_id: "tool-1".to_string(),
            progress: BashToolProgress {
                handle: "b-1".to_string(),
                start_offset: 0,
                end_offset: 0,
                truncated_before: false,
                lines: Vec::new(),
                partial: None,
            },
        });
        assert!(matches!(
            rx.try_recv(),
            Ok(SseEvent::BashToolProgress { .. })
        ));
        drop(rx);

        for index in 0..(REPLAY_RING_CAPACITY + 9) {
            let _ = b.send_live_progress(|sequence_id| SseEvent::BashToolProgress {
                sequence_id,
                tool_use_id: "tool-1".to_string(),
                progress: BashToolProgress {
                    handle: "b-1".to_string(),
                    start_offset: index as u64,
                    end_offset: index as u64,
                    truncated_before: false,
                    lines: Vec::new(),
                    partial: None,
                },
            });
        }

        let _rx = b.subscribe();
        let _ = b.send_seq(|sequence_id| token_event(sequence_id, "lifecycle"));
        let (anchor, truncated, highest, events) = b.snapshot_pending();
        assert_eq!(anchor, 0);
        assert!(!truncated);
        assert_eq!(highest, 1);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], SseEvent::Token { text, .. } if text == "lifecycle"));
        assert_eq!(
            b.current_seq(),
            1,
            "replaceable progress must not create replay gaps"
        );
    }

    #[test]
    fn durable_live_projection_broadcasts_without_sequence_or_replay_entry() {
        let b = SseBroadcaster::new(16, 7);
        let mut rx = b.subscribe();
        let entry = crate::state_machine::event::SteerEntry {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            text: "queued".to_string(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            message_id: "steer-1".to_string(),
            user_agent: None,
            skill_invocation: None,
        };

        let _ = b.send_live_projection(|sequence_id| SseEvent::SteerMessageQueued {
            sequence_id,
            message: entry,
            queue_position: 0,
        });

        assert!(matches!(
            rx.try_recv(),
            Ok(SseEvent::SteerMessageQueued { sequence_id: 7, .. })
        ));
        let (anchor, truncated, highest, events) = b.snapshot_pending();
        assert_eq!((anchor, truncated, highest), (7, false, 7));
        assert!(events.is_empty());
        assert_eq!(
            b.current_seq(),
            7,
            "live projection must not create a replay gap"
        );
    }

    /// `send_seq` (ephemeral) appends the event to the ring.
    #[test]
    fn send_seq_appends_to_replay_ring() {
        let b = SseBroadcaster::new(16, 0);
        // A subscriber is required for the channel send to succeed; otherwise
        // `tx.send` would return SendError. The ring path runs first, so the
        // append happens even with no subscriber, but for parity with real
        // usage we attach one.
        let _rx = b.subscribe();

        let _ = b.send_seq(|seq| token_event(seq, "hello"));
        let _ = b.send_seq(|seq| token_event(seq, "world"));

        let (anchor, truncated, highest, events) = b.snapshot_pending();
        assert_eq!(anchor, 0, "no persisted Message yet; anchor stays at 0");
        assert!(!truncated);
        assert_eq!(
            highest, 2,
            "highest_seq tracks the last entry's seq when the ring is populated"
        );
        assert_eq!(events.len(), 2);
        assert!(b.replay_ring_bytes() > 0);

        // Replayed events carry their original seqs.
        match &events[0] {
            SseEvent::Token {
                sequence_id, text, ..
            } => {
                assert_eq!(*sequence_id, 1);
                assert_eq!(text, "hello");
            }
            other => panic!("expected Token, got {other:?}"),
        }
        match &events[1] {
            SseEvent::Token { sequence_id, .. } => assert_eq!(*sequence_id, 2),
            other => panic!("expected Token, got {other:?}"),
        }
    }

    /// `send_persisted_message` resets the ring: anchor advances, entries
    /// clear, truncated flag clears, byte counter resets.
    #[test]
    fn send_persisted_message_resets_ring_anchor() {
        let b = SseBroadcaster::new(16, 0);
        let _rx = b.subscribe();

        // Two ephemeral events sit in the ring.
        let _ = b.send_seq(|seq| token_event(seq, "a"));
        let _ = b.send_seq(|seq| token_event(seq, "b"));

        // Persisted message arrives.
        let msg = test_message(3, "msg-1");
        let _ = b.send_persisted_message(msg);

        let (anchor, truncated, highest, events) = b.snapshot_pending();
        assert_eq!(anchor, 3, "anchor advances to the persisted message's seq");
        assert!(!truncated);
        assert_eq!(
            highest, 3,
            "empty post-reset ring reports highest_seq = anchor"
        );
        assert!(events.is_empty(), "ring entries cleared on anchor reset");
        assert_eq!(b.replay_ring_bytes(), 0);
    }

    /// `send_ephemeral_message` appends a `Message` event to the ring
    /// without resetting the anchor — the eager-broadcast path.
    #[test]
    fn send_ephemeral_message_appends_without_reset() {
        let b = SseBroadcaster::new(16, 0);
        let _rx = b.subscribe();

        // First, a real anchor.
        let _ = b.send_persisted_message(test_message(1, "anchor"));
        // Then an ephemeral state_change.
        let _ = b.send_seq(|seq| SseEvent::Token {
            sequence_id: seq,
            text: "x".to_string(),
            request_id: "r".to_string(),
        });
        // Then the eager assistant message.
        let _ = b.send_ephemeral_message(test_message(3, "eager"));

        let (anchor, truncated, highest, events) = b.snapshot_pending();
        assert_eq!(anchor, 1, "eager message does not advance the anchor");
        assert!(!truncated);
        assert_eq!(highest, 3, "highest_seq covers the eager message at seq 3");
        assert_eq!(events.len(), 2, "token + eager message both in ring");
        match &events[1] {
            SseEvent::Message { message, .. } => assert_eq!(message.message_id, "eager"),
            other => panic!("expected Message, got {other:?}"),
        }
    }

    /// Overflow: appending past `REPLAY_RING_CAPACITY` triggers
    /// clear-and-truncate; subsequent appends are no-ops; snapshot returns
    /// `truncated=true` and empty events (force full resync, Q3 resolution).
    #[test]
    fn replay_ring_overflow_clears_and_truncates() {
        let b = SseBroadcaster::new(REPLAY_RING_CAPACITY * 2, 0);
        let _rx = b.subscribe();

        // Fill the ring exactly to capacity.
        for i in 0..REPLAY_RING_CAPACITY {
            let _ = b.send_seq(|seq| token_event(seq, &format!("t{i}")));
        }
        {
            let (_, truncated, _, events) = b.snapshot_pending();
            assert!(!truncated, "exactly-at-capacity is not yet truncated");
            assert_eq!(events.len(), REPLAY_RING_CAPACITY);
        }

        // One more pushes past the cap — clear and truncate.
        let _ = b.send_seq(|seq| token_event(seq, "overflow"));
        let (anchor, truncated, highest, events) = b.snapshot_pending();
        assert_eq!(anchor, 0, "anchor unchanged across overflow");
        assert!(truncated, "ring should be marked truncated");
        assert_eq!(
            highest, 0,
            "truncated ring falls back to anchor for highest_seq"
        );
        assert!(
            events.is_empty(),
            "snapshot returns empty events on truncation"
        );
        assert_eq!(b.replay_ring_bytes(), 0);

        // Further appends are no-ops within this anchor window.
        let _ = b.send_seq(|seq| token_event(seq, "after-truncate"));
        let (_, truncated2, _, events2) = b.snapshot_pending();
        assert!(truncated2);
        assert!(events2.is_empty());
    }

    #[test]
    fn snapshot_after_replays_only_entries_strictly_after_cursor() {
        let b = SseBroadcaster::new(16, 0);
        let _rx = b.subscribe();

        let _ = b.send_persisted_message(test_message(1, "anchor"));
        let _ = b.send_seq(|seq| token_event(seq, "a"));
        let _ = b.send_seq(|seq| token_event(seq, "b"));

        let (anchor, truncated, highest, events) = b
            .snapshot_pending_after(2)
            .expect("cursor should be replayable");
        assert_eq!(anchor, 1);
        assert!(!truncated);
        assert_eq!(highest, 3);
        assert_eq!(events.len(), 1);
        match &events[0] {
            SseEvent::Token {
                sequence_id, text, ..
            } => {
                assert_eq!(*sequence_id, 3);
                assert_eq!(text, "b");
            }
            other => panic!("expected Token, got {other:?}"),
        }
    }

    #[test]
    fn snapshot_after_rejects_unreplayable_cursors() {
        let b = SseBroadcaster::new(REPLAY_RING_CAPACITY * 2, 0);
        let _rx = b.subscribe();

        let _ = b.send_persisted_message(test_message(5, "anchor"));
        let _ = b.send_seq(|seq| token_event(seq, "a"));
        let _ = b.send_seq(|seq| token_event(seq, "b"));

        assert!(
            b.snapshot_pending_after(4).is_none(),
            "cursor older than the anchor must fall back to full init"
        );
        assert!(
            b.snapshot_pending_after(8).is_none(),
            "cursor ahead of the covered replay tip must fall back to full init"
        );

        for i in 0..=REPLAY_RING_CAPACITY {
            let _ = b.send_seq(|seq| token_event(seq, &format!("overflow-{i}")));
        }
        assert!(
            b.snapshot_pending_after(7).is_none(),
            "truncated ring cannot safely serve replay cursors"
        );
    }

    /// Persisted Message after truncation clears the truncated flag.
    #[test]
    fn persisted_message_clears_truncated_flag() {
        let b = SseBroadcaster::new(REPLAY_RING_CAPACITY * 2, 0);
        let _rx = b.subscribe();

        // Overflow.
        for i in 0..=REPLAY_RING_CAPACITY {
            let _ = b.send_seq(|seq| token_event(seq, &format!("t{i}")));
        }
        assert!(b.snapshot_pending().1, "should be truncated");

        // Persisted message resets.
        let next_seq = b.next_seq();
        let _ = b.send_persisted_message(test_message(next_seq, "msg"));

        let (anchor, truncated, _, events) = b.snapshot_pending();
        assert_eq!(anchor, next_seq);
        assert!(!truncated, "anchor reset clears truncated flag");
        assert!(events.is_empty());

        // Future appends accumulate normally.
        let _ = b.send_seq(|seq| token_event(seq, "post-reset"));
        let (_, _, _, events) = b.snapshot_pending();
        assert_eq!(events.len(), 1);
    }

    /// Ring entries appear in strictly increasing `sequence_id` order
    /// (preserved by FIFO append + anchor-reset clear).
    #[test]
    fn replay_ring_entries_in_seq_order() {
        let b = SseBroadcaster::new(64, 10);
        let _rx = b.subscribe();
        for i in 0..20 {
            let _ = b.send_seq(|seq| token_event(seq, &format!("t{i}")));
        }
        let (_, _, _, events) = b.snapshot_pending();
        let seqs: Vec<i64> = events
            .iter()
            .map(|e| match e {
                SseEvent::Token { sequence_id, .. } => *sequence_id,
                _ => unreachable!(),
            })
            .collect();
        for w in seqs.windows(2) {
            assert!(
                w[0] < w[1],
                "entries must be in strictly increasing seq order"
            );
        }
    }

    /// Snapshot returns entries sorted by `sequence_id` even when
    /// appends arrive out of seq order. Models the
    /// `next_seq` → build → ring-mutex race where two tasks allocate
    /// in one order and lock the ring in the opposite order.
    #[test]
    fn replay_ring_snapshot_sorts_out_of_order_appends() {
        let mut ring = ReplayRing::new();
        // Two tasks: A allocated seq 5 first, B allocated 6 second.
        // B raced ahead and appended first.
        ring.append(ReplayRingEntry {
            event: token_event(6, "b"),
            sequence_id: 6,
        });
        ring.append(ReplayRingEntry {
            event: token_event(5, "a"),
            sequence_id: 5,
        });

        let (_, _, _, events) = ring.snapshot();
        assert_eq!(events.len(), 2);
        let seqs: Vec<i64> = events
            .iter()
            .map(|e| {
                let SseEvent::Token { sequence_id, .. } = e else {
                    unreachable!()
                };
                *sequence_id
            })
            .collect();
        assert_eq!(
            seqs,
            vec![5, 6],
            "snapshot must sort entries by sequence_id"
        );
    }

    /// An append with `sequence_id <= anchor_seq` is dropped. Models the
    /// race where a persisted-Message broadcast advances the anchor
    /// between a sender's `next_seq` and the sender's ring-mutex acquire.
    #[test]
    fn replay_ring_append_below_anchor_dropped() {
        let mut ring = ReplayRing::new();
        ring.anchor_seq = 10;

        // Late append with seq <= anchor: dropped.
        ring.append(ReplayRingEntry {
            event: token_event(8, "stale"),
            sequence_id: 8,
        });
        ring.append(ReplayRingEntry {
            event: token_event(10, "boundary"),
            sequence_id: 10,
        });
        // Above anchor: accepted.
        ring.append(ReplayRingEntry {
            event: token_event(11, "fresh"),
            sequence_id: 11,
        });

        let (anchor, _, _, events) = ring.snapshot();
        assert_eq!(anchor, 10);
        assert_eq!(events.len(), 1, "only seq=11 should remain");
        let SseEvent::Token { sequence_id, .. } = &events[0] else {
            unreachable!()
        };
        assert_eq!(*sequence_id, 11);
    }

    /// Every ring entry has seq strictly greater than the ring's anchor.
    #[test]
    fn replay_ring_entries_above_anchor() {
        let b = SseBroadcaster::new(64, 0);
        let _rx = b.subscribe();

        let _ = b.send_persisted_message(test_message(5, "anchor"));
        for i in 0..5 {
            let _ = b.send_seq(|seq| token_event(seq, &format!("t{i}")));
        }

        let (anchor, _, _, events) = b.snapshot_pending();
        assert_eq!(anchor, 5);
        for e in events {
            let SseEvent::Token {
                sequence_id: seq, ..
            } = e
            else {
                unreachable!()
            };
            assert!(seq > anchor, "every entry's seq must exceed anchor");
        }
    }

    /// `snapshot_pending` reports a `highest_seq` that bounds every entry
    /// in the snapshot. Regression test for the race PR #76 review caught:
    /// reading `current_seq` separately would let a sender's mid-flight
    /// allocation produce a `last_sequence_id` that exceeds what the
    /// snapshot actually covers (or, conversely, leave a snapshot entry
    /// with seq above `last_sequence_id`, violating
    /// `sse_wire.allium` `StreamOpened`).
    #[test]
    fn snapshot_pending_highest_seq_bounds_entries() {
        let b = SseBroadcaster::new(64, 10);
        let _rx = b.subscribe();
        for i in 0..7 {
            let _ = b.send_seq(|seq| token_event(seq, &format!("t{i}")));
        }
        let (anchor, _, highest, events) = b.snapshot_pending();
        for e in &events {
            let SseEvent::Token {
                sequence_id: seq, ..
            } = e
            else {
                unreachable!()
            };
            assert!(*seq <= highest, "entry seq must not exceed highest_seq");
            assert!(*seq > anchor, "entry seq must exceed anchor");
        }
        assert_eq!(
            highest,
            anchor + i64::try_from(events.len()).expect("ring length fits i64"),
            "with seq 11..17 in the ring, highest is 17"
        );
    }
}

#[cfg(test)]
mod scope_liveness_tests {
    //! `scope_has_live_conversation[_excluding]` derives liveness from the
    //! DATABASE, not the live-runtime-handle set. Two properties matter:
    //!
    //! - A non-terminal, non-archived sibling that resolves to the scope
    //!   preserves it even when it has NO runtime handle (post-restart /
    //!   post-eviction). Counting only handles would let the cascade tear
    //!   down a worktree/branch and bash/tmux/browser still owned by a live
    //!   conversation — data loss.
    //! - An archived conversation is not a live owner even when its DB row
    //!   still reads non-terminal: archiving a Work/Branch chain archives
    //!   earlier members before the leaf's cleanup cascade runs; counting an
    //!   archived member as live would preserve the shared `ResourceScopeKey` and
    //!   leak its bash/tmux/browser/terminal resources.
    use super::*;
    use crate::platform::PlatformCapability;
    use crate::tools::mcp::McpClientManager;
    use phoenix_core::domain::close::CloseAttemptId;
    use phoenix_core::domain::db_schema::{ConvMode, NonEmptyString};
    use phoenix_core::domain::sm_state::ConvState;
    use phoenix_llm::ModelRegistry;

    fn work_mode(worktree_path: &str) -> ConvMode {
        ConvMode::Work {
            branch_name: NonEmptyString::new("task-branch").unwrap(),
            worktree_path: NonEmptyString::new(worktree_path).unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
            task_id: NonEmptyString::new("T1").unwrap(),
            task_title: NonEmptyString::new("title").unwrap(),
        }
    }

    /// Create a non-user-initiated conversation in Work mode on `worktree_path`
    /// and give it NO runtime handle — exactly the post-restart / post-eviction
    /// shape the regression guards against.
    async fn create_handleless_work_conv(
        mgr: &RuntimeManager,
        id: &str,
        worktree_path: &str,
        parent_id: Option<&str>,
    ) -> ResourceScopeKey {
        let conversation = mgr
            .db()
            .create_conversation_with_project(
                id,
                id,
                worktree_path,
                false,
                parent_id,
                None,
                None,
                &work_mode(worktree_path),
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .expect("create work conv");
        ResourceScopeKey::Work(
            conversation
                .attached_work_scope_id
                .expect("created conversation has work scope"),
        )
    }

    async fn conversation_scope(mgr: &RuntimeManager, id: &str) -> ResourceScopeKey {
        ResourceScopeKey::Work(
            mgr.db()
                .get_conversation(id)
                .await
                .expect("get conversation")
                .attached_work_scope_id
                .expect("conversation has work scope"),
        )
    }

    pub(super) async fn test_manager() -> RuntimeManager {
        test_manager_with_db(crate::db::Database::open_in_memory().await.expect("db"))
    }

    fn test_manager_with_db(db: crate::db::Database) -> RuntimeManager {
        RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::new_empty()),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        )
    }

    #[tokio::test]
    async fn live_materialized_handle_count_is_unavailable_under_contention() {
        let manager = test_manager().await;
        assert_eq!(manager.live_materialized_handle_count(), Some(0));
        let lock = manager.runtimes.write().await;
        assert_eq!(manager.live_materialized_handle_count(), None);
        drop(lock);
        assert_eq!(manager.live_materialized_handle_count(), Some(0));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn close_settlement_sends_live_runtime_cancel_without_terminalizing_its_turn() {
        use phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished;

        let manager = Arc::new(test_manager().await);
        let conversation_id = "live-close-settlement";
        let conversation = manager
            .db()
            .create_conversation(conversation_id, "live", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        sqlx::query(
            "INSERT INTO workflows (
                 workflow_id, profile_kind, profile_version, runtime_acceptance_enabled,
                 external_acceptance_enabled, version, generation, status,
                 snapshot_codec_family, snapshot_codec_version, snapshot_payload, created_at, updated_at
             ) VALUES (1, 'direct_turn', 1, 1, 0, 0, 0, 'Active', 'direct_turn', 1, X'00', 1, 1)",
        )
        .execute(manager.db().pool())
        .await
        .expect("insert workflow");
        sqlx::query(
            "INSERT INTO durable_turns (
                 turn_id, workflow_id, conversation_id, client_turn_key, prepared_fingerprint,
                 prepared_payload, disposition, generation, terminal_kind, terminal_reason,
                 owns_conversation, canonical_message_id
             ) VALUES (1, 1, ?1, 'turn-key', 'prepared', X'00', 'Runtime', 0, NULL, NULL, 1, NULL)",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .expect("insert active turn");
        let admission = manager
            .db()
            .begin_generic_close_settlement_classified(
                &conversation.product_conversation_id,
                &TranscriptConversationId::parse(conversation_id).unwrap(),
                &CloseAttemptId::parse("live-attempt").unwrap(),
            )
            .await
            .established()
            .expect("classified fixture transaction")
            .unwrap();
        let crate::db::GenericCloseAdmission::InsertedAwaitingStopWork(awaiting) = admission else {
            panic!("expected Initial to require Stop confirmation for the accepted turn");
        };
        let settlement = manager
            .db()
            .confirm_generic_close_stop_work_classified(
                &conversation.product_conversation_id,
                &TranscriptConversationId::parse(conversation_id).unwrap(),
                awaiting.attempt_id(),
            )
            .await
            .established()
            .expect("classified Stop confirmation")
            .unwrap();
        manager
            .inject_handle_for_test(conversation_id, ConvState::LlmRequesting { attempt: 1 })
            .await;
        let (acknowledge, _acknowledgements) = mpsc::channel(1);
        let (ordinary, mut events) = mpsc::channel(1);
        let (sender, _, mut stops) = cancellation_inbox::channel(ordinary, acknowledge);
        manager
            .runtimes
            .write()
            .await
            .get_mut(conversation_id)
            .unwrap()
            .event_tx = sender;
        let mut deliveries = HashMap::new();
        manager
            .settle_close_direct_turn_targets(&settlement, &mut deliveries)
            .await
            .unwrap();
        manager
            .settle_close_direct_turn_targets(&settlement, &mut deliveries)
            .await
            .unwrap();
        let cancellation_inbox::CancellationInput::DirectTurn(stop) = stops.try_recv().unwrap()
        else {
            panic!("Close must not send an unscoped cancellation");
        };
        assert_eq!(stop.scope.turn_id, phoenix_workflow::TurnAuthorityId(1));
        assert_eq!(stop.scope.generation, 0);
        let _ = stop
            .applied
            .send(cancellation_inbox::ScopedStopHandling::Refused);
        manager
            .settle_close_direct_turn_targets(&settlement, &mut deliveries)
            .await
            .unwrap();
        let cancellation_inbox::CancellationInput::DirectTurn(stale) = stops.try_recv().unwrap()
        else {
            panic!("expected exact re-offer");
        };
        let target = manager
            .db()
            .list_unsettled_close_direct_turn_settlement_targets("live-attempt")
            .await
            .unwrap()
            .pop()
            .unwrap();
        let duplicate = settlement.offer_turn(target.clone()).unwrap();
        let late = settlement.offer_turn(target.clone()).unwrap();
        assert!(
            stale
                .offer
                .claim(Arc::clone(&manager.fatal_local_authority_fence))
                .await
        );
        assert!(matches!(
            manager.db().claim_generic_close_turn_offer(duplicate).await,
            DurableFactEstablished(Ok(false)),
        ));
        assert!(matches!(
            manager
                .db()
                .reconcile_lost_generic_close_turn_offer(&settlement, &target)
                .await,
            DurableFactEstablished(Err(crate::db::DbError::CloseFoundationPrecondition(_))),
        ));
        assert!(matches!(
            manager
                .db()
                .fail_generic_close_settlement(&settlement, "stop before receiver")
                .await
                .unwrap(),
            crate::db::GenericCloseSettlementFailure::Classified,
        ));
        assert!(matches!(
            manager.db().claim_generic_close_turn_offer(late).await,
            DurableFactEstablished(Ok(false)),
        ));
        assert!(matches!(
            stops.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            events.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        let terminal_kind: Option<String> =
            sqlx::query_scalar("SELECT terminal_kind FROM durable_turns WHERE turn_id = 1")
                .fetch_one(manager.db().pool())
                .await
                .expect("read live turn");
        assert!(
            terminal_kind.is_none(),
            "Close must leave live runtime terminalization to its executor"
        );
    }

    #[tokio::test]
    async fn close_settlement_treats_evicted_actor_as_pending_until_cleanup() {
        let manager = test_manager().await;
        let conversation_id = "evicted-close-settlement";
        let creations = manager.runtime_creations.lock().await;
        let runtimes = manager.runtimes.read().await;
        assert!(matches!(
            manager.close_settlement_actor(conversation_id, &creations, &runtimes),
            CloseSettlementActor::Absent,
        ));
        manager
            .primary_actor_lifetimes
            .lock()
            .unwrap()
            .insert(conversation_id.into(), 1);
        assert!(matches!(
            manager.close_settlement_actor(conversation_id, &creations, &runtimes),
            CloseSettlementActor::Pending,
        ));
    }

    async fn prepare_clean_close_with_tmux(
        manager: &RuntimeManager,
        conversation_id: &str,
        attempt: &str,
    ) -> (
        tempfile::TempDir,
        CloseAttemptId,
        WorkScopeId,
        std::path::PathBuf,
        String,
    ) {
        let repository = tempfile::tempdir().unwrap();
        let output = phoenix_core::git::command()
            .args(["init", "--quiet"])
            .current_dir(repository.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        std::fs::write(repository.path().join("tracked"), "initial\n").unwrap();
        let git = |arguments: &[&str]| {
            let output = phoenix_core::git::command()
                .args(arguments)
                .current_dir(repository.path())
                .env("GIT_AUTHOR_NAME", "Close Test")
                .env("GIT_AUTHOR_EMAIL", "close@example.invalid")
                .env("GIT_COMMITTER_NAME", "Close Test")
                .env("GIT_COMMITTER_EMAIL", "close@example.invalid")
                .output()
                .unwrap();
            assert!(output.status.success(), "git {arguments:?}: {output:?}");
        };
        git(&["add", "tracked"]);
        git(&["commit", "--quiet", "-m", "initial"]);
        let worktree = repository.path().join("worktree");
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            &format!("test-{conversation_id}"),
            worktree.to_str().unwrap(),
        ]);
        let resource_scope =
            create_handleless_work_conv(manager, conversation_id, worktree.to_str().unwrap(), None)
                .await;
        let ResourceScopeKey::Work(scope) = resource_scope else {
            unreachable!()
        };
        let server = manager
            .tmux_registry()
            .ensure_live(
                &ResourceScopeKey::Work(scope.clone()),
                &worktree,
                None,
                None,
            )
            .await
            .unwrap();
        let socket = server.read().await.socket_path.clone();
        let token = server.read().await.server_token.clone();
        let conversation = manager
            .db()
            .get_conversation(conversation_id)
            .await
            .unwrap();
        sqlx::query("UPDATE conversations SET user_initiated = 1 WHERE id = ?1")
            .bind(conversation_id)
            .execute(manager.db().pool())
            .await
            .unwrap();
        let attempt_id = CloseAttemptId::parse(attempt).unwrap();
        manager
            .db()
            .begin_close_foundation(
                &conversation.product_conversation_id,
                &TranscriptConversationId::parse(conversation_id).unwrap(),
                attempt_id.as_str(),
            )
            .await
            .unwrap();
        manager
            .db()
            .confirm_close_stop_work(attempt_id.as_str())
            .await
            .unwrap();
        manager
            .db()
            .begin_close_active_work_settlement(attempt_id.as_str())
            .await
            .unwrap();
        manager
            .db()
            .advance_close_settlement_when_quiescent(attempt_id.as_str())
            .await
            .unwrap();
        let snapshot = manager
            .inspect_close_retirement_only(attempt_id.clone())
            .await
            .unwrap();
        manager
            .capture_close_retirement_inventory(attempt_id.clone(), snapshot)
            .await
            .unwrap();
        (repository, attempt_id, scope, socket, token)
    }

    async fn prepare_close_attempt_ready_for_completion(
        manager: &RuntimeManager,
        conversation_id: &str,
        attempt: &str,
    ) -> CloseAttemptId {
        let conversation = manager
            .db()
            .create_conversation(conversation_id, conversation_id, "/tmp", true, None, None)
            .await
            .expect("create conversation");
        prepare_existing_close_attempt_ready_for_completion(manager, &conversation, attempt).await
    }

    async fn prepare_existing_close_attempt_ready_for_completion(
        manager: &RuntimeManager,
        conversation: &crate::db::Conversation,
        attempt: &str,
    ) -> CloseAttemptId {
        let conversation_id = conversation.id.as_str();
        let attempt_id = CloseAttemptId::parse(attempt).unwrap();
        manager
            .db()
            .begin_close_foundation(
                &conversation.product_conversation_id,
                &TranscriptConversationId::parse(conversation_id).unwrap(),
                attempt_id.as_str(),
            )
            .await
            .expect("begin close");
        manager
            .db()
            .confirm_close_stop_work(attempt_id.as_str())
            .await
            .expect("confirm stop work");
        manager
            .db()
            .begin_close_active_work_settlement(attempt_id.as_str())
            .await
            .expect("begin settlement");
        manager
            .db()
            .advance_close_settlement_when_quiescent(attempt_id.as_str())
            .await
            .expect("advance settlement to retirement inspection");
        let snapshot = manager
            .inspect_close_retirement_only(attempt_id.clone())
            .await
            .expect("inspect retirement");
        manager
            .capture_close_retirement_inventory(attempt_id.clone(), snapshot)
            .await
            .expect("capture retirement inventory");
        attempt_id
    }

    #[tokio::test]
    async fn complete_close_retirement_and_publish_persists_archive_before_emitting_update() {
        use phoenix_core::domain::product_conversation::OrdinaryProductConversationLifecycle;

        let manager = Arc::new(test_manager().await);
        let conversation_id = "close-retirement-publish-success";
        let attempt_id = prepare_close_attempt_ready_for_completion(
            &manager,
            conversation_id,
            "close-retirement-publish-success-attempt",
        )
        .await;

        let broadcaster = manager.conversation_broadcaster(conversation_id).await;
        let mut receiver = broadcaster.subscribe();

        manager
            .retire_close_runtime_resources(attempt_id.clone())
            .await
            .expect("retire resources, complete Close, and publish");

        let persisted = manager
            .db()
            .get_conversation(conversation_id)
            .await
            .expect("reload conversation");
        assert!(
            persisted.archived,
            "conversation should be archived before SSE consumption"
        );

        let aggregate = manager
            .db()
            .get_ordinary_product_conversation(&persisted.product_conversation_id)
            .await
            .expect("read product conversation");
        assert_eq!(
            aggregate.product_conversation.ordinary_lifecycle(),
            Some(OrdinaryProductConversationLifecycle::History),
            "product conversation should already be in History before SSE consumption"
        );

        let mut published_history = false;
        while let Ok(event) = receiver.try_recv() {
            if matches!(
                event,
                SseEvent::ConversationUpdate {
                    update: ConversationMetadataUpdate {
                        archived: Some(true),
                        ..
                    },
                    ..
                }
            ) {
                published_history = true;
            }
        }
        assert!(
            published_history,
            "completion must publish the History transition"
        );
    }

    #[tokio::test]
    async fn complete_close_retirement_and_publish_notifies_subordinate_participant() {
        let manager = Arc::new(test_manager().await);
        let parent = manager
            .db()
            .create_conversation(
                "close-retirement-participant-parent",
                "close-retirement-participant-parent",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create parent");
        let subordinate_id = "close-retirement-participant-subordinate";
        manager
            .db()
            .create_subagent_conversation(
                subordinate_id,
                subordinate_id,
                "/tmp",
                &parent.id,
                "gpt-5.4",
                &ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                phoenix_core::llm_language::LlmLanguage::default(),
                parent.attached_work_scope_id.as_ref(),
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .expect("create subordinate participant");
        let attempt_id = prepare_existing_close_attempt_ready_for_completion(
            &manager,
            &parent,
            "close-retirement-participant-attempt",
        )
        .await;
        let broadcaster = manager.conversation_broadcaster(subordinate_id).await;
        let mut receiver = broadcaster.subscribe();

        manager
            .retire_close_runtime_resources(attempt_id)
            .await
            .expect("retire resources, complete Close, and publish");

        assert!(
            manager
                .db()
                .get_conversation(subordinate_id)
                .await
                .expect("reload subordinate")
                .archived
        );
        let mut published_history = false;
        while let Ok(event) = receiver.try_recv() {
            if matches!(
                event,
                SseEvent::ConversationUpdate {
                    update: ConversationMetadataUpdate {
                        archived: Some(true),
                        ..
                    },
                    ..
                }
            ) {
                published_history = true;
            }
        }
        assert!(
            published_history,
            "subordinate participant must be notified"
        );
    }

    #[tokio::test]
    async fn complete_close_retirement_and_publish_failure_emits_no_update() {
        use tokio::sync::broadcast::error::TryRecvError;

        let manager = test_manager().await;
        let conversation_id = "close-retirement-publish-failure";
        manager
            .db()
            .create_conversation(conversation_id, conversation_id, "/tmp", true, None, None)
            .await
            .expect("create conversation");
        let broadcaster = manager.conversation_broadcaster(conversation_id).await;
        let mut receiver = broadcaster.subscribe();
        let attempt_id = CloseAttemptId::parse("close-retirement-publish-failure-attempt").unwrap();

        let error = manager
            .complete_close_retirement_and_publish(&attempt_id)
            .await
            .expect_err("completion should fail before publication");
        assert!(!error.is_empty());
        assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));
    }

    /// The sealed server dies and a replacement with a new token starts at
    /// the same socket path.
    async fn replace_tmux_server(
        manager: &RuntimeManager,
        fake: &phoenix_tools::tmux::fake_backend::FakeTmuxBackend,
        scope: &WorkScopeId,
        socket: &std::path::Path,
        stale_token: &str,
    ) -> String {
        let scope = ResourceScopeKey::Work(scope.clone());
        manager.tmux_registry().reopen_after_repair(&scope).await;
        fake.kill_server(socket);
        let replacement = manager
            .tmux_registry()
            .ensure_live(&scope, std::path::Path::new("/"), None, None)
            .await
            .unwrap();
        let replacement_token = replacement.read().await.server_token.clone();
        assert_eq!(replacement.read().await.socket_path, socket);
        assert_ne!(replacement_token, stale_token);
        replacement_token
    }

    fn fake_tmux_registry(
        socket_dir: &std::path::Path,
        fake: &Arc<phoenix_tools::tmux::fake_backend::FakeTmuxBackend>,
    ) -> Arc<TmuxRegistry> {
        Arc::new(TmuxRegistry::with_backend(
            socket_dir.to_path_buf(),
            fake.clone(),
            None,
        ))
    }

    async fn assert_tmux_absence_proof(manager: &RuntimeManager, attempt_id: &CloseAttemptId) {
        let proof_kind: String = sqlx::query_scalar(
            "SELECT proof_kind FROM close_retirement_resources
             WHERE attempt_id = ?1 AND resource_kind = 'tmux_server'",
        )
        .bind(attempt_id.as_str())
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
        assert_eq!(proof_kind, "absence_adopted");
    }

    /// REQ-WL-002d: Close retirement of a sealed tmux identity whose server
    /// was replaced persists an absence proof and leaves the replacement
    /// registered and running.
    #[tokio::test]
    async fn live_tmux_replacement_persists_absence_proof_and_survives() {
        let socket_dir = tempfile::tempdir().unwrap();
        let fake = phoenix_tools::tmux::fake_backend::FakeTmuxBackend::new();
        let mut manager = test_manager().await;
        manager.tmux_registry = fake_tmux_registry(socket_dir.path(), &fake);
        // These fixtures test tmux identity, not the runner's process inventory.
        manager.clean_close_writer_fixture = true;
        let (_repository, attempt_id, scope, socket, stale_token) =
            prepare_clean_close_with_tmux(&manager, "live-tmux-close", "live-tmux-attempt").await;
        let replacement_token =
            replace_tmux_server(&manager, &fake, &scope, &socket, &stale_token).await;

        let manager = Arc::new(manager);
        manager
            .retire_close_runtime_resources(attempt_id.clone())
            .await
            .unwrap();

        assert_tmux_absence_proof(&manager, &attempt_id).await;
        assert_eq!(
            manager
                .tmux_registry()
                .get_existing(&ResourceScopeKey::Work(scope))
                .await
                .unwrap()
                .read()
                .await
                .server_token,
            replacement_token
        );
        let survivor = fake.server(&socket).unwrap();
        assert!(survivor.live);
        assert_eq!(survivor.token, Some(replacement_token));
        assert_eq!(fake.kill_server_count(&socket), 0);
    }

    /// REQ-WL-002d: this fresh-registry fixture exercises the no-live-lease path
    /// without restarting the runtime manager.
    #[tokio::test]
    async fn restarted_tmux_rehydration_persists_absence_proof_and_leaves_replacement_untouched() {
        use phoenix_core::domain::close::{AbsenceBasis, RetiredResourceKind, RetirementOutcome};

        let socket_dir = tempfile::tempdir().unwrap();
        let fake = phoenix_tools::tmux::fake_backend::FakeTmuxBackend::new();
        let mut manager = test_manager().await;
        manager.tmux_registry = fake_tmux_registry(socket_dir.path(), &fake);
        // These fixtures test tmux identity, not the runner's process inventory.
        manager.clean_close_writer_fixture = true;
        let (_repository, attempt_id, scope, socket, stale_token) =
            prepare_clean_close_with_tmux(&manager, "restart-tmux-close", "restart-tmux-attempt")
                .await;
        let replacement_token =
            replace_tmux_server(&manager, &fake, &scope, &socket, &stale_token).await;
        manager
            .close_retirement_leases
            .lock()
            .await
            .complete
            .retain(|(lease_attempt, _), _| lease_attempt != attempt_id.as_str());
        manager.tmux_registry = fake_tmux_registry(socket_dir.path(), &fake);

        let manager = Arc::new(manager);
        manager
            .retire_close_runtime_resources(attempt_id.clone())
            .await
            .unwrap();

        let evidence = manager
            .db()
            .list_close_retirement_evidence(attempt_id.as_str())
            .await
            .unwrap();
        let proof = evidence
            .iter()
            .find(|entry| entry.resource.kind() == RetiredResourceKind::TmuxServer)
            .expect("durable tmux evidence");
        assert_eq!(
            proof.outcome,
            RetirementOutcome::AbsenceAdopted {
                absence_basis: AbsenceBasis::VerifiedTmuxReplacement {
                    replacement_token: uuid::Uuid::parse_str(&replacement_token).unwrap(),
                },
            },
        );
        assert!(!manager
            .db()
            .close_retirement_resource_was_dispatched(
                &attempt_id,
                &scope,
                &proof.snapshot,
                &proof.resource,
            )
            .await
            .unwrap());
        let survivor = fake.server(&socket).unwrap();
        assert!(survivor.live, "replacement was retired");
        assert_eq!(survivor.token, Some(replacement_token));
        assert_eq!(fake.kill_server_count(&socket), 0);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn restarted_missing_tmux_requires_exact_prior_dispatch() {
        use phoenix_core::domain::close::{
            AbsenceBasis, LossItemIdentity, OpaqueIdentity, RetiredResourceIdentity,
            RetiredResourceKind, RetirementFailureReason, RetirementOutcome,
        };
        use phoenix_db::workflow::LocalAuthorityResult;
        use phoenix_db::{CloseRetirementBatchDispatch, RecordCloseRetirementDispatchRequest};

        for dispatched in [false, true] {
            let socket_dir = tempfile::tempdir().unwrap();
            let fake = phoenix_tools::tmux::fake_backend::FakeTmuxBackend::new();
            let mut manager = test_manager().await;
            manager.tmux_registry = fake_tmux_registry(socket_dir.path(), &fake);
            manager.clean_close_writer_fixture = true;
            let (_repository, attempt_id, scope, socket_path, server_token) =
                prepare_clean_close_with_tmux(
                    &manager,
                    "missing-tmux-close",
                    "missing-tmux-attempt",
                )
                .await;
            let snapshot = manager
                .db()
                .get_close_obligation(attempt_id.as_str())
                .await
                .unwrap()
                .snapshot()
                .unwrap()
                .clone();
            let identity = phoenix_tools::tmux::registry::TmuxServerInstanceIdentity {
                socket_path: socket_path.clone(),
                server_token,
            };
            let resource = RetiredResourceIdentity::parse(
                RetiredResourceKind::TmuxServer,
                LossItemIdentity::Opaque(
                    OpaqueIdentity::parse(identity.stable_identity()).unwrap(),
                ),
            )
            .unwrap();
            if dispatched {
                assert!(matches!(
                    manager
                        .db()
                        .claim_generic_close_process_dispatches(&[
                            RecordCloseRetirementDispatchRequest {
                                attempt_id: attempt_id.clone(),
                                scope: scope.clone(),
                                snapshot: snapshot.clone(),
                                resource: resource.clone(),
                            },
                        ])
                        .await,
                    LocalAuthorityResult::DurableFactEstablished(Ok(
                        CloseRetirementBatchDispatch::First(_)
                    ))
                ));
            }
            fake.kill_server(&socket_path);
            manager
                .close_retirement_leases
                .lock()
                .await
                .complete
                .clear();
            manager.tmux_registry = fake_tmux_registry(socket_dir.path(), &fake);
            let manager = Arc::new(manager);
            let result = manager
                .retire_close_runtime_resources(attempt_id.clone())
                .await;
            assert_eq!(result.is_ok(), dispatched, "{result:?}");
            if dispatched {
                let evidence = manager
                    .db()
                    .list_close_retirement_evidence(attempt_id.as_str())
                    .await
                    .unwrap();
                let proof = evidence
                    .iter()
                    .find(|entry| entry.resource == resource)
                    .unwrap();
                assert_eq!(proof.snapshot, snapshot);
                assert_eq!(
                    proof.outcome,
                    RetirementOutcome::AbsenceAdopted {
                        absence_basis: AbsenceBasis::SameAttemptPriorRetirement,
                    },
                );
            } else {
                let evidence = manager
                    .db()
                    .list_close_retirement_evidence(attempt_id.as_str())
                    .await
                    .unwrap();
                assert!(evidence.iter().all(|entry| entry.resource != resource
                    || !matches!(
                        entry.outcome,
                        RetirementOutcome::Retired | RetirementOutcome::AbsenceAdopted { .. }
                    )));
                let failures = manager
                    .db()
                    .list_close_cleanup_failures(attempt_id.as_str())
                    .await
                    .unwrap();
                assert_eq!(failures.len(), 1);
                assert_eq!(
                    failures[0].occurrence.reason,
                    RetirementFailureReason::IdentityNotProven
                );
                assert!(!manager
                    .db()
                    .close_retirement_resource_was_dispatched(
                        &attempt_id,
                        &scope,
                        &snapshot,
                        &resource
                    )
                    .await
                    .unwrap());
            }
            assert_eq!(fake.kill_server_count(&socket_path), 0);
        }
    }

    async fn prepare_generic_close_with_worktree(
        conversation_id: &str,
    ) -> (
        Arc<RuntimeManager>,
        tempfile::TempDir,
        CloseAttemptId,
        phoenix_core::domain::close::CloseAttemptScope,
        phoenix_core::domain::close::WorktreeIdentity,
    ) {
        use phoenix_core::domain::close::CapturedWorktreeIdentity;

        let mut manager = test_manager().await;
        manager.clean_close_writer_fixture = true;
        let manager = Arc::new(manager);
        let repository = tempfile::tempdir().unwrap();
        let git = |arguments: &[&str]| {
            let output = phoenix_core::git::command()
                .args(arguments)
                .current_dir(repository.path())
                .env("GIT_AUTHOR_NAME", "Close Test")
                .env("GIT_AUTHOR_EMAIL", "close@example.invalid")
                .env("GIT_COMMITTER_NAME", "Close Test")
                .env("GIT_COMMITTER_EMAIL", "close@example.invalid")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {arguments:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "--quiet"]);
        std::fs::write(repository.path().join("tracked"), "initial\n").unwrap();
        git(&["add", "tracked"]);
        git(&["commit", "--quiet", "-m", "initial"]);

        let checkout = repository.path().join("linked-worktree");
        git(&[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            checkout.to_str().unwrap(),
        ]);
        create_handleless_work_conv(&manager, conversation_id, checkout.to_str().unwrap(), None)
            .await;
        sqlx::query("UPDATE conversations SET user_initiated = 1 WHERE id = ?1")
            .bind(conversation_id)
            .execute(manager.db().pool())
            .await
            .unwrap();
        let conversation = manager
            .db()
            .get_conversation(conversation_id)
            .await
            .unwrap();
        let attempt_id = CloseAttemptId::parse(conversation_id).unwrap();
        manager
            .db()
            .begin_close_foundation(
                &conversation.product_conversation_id,
                &TranscriptConversationId::parse(conversation_id).unwrap(),
                attempt_id.as_str(),
            )
            .await
            .unwrap();
        manager
            .db()
            .confirm_close_stop_work(attempt_id.as_str())
            .await
            .unwrap();
        manager
            .db()
            .begin_close_active_work_settlement(attempt_id.as_str())
            .await
            .unwrap();
        manager
            .db()
            .advance_close_settlement_when_quiescent(attempt_id.as_str())
            .await
            .unwrap();
        manager
            .inspect_close_retirement_only(attempt_id.clone())
            .await
            .unwrap();
        let captured = manager
            .db()
            .list_close_attempt_scopes(attempt_id.as_str())
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        let CapturedWorktreeIdentity::Resolved(captured_worktree) =
            captured.captured_worktree.clone().unwrap()
        else {
            panic!("test worktree identity must be resolved");
        };

        (manager, repository, attempt_id, captured, captured_worktree)
    }

    #[tokio::test]
    async fn stranded_generic_dispatch_cannot_reenter_original_worktree() {
        use phoenix_core::domain::close::{
            CloseCompletionOutcome, LossItemIdentity, RetiredResourceKind, RetirementFailureReason,
            RetirementOutcome,
        };

        let (manager, _repository, attempt_id, captured, worktree) =
            prepare_generic_close_with_worktree("stranded-generic-worktree-dispatch").await;
        let obligation = manager
            .db()
            .get_close_obligation(attempt_id.as_str())
            .await
            .unwrap();
        let snapshot = obligation.snapshot().unwrap().clone();
        manager
            .capture_close_retirement_inventory(attempt_id.clone(), snapshot.clone())
            .await
            .unwrap();
        let target = manager
            .db()
            .list_close_expected_retirement_resources(attempt_id.as_str())
            .await
            .unwrap()
            .into_iter()
            .find(|target| target.resource.kind() == RetiredResourceKind::Worktree)
            .unwrap();
        assert_eq!(
            target.resource.identity(),
            &LossItemIdentity::Worktree(worktree.clone())
        );
        manager
            .db()
            .record_close_retirement_dispatch(crate::db::RecordCloseRetirementDispatchRequest {
                attempt_id: attempt_id.clone(),
                scope: captured.scope,
                snapshot,
                resource: target.resource.clone(),
            })
            .await
            .unwrap();
        let error = manager
            .retire_close_runtime_resources(attempt_id.clone())
            .await
            .unwrap_err();
        assert!(error.contains("refusing to replay the effect"));

        let obligation = manager
            .db()
            .get_close_obligation(attempt_id.as_str())
            .await
            .unwrap();
        assert_eq!(
            obligation.close_outcome(),
            Some(CloseCompletionOutcome::ArchivedCleanupAttention)
        );
        let evidence = manager
            .db()
            .list_close_retirement_evidence(attempt_id.as_str())
            .await
            .unwrap();
        assert!(evidence.iter().any(|item| {
            item.resource == target.resource
                && item.outcome
                    == RetirementOutcome::Residual {
                        residual_reason: RetirementFailureReason::ManualRepairRequired,
                    }
                && item
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains("refusing to replay"))
        }));
        let locator = worktree.locator().as_bytes();
        #[cfg(unix)]
        let checkout = {
            use std::os::unix::ffi::OsStrExt;
            std::path::Path::new(std::ffi::OsStr::from_bytes(locator))
        };
        #[cfg(not(unix))]
        let checkout = std::path::Path::new(std::str::from_utf8(locator).unwrap());
        assert!(checkout.join(".git").is_file());
        assert_eq!(
            std::fs::read(checkout.join("tracked")).unwrap(),
            b"initial\n"
        );
    }

    #[tokio::test]
    async fn initial_close_owner_survives_waiter_drop_before_admission() {
        use phoenix_core::domain::close::{CloseCompletionOutcome, TranscriptConversationId};

        let manager = Arc::new(test_manager().await);
        let id = "initial-close-detached-ingress";
        manager
            .db()
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        let target = manager
            .db()
            .get_conversation(id)
            .await
            .unwrap()
            .product_conversation_id;
        let latest = TranscriptConversationId::parse(id).unwrap();
        let attempt = CloseAttemptId::parse(id).unwrap();
        let gate = manager.close_retirement_execution.lock(id).await;
        let worker = manager
            .start_generic_close_ingress(
                attempt.clone(),
                target,
                latest,
                close_retirement::GenericCloseIngress::Initial,
            )
            .unwrap();
        drop(worker);
        assert!(matches!(
            manager.db().get_close_obligation(id).await,
            Err(crate::db::DbError::CloseFoundationNotFound(_))
        ));
        assert_eq!(manager.fatal_authority_owner_count(), 1);
        drop(gate);
        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            manager.fatal_local_authority_fence.wait_for_owners(),
        )
        .await
        .expect("the detached ingress owner must settle and release authority");
        let obligation = manager
            .db()
            .get_close_obligation(attempt.as_str())
            .await
            .unwrap();
        assert_eq!(
            obligation.close_outcome(),
            Some(CloseCompletionOutcome::Archived)
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn generic_settlement_failure_is_classified_or_fences_authority() {
        use crate::db::{CloseCleanupFailureAuthority, CloseCleanupResourceDisposition};
        use phoenix_core::domain::close::{
            CloseCompletionOutcome, ClosePhase, CloseRunRef, CloseRunStatus, RetiredResourceKind,
            RetirementFailureReason, TranscriptConversationId,
        };
        use phoenix_core::domain::product_conversation::OrdinaryProductConversationLifecycle;

        for (terminalization_available, work_mode) in [(true, false), (true, true), (false, true)] {
            let manager = Arc::new(test_manager().await);
            let id = "generic-settlement-write-failure";
            let db = manager.db().clone();
            let checkout = tempfile::tempdir().unwrap();
            let scope = if work_mode {
                let ResourceScopeKey::Work(scope) = create_handleless_work_conv(
                    &manager,
                    id,
                    checkout.path().to_str().unwrap(),
                    None,
                )
                .await
                else {
                    panic!("Work conversation must have a WorkScope");
                };
                sqlx::query("UPDATE conversations SET user_initiated = 1 WHERE id = ?1")
                    .bind(id)
                    .execute(db.pool())
                    .await
                    .unwrap();
                Some(scope)
            } else {
                db.create_conversation(id, id, "/tmp", true, None, None)
                    .await
                    .unwrap()
                    .attached_work_scope_id
            }
            .expect("ordinary Close fixture owns a WorkScope in both Explore and Work modes");
            let target = db
                .get_conversation(id)
                .await
                .unwrap()
                .product_conversation_id;
            let attempt = CloseAttemptId::parse(id).unwrap();
            let run = CloseRunRef::initial(attempt.clone());
            sqlx::query(
                "CREATE TRIGGER fail_settlement_handoff BEFORE UPDATE OF phase ON close_obligations
                 WHEN OLD.phase = 'settling_active_work' AND NEW.phase = 'awaiting_retirement_inspection'
                 BEGIN SELECT RAISE(ABORT, 'injected settlement handoff failure'); END",
            )
            .execute(db.pool())
            .await
            .unwrap();
            if !terminalization_available {
                sqlx::query(
                    "CREATE TRIGGER fail_settlement_terminalization BEFORE INSERT ON close_cleanup_failures
                     BEGIN SELECT RAISE(ABORT, 'injected terminalization failure'); END",
                )
                .execute(db.pool())
                .await
                .unwrap();
            }

            let result = manager
                .start_generic_close_ingress(
                    attempt.clone(),
                    target,
                    TranscriptConversationId::parse(id).unwrap(),
                    close_retirement::GenericCloseIngress::Initial,
                )
                .unwrap()
                .await
                .unwrap();
            assert!(
                matches!(result, Err(close_retirement::GenericCloseIngressError::Worker(detail))
                if detail.contains("injected settlement handoff failure")
                    && (terminalization_available || detail.contains("injected terminalization failure")))
            );
            let obligation = db.get_close_obligation(id).await.unwrap();
            assert!(!manager
                .waiting_generic_close_owners
                .lock()
                .await
                .contains_key(&attempt));
            if terminalization_available {
                assert!(!manager.fatal_local_authority_is_latched());
            } else {
                assert_eq!(obligation.phase(), ClosePhase::SettlingActiveWork);
                assert_eq!(
                    db.get_close_run(&run).await.unwrap().status,
                    CloseRunStatus::Running
                );
                assert_eq!(
                    manager.observed_local_authority_failure_boundary(),
                    Some("generic_close_settlement_unclassified")
                );
                assert!(manager
                    .start_generic_close_recheck(attempt.clone())
                    .is_err());
                sqlx::query("DROP TRIGGER fail_settlement_terminalization")
                    .execute(db.pool())
                    .await
                    .unwrap();
                assert_eq!(manager.fatal_authority_owner_count(), 0);
                drop(manager);
                let restarted = test_manager_with_db(db.clone());
                restarted.restore_close_admission_fences().await.unwrap();
                assert_eq!(
                    crate::runtime::close_authority::observe_running_close_runs(&db, || restarted
                        .kick_direct_turn_worker())
                    .await
                    .unwrap(),
                    1
                );
                assert!(!restarted.fatal_local_authority_is_latched());
                assert!(restarted
                    .waiting_generic_close_owners
                    .lock()
                    .await
                    .is_empty());
            }
            let obligation = db.get_close_obligation(id).await.unwrap();
            assert_eq!(
                obligation.close_outcome(),
                Some(CloseCompletionOutcome::CloseIncomplete)
            );
            assert_eq!(
                db.get_close_run(&run).await.unwrap().status,
                CloseRunStatus::Stopped
            );
            assert!(obligation.snapshot().is_none());
            let conversation = db.get_conversation(id).await.unwrap();
            assert!(!conversation.archived);
            let aggregate = db
                .get_ordinary_product_conversation(&conversation.product_conversation_id)
                .await
                .unwrap();
            assert_eq!(
                aggregate.product_conversation.ordinary_lifecycle(),
                Some(OrdinaryProductConversationLifecycle::Open)
            );
            let dispatches: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM close_retirement_resource_dispatches WHERE attempt_id = ?1",
            )
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(dispatches, 0);
            let failures = db.list_close_cleanup_failures(id).await.unwrap();
            let [failure] = failures.as_slice() else {
                panic!("expected exactly one failure, got {failures:?}");
            };
            assert_eq!(failure.run_ordinal, run.ordinal);
            assert_eq!(
                failure.occurrence.reason,
                RetirementFailureReason::Interrupted
            );
            let events: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM coordinator_watch_events WHERE event_id = ?1",
            )
            .bind(&failure.occurrence.failure_occurrence_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(events, 1);
            let CloseCleanupFailureAuthority::CapturedScope {
                scope: failed_scope,
                resource,
            } = &failure.occurrence.authority
            else {
                panic!("expected captured WorkScope authority");
            };
            assert_eq!(failed_scope, &scope);
            assert_eq!(resource.kind(), RetiredResourceKind::WorkScope);
            let [child] = failure.occurrence.remaining_resources.as_slice() else {
                panic!("expected the exact captured WorkScope child");
            };
            assert_eq!(child.scope, scope);
            assert_eq!(&child.resource, resource);
            assert_eq!(child.disposition, CloseCleanupResourceDisposition::Failed);
        }
    }

    #[tokio::test]
    async fn generic_close_worker_survives_waiter_drop_and_serializes_reinspection() {
        use phoenix_core::domain::close::{
            CloseCompletionOutcome, RetiredResourceKind, RetirementOutcome,
        };

        let (manager, repository, attempt_id, _, _) =
            prepare_generic_close_with_worktree("generic-close-worker-ownership").await;
        let (resume, paused) = tokio::sync::oneshot::channel();
        let (entered, wait_for_entry) = tokio::sync::oneshot::channel();
        let worker = manager
            .start_paused_generic_close_retirement(attempt_id.clone(), entered, paused)
            .unwrap();
        wait_for_entry.await.unwrap();
        drop(worker);
        assert!(manager
            .close_retirement_execution
            .try_lock(attempt_id.as_str())
            .await
            .is_none());
        let mut competing_inspection = Box::pin(manager.wait_for_close_owner(&attempt_id));
        assert!(futures::poll!(&mut competing_inspection).is_pending());
        resume.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(60), competing_inspection)
            .await
            .expect("the admitted worker must persist its outcome and release ownership");
        let obligation = manager
            .db()
            .get_close_obligation(attempt_id.as_str())
            .await
            .unwrap();
        assert_eq!(
            obligation.close_outcome(),
            Some(CloseCompletionOutcome::Archived)
        );
        let evidence = manager
            .db()
            .list_close_retirement_evidence(attempt_id.as_str())
            .await
            .unwrap();
        assert!(evidence.iter().any(|entry| {
            entry.resource.kind() == RetiredResourceKind::Worktree
                && entry.outcome == RetirementOutcome::Retired
        }));
        assert!(!repository.path().join("linked-worktree").exists());
    }

    #[tokio::test]
    async fn failed_pre_runtime_worktree_reinspection_persists_typed_residual() {
        use phoenix_core::domain::close::{
            CloseCompletionOutcome, ClosePhase, CloseRunRef, RetiredResourceKind,
            RetirementFailureReason, RetirementOutcome,
        };

        let (manager, repository, attempt_id, captured, captured_worktree) =
            prepare_generic_close_with_worktree("failed-close-reinspection").await;
        std::fs::remove_dir_all(repository.path().join(".git")).unwrap();
        let error = manager
            .retire_close_runtime_resources(attempt_id.clone())
            .await
            .unwrap_err();
        assert!(error.contains("worktree cannot be reinspected before live resource retirement"));

        let obligation = manager
            .db()
            .get_close_obligation(attempt_id.as_str())
            .await
            .unwrap();
        assert_eq!(obligation.phase(), ClosePhase::Completed);
        assert_eq!(
            obligation.close_outcome(),
            Some(CloseCompletionOutcome::CloseIncomplete)
        );
        let failure_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM close_cleanup_failures WHERE attempt_id = ?1")
                .bind(attempt_id.as_str())
                .fetch_one(manager.db().pool())
                .await
                .unwrap();
        assert_eq!(failure_count, 1);
        let mandatory_event_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM coordinator_watch_events
             WHERE mandatory_failure_occurrence_id = ?1",
        )
        .bind(CloseRunRef::initial(attempt_id.clone()).failure_occurrence_id())
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
        assert_eq!(mandatory_event_count, 1);
        let evidence = manager
            .db()
            .list_close_retirement_evidence(attempt_id.as_str())
            .await
            .unwrap();
        assert_eq!(evidence.len(), 1);
        let residual = &evidence[0];
        assert_eq!(residual.scope, captured.scope);
        assert_eq!(residual.resource.kind(), RetiredResourceKind::Worktree);
        assert_eq!(
            residual.resource.identity(),
            &phoenix_core::domain::close::LossItemIdentity::Worktree(captured_worktree)
        );
        assert_eq!(
            residual.outcome,
            RetirementOutcome::Residual {
                residual_reason: RetirementFailureReason::IdentityNotProven,
            }
        );
        assert!(residual
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("worktree cannot be reinspected")));
    }

    #[tokio::test]
    async fn startup_obligation_recovery_leaves_unrelated_missing_worktree_alone() {
        let mgr = Arc::new(test_manager().await);
        mgr.start_sub_agent_handler().await;
        let root = tempfile::tempdir().unwrap();
        let worktree_path = root.path().join("missing-worktree");
        let conversation_id = "missing-top-level-worktree";
        create_handleless_work_conv(&mgr, conversation_id, worktree_path.to_str().unwrap(), None)
            .await;
        assert!(mgr
            .db()
            .list_startup_parent_actions()
            .await
            .unwrap()
            .is_empty());

        mgr.reconcile_startup_obligated_parents().await.unwrap();

        assert!(!matches!(
            mgr.db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            ConvState::Terminal
        ));
    }

    fn stale_creation_event() -> Event {
        Event::CreationProvisioned {
            job_id: "missing-current-claim".to_string(),
            claim: phoenix_core::domain::creation_protocol::CreationClaim {
                worker_id: phoenix_core::domain::creation_protocol::CreationWorkerId(
                    "stale".into(),
                ),
                generation: 1,
                token: phoenix_core::domain::creation_protocol::CreationClaimToken("stale".into()),
                lease_until: u64::MAX,
            },
            initial_message: crate::state_machine::event::SteerEntry {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                text: "must not persist".to_string(),
                llm_text: None,
                images: Vec::new(),
                files: Vec::new(),
                message_id: "stale-message".to_string(),
                user_agent: None,
                skill_invocation: None,
            },
        }
    }

    #[tokio::test]
    async fn stale_creation_ack_evicts_runtime_before_authoritative_reload() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "stale-creation-runtime";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .unwrap();
        let provisioning = ConvState::Provisioning {
            job_id: "missing-current-claim".to_string(),
            phase: crate::db::ConversationCreationPhase::Provisioning,
        };
        manager
            .db()
            .update_conversation_state(conversation_id, &provisioning)
            .await
            .unwrap();
        let stale_handle = manager.get_or_create(conversation_id).await.unwrap();
        let stale_broadcaster = stale_handle.broadcast_tx.clone();
        let stream_incarnation = stale_broadcaster.stream_incarnation().to_string();
        let stale_cursor = stale_broadcaster.current_seq();
        let mut existing_sse = stale_broadcaster.subscribe();
        let mut stale_state = stale_handle.state_rx.clone();
        let stale_identity = Arc::clone(&stale_handle.identity);
        manager
            .send_event(conversation_id, stale_creation_event())
            .await
            .unwrap();

        assert!(manager.runtimes.read().await.get(conversation_id).is_none());
        let reserved = manager
            .evicted_broadcasters
            .read()
            .await
            .get(conversation_id)
            .cloned()
            .expect("stale eviction preserves broadcaster");
        assert_eq!(reserved.stream_incarnation(), stream_incarnation);
        assert_eq!(reserved.current_seq(), stale_cursor);
        assert!(matches!(
            existing_sse.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert_eq!(reserved.receiver_count(), 1);
        assert!(manager
            .db()
            .get_messages(conversation_id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(*stale_state.borrow(), provisioning);
        assert!(stale_state.changed().await.is_err());

        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::Idle)
            .await
            .unwrap();
        let authoritative = manager.get_or_create(conversation_id).await.unwrap();
        assert_eq!(*authoritative.state_rx.borrow(), ConvState::Idle);
        assert!(!Arc::ptr_eq(&stale_identity, &authoritative.identity));
        assert_eq!(
            authoritative.broadcast_tx.stream_incarnation(),
            stream_incarnation
        );
        assert_eq!(authoritative.broadcast_tx.current_seq(), stale_cursor);
        assert_eq!(authoritative.broadcast_tx.receiver_count(), 1);
        authoritative
            .broadcast_tx
            .send_seq(|sequence_id| SseEvent::StateChange {
                sequence_id,
                presentation_mode: ConvState::Idle.presentation_mode().to_string(),
                state: ConvState::Idle,
                state_updated_at: Utc::now(),
            })
            .unwrap();
        assert!(matches!(
            existing_sse.recv().await.unwrap(),
            SseEvent::StateChange {
                state: ConvState::Idle,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn startup_reconcile_replacement_is_drained_before_phase_completion() {
        let manager = Arc::new(test_manager().await);
        let parent_id = "startup-fixed-point-parent";
        manager
            .db()
            .create_conversation(parent_id, "parent", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .create_conversation(
                "startup-fixed-point-child",
                "child",
                "/tmp",
                false,
                Some(parent_id),
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(parent_id, &ConvState::LlmRequesting { attempt: 1 })
            .await
            .unwrap();
        manager
            .db()
            .establish_parent_reconcile_action(parent_id)
            .await
            .unwrap();
        let initial = manager.db().list_startup_parent_actions().await.unwrap();
        assert_eq!(initial.len(), 1);
        assert_eq!(
            initial[0].action,
            phoenix_db::StartupParentAction::Reconcile
        );

        manager.reconcile_startup_obligated_parents().await.unwrap();

        assert!(
            manager
                .db()
                .list_startup_parent_actions()
                .await
                .unwrap()
                .is_empty(),
            "replacement Resume must be consumed in the same startup phase"
        );
        assert!(
            manager.try_get_handle(parent_id).await.is_some(),
            "ownerless parent must be materialized before startup completes"
        );
    }

    #[tokio::test]
    async fn durable_parent_resume_is_discovered_without_process_marker() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "durable-parent-resume";
        manager
            .db()
            .create_conversation(conversation_id, "resume", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::LlmRequesting { attempt: 1 })
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO startup_parent_actions
                 (conversation_id, action, transcript_generation, created_at)
             SELECT ?1, 'Resume', transcript_generation, ?2
             FROM conversations WHERE id = ?1",
        )
        .bind(conversation_id)
        .bind(Utc::now().to_rfc3339())
        .execute(manager.db().pool())
        .await
        .unwrap();
        assert!(manager
            .startup_obligated_conversations
            .read()
            .await
            .is_empty());

        manager.reconcile_startup_obligated_parents().await.unwrap();
        assert!(manager.try_get_handle(conversation_id).await.is_some());
        assert!(
            manager
                .db()
                .list_startup_parent_actions()
                .await
                .unwrap()
                .is_empty(),
            "startup Resume is consumed after materializing its runtime"
        );
    }

    #[tokio::test]
    async fn spawned_runtime_fatal_authority_loss_reaches_process_fail_stop() {
        let manager = test_manager().await;
        let mut fatal = manager.fatal_local_authority_receiver();

        manager.propagate_fatal_runtime_exit(
            executor::RuntimeExitDisposition::Interrupted,
            "spawned conversation runtime",
        );
        assert_eq!(*fatal.borrow(), None);

        manager.propagate_fatal_runtime_exit(
            executor::RuntimeExitDisposition::FatalLocalAuthorityLoss,
            "spawned conversation runtime",
        );
        fatal.changed().await.unwrap();
        assert_eq!(*fatal.borrow(), Some("spawned conversation runtime"));
    }

    #[tokio::test]
    async fn primary_runtime_fatal_exit_signals_before_exit_cleanup() {
        let manager = Arc::new(test_manager().await);
        let conversation = manager
            .db()
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .runtime_exit_barriers
            .lock()
            .await
            .insert(conversation.id.clone(), Arc::clone(&barrier));
        let mut fatal = manager.fatal_local_authority_receiver();
        let exit = {
            let manager = Arc::clone(&manager);
            let conversation = conversation.clone();
            tokio::spawn(async move {
                manager
                    .handle_primary_runtime_exit(
                        &conversation,
                        executor::RuntimeExitDisposition::FatalLocalAuthorityLoss,
                    )
                    .await;
            })
        };

        fatal.changed().await.unwrap();
        assert_eq!(*fatal.borrow(), Some("primary conversation runtime"));
        assert!(!exit.is_finished());
        barrier.wait().await;
        exit.await.unwrap();
    }

    #[tokio::test]
    async fn fatal_signal_is_immediate_while_existing_owners_drain() {
        let fence = FatalLocalAuthorityFence::new();
        let owner = fence.try_acquire().expect("owner admitted before close");
        let mut fatal = fence.subscribe();

        fence.close("test_authority_boundary");

        assert_eq!(*fatal.borrow_and_update(), Some("test_authority_boundary"));
        assert_eq!(fence.owners_at_first_close(), Some(1));
        assert!(fence.try_acquire().is_err());
        drop(owner);
        fence.wait_for_owners().await;
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_fatal_close_keeps_first_boundary_and_deadline() {
        let fence = FatalLocalAuthorityFence::new();
        let mut fatal = fence.subscribe();

        fence.close("first_boundary");
        let first_deadline = fence
            .fatal_deadline()
            .expect("first close sets fatal deadline");

        tokio::time::advance(std::time::Duration::from_secs(5)).await;
        fence.close("second_boundary");

        assert_eq!(*fatal.borrow_and_update(), Some("first_boundary"));
        assert_eq!(fence.fatal_deadline(), Some(first_deadline));
    }

    #[tokio::test]
    async fn workflow_pass_is_not_polled_after_fatal_closure_wins() {
        let manager = test_manager().await;
        manager.signal_fatal_local_authority("test_authority_boundary");
        let polled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let pass_polled = Arc::clone(&polled);

        let result = manager
            .run_local_authority_pass(async move {
                pass_polled.store(true, Ordering::Release);
            })
            .await;

        assert!(result.is_err());
        assert!(!polled.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn closure_before_direct_turn_acceptance_prevents_persistence() {
        let manager = test_manager().await;
        let conversation = manager
            .db()
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .expect("create acceptance conversation");
        manager.signal_fatal_local_authority("test_acceptance_boundary");
        let repository = manager.db().workflow_repository();
        let prepared = phoenix_workflow::PreparedTurn::from_exact_payload(
            &phoenix_workflow::ConversationAuthority(conversation.id),
            b"closed acceptance".to_vec(),
        );

        let result = manager
            .run_local_authority_pass(repository.accept_authoritative_turn(
                &phoenix_db::workflow::AcceptAuthoritativeTurn {
                    client_key: phoenix_workflow::ClientTurnKey::new("closed-acceptance").unwrap(),
                    prepared,
                    disposition: phoenix_workflow::AcceptedDisposition::Runtime,
                    accepted_at: phoenix_workflow::Timestamp(1),
                },
            ))
            .await;

        assert!(result.is_err());
        let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workflows")
            .fetch_one(manager.db().pool())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn admitted_workflow_pass_holds_owner_until_completion() {
        let manager = Arc::new(test_manager().await);
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let pass = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .run_local_authority_pass(async move {
                        let _ = entered_tx.send(());
                        let _ = release_rx.await;
                    })
                    .await
            })
        };
        entered_rx.await.expect("workflow pass entered");

        manager.signal_fatal_local_authority("test_authority_boundary");

        assert_eq!(
            manager.fatal_local_authority_fence.owners_at_first_close(),
            Some(1)
        );
        release_tx.send(()).expect("release workflow pass");
        pass.await
            .expect("workflow pass joins")
            .expect("admitted pass completes");
    }

    #[tokio::test]
    async fn startup_closure_between_rows_prevents_next_row_commit() {
        let manager = Arc::new(test_manager().await);
        let commits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed_commits = Arc::clone(&commits);
        let close_manager = Arc::clone(&manager);

        let completed = manager
            .run_authority_units(["first", "second"], move |_| {
                let observed_commits = Arc::clone(&observed_commits);
                let close_manager = Arc::clone(&close_manager);
                async move {
                    observed_commits.fetch_add(1, Ordering::AcqRel);
                    close_manager.signal_fatal_local_authority("test_startup_boundary");
                    Ok(true)
                }
            })
            .await
            .unwrap();

        assert_eq!(completed, 1);
        assert_eq!(commits.load(Ordering::Acquire), 1);
    }

    #[tokio::test]
    async fn closure_between_startup_parent_actions_prevents_next_action() {
        let manager = Arc::new(test_manager().await);
        let actions = Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed = Arc::clone(&actions);
        let close_manager = Arc::clone(&manager);

        manager
            .run_authority_units(["first-action", "second-action"], move |action| {
                let observed = Arc::clone(&observed);
                let close_manager = Arc::clone(&close_manager);
                async move {
                    observed.lock().unwrap().push(action);
                    close_manager.signal_fatal_local_authority("test_parent_action_boundary");
                    Ok(true)
                }
            })
            .await
            .unwrap();

        assert_eq!(*actions.lock().unwrap(), vec!["first-action"]);
    }

    #[tokio::test(start_paused = true)]
    async fn stuck_fatal_authority_owner_has_bounded_drain() {
        let fence = FatalLocalAuthorityFence::new();
        let _stuck_owner = fence.try_acquire().expect("owner admitted before close");
        fence.close("test_authority_boundary");
        let drain = tokio::spawn({
            let fence = Arc::clone(&fence);
            async move {
                crate::tls::bounded_post_shutdown_drain(
                    fence.wait_for_owners(),
                    "test fatal authority owners",
                )
                .await
            }
        });
        tokio::task::yield_now().await;
        assert!(!drain.is_finished());
        tokio::time::advance(crate::tls::SHUTDOWN_GRACE).await;
        assert!(drain.await.expect("bounded drain task joins").is_none());
    }

    #[test]
    fn direct_work_subagent_preserves_unscoped_direct_mode() {
        let mut spec = SubAgentSpec {
            agent_id: "direct-work-child".to_string(),
            task: "inherit the unowned cwd".to_string(),
            environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: "/tmp/direct-cwd".into(),
                },
            timeout: std::time::Duration::from_secs(60),
            mode: SubAgentMode::Work,
            model_id: "gpt-5.6-sol".to_string(),
            connection: "openai_responses".into(),
            effort: None,
            max_turns: 1,
            agent_name: None,
            persona: None,
        };
        assert_eq!(
            RuntimeManager::sub_agent_child_mode(&spec, &ConvMode::Direct),
            ConvMode::Direct
        );
        let managed = ConvMode::Explore {
            worktree_path: Some(
                phoenix_core::domain::db_schema::NonEmptyString::new("/tmp/owned-worktree")
                    .unwrap(),
            ),
            next_taskmd_id_hint: None,
        };
        let child = RuntimeManager::sub_agent_child_mode(&spec, &managed);
        assert!(matches!(child, ConvMode::AttachedWorkChild));
        assert!(child.worktree_path().is_none());
        spec.mode = SubAgentMode::Explore;
        assert!(matches!(
            RuntimeManager::sub_agent_child_mode(&spec, &ConvMode::Direct),
            ConvMode::Explore { .. }
        ));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn trusted_work_child_admission_roundtrips_without_sandbox_and_preserves_parent() {
        use phoenix_core::domain::db_schema::NonEmptyString;
        let manager = Arc::new(test_manager().await);
        let worktree = tempfile::TempDir::new().unwrap();
        let root = worktree.path().to_str().unwrap();
        let subdir = worktree.path().join("src");
        std::fs::create_dir(&subdir).unwrap();
        std::fs::write(worktree.path().join("parent.txt"), "parent").unwrap();
        let parent = manager
            .db()
            .create_conversation_with_project(
                "trusted-parent",
                "trusted-parent",
                root,
                false,
                None,
                None,
                None,
                &ConvMode::Explore {
                    worktree_path: Some(NonEmptyString::new(root).unwrap()),
                    next_taskmd_id_hint: None,
                },
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();
        let spec = SubAgentSpec {
            agent_id: "trusted-work-child".into(),
            task: "implement assigned work".into(),
            environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                    working_dir: subdir.clone(),
                },
            timeout: std::time::Duration::from_secs(60),
            mode: SubAgentMode::Work,
            model_id: "gpt-6-astra".into(),
            connection: "mock".into(),
            effort: None,
            max_turns: 1,
            agent_name: None,
            persona: None,
        };
        let admit = async || {
            let mut lifecycle = native_spawn::NativeSpawnLifecycleOwner::new(
                NativeSpawnControl::test_for_batch(&parent.id, "trusted-batch"),
            );
            manager
                .admit_sub_agent_batch(
                    "trusted-batch",
                    std::slice::from_ref(&spec),
                    &parent.id,
                    parent.attached_work_scope_id.clone(),
                    true,
                    &mut lifecycle,
                )
                .await
        };
        assert!(admit().await.unwrap_err().contains("Work authority"));
        assert!(manager.db().get_conversation(&spec.agent_id).await.is_err());
        manager
            .db()
            .persist_approved_task_authority(
                &parent.id,
                &crate::resource_authority::tests::approval(),
            )
            .await
            .unwrap();
        admit().await.unwrap();
        let child = manager.db().get_conversation(&spec.agent_id).await.unwrap();
        assert!(matches!(child.conv_mode, ConvMode::AttachedWorkChild));
        assert_eq!(child.attached_work_scope_id, parent.attached_work_scope_id);
        assert!(child.conv_mode.worktree_path().is_none());
        assert!(child.conv_mode.worktree_config().is_none());
        assert!(child.conv_mode.task_id().is_none());
        assert_eq!(child.cwd, subdir.to_str().unwrap());
        let authority = crate::resource_authority::resolve_resource_authority(manager.db(), &child)
            .await
            .unwrap();
        assert_eq!(
            authority.authority,
            crate::work_scope::ResourceAuthority::Work
        );
        assert_eq!(authority.worktree_path(), Some(root));
        let registry = sub_agent_registry_for_authority(
            authority.authority,
            ExploreToolPolicy::from_platform(&manager.platform),
        );
        let names: Vec<_> = registry.definitions().into_iter().map(|d| d.name).collect();
        for name in ["bash", "patch", "submit_result"] {
            assert!(names.iter().any(|n| n == name), "missing {name}");
        }
        for name in ["propose_task", "spawn_agents", "ask_user_question"] {
            assert!(!names.iter().any(|n| n == name), "unexpected {name}");
        }
        manager
            .handle_runtime_exit(&child, executor::RuntimeExitDisposition::Terminal)
            .await;
        assert_eq!(
            std::fs::read_to_string(worktree.path().join("parent.txt")).unwrap(),
            "parent"
        );
        assert_eq!(
            manager
                .db()
                .get_conversation(&parent.id)
                .await
                .unwrap()
                .attached_work_scope_id,
            parent.attached_work_scope_id
        );
        assert!(manager
            .bash_handles()
            .reserve_spawn(&ResourceScopeKey::Work(
                parent.attached_work_scope_id.unwrap()
            ))
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn subagent_batch_admission_persists_all_semantic_writes_atomically() {
        let mut manager = test_manager().await;
        manager.llm_registry = Arc::new(ModelRegistry::new(&phoenix_llm::LlmConfig {
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        }));
        let manager = Arc::new(manager);
        let parent = manager
            .db()
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .expect("create parent");
        let agent_id = "atomic-subagent";
        let (response_tx, response_rx) = oneshot::channel();
        let (activation_tx, activation_rx) = oneshot::channel();
        let spawn = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .handle_spawn_request(SubAgentSpawnRequest {
                        invocation: phoenix_db::SubAgentSpawnInvocation { batch_id: "atomic-subagent-batch".into(), parent_conversation_id: parent.id.clone(), assistant_message_id: "assistant".into(), tool_use_id: "spawn".into() },
                        specs: vec![SubAgentSpec {
                            agent_id: agent_id.to_string(),
                            task: "persist all child semantics".to_string(),
                            environment: phoenix_core::domain::sm_state::ConversationExecutionEnvironment::NoFilesystem,
                            timeout: std::time::Duration::from_secs(60),
                            mode: SubAgentMode::Explore,
                            model_id: "gpt-5.6-sol".to_string(),
                            connection: "openai_responses".into(),
                            effort: None,
                            max_turns: 1,
                            agent_name: Some("atomic-test".to_string()),
                            persona: Some("test persona".to_string()),
                        }],
                        parent_scope: None,
                        parallel_work_qualified: false,
                        parent_turn_link: opentelemetry::trace::SpanContext::NONE,
                        response_tx,
                        activation_rx,
                        control: NativeSpawnControl::test_for_batch(&parent.id, "atomic-subagent-batch"),
                    })
                    .await;
            }
        });
        assert!(matches!(
            response_rx.await.expect("admission response").outcome,
            SubAgentAdmissionResponse::Admitted
        ));
        assert!(
            !spawn.is_finished(),
            "launch waits for committed parent membership"
        );
        activation_tx.send(()).expect("commit parent membership");
        spawn.await.expect("spawn handler joins");

        let child = manager
            .db()
            .get_conversation(agent_id)
            .await
            .expect("atomic child conversation");
        assert_eq!(
            manager
                .db()
                .get_sub_agent_persona(&child.id)
                .await
                .expect("persona lookup")
                .as_deref(),
            Some("test persona")
        );
        assert_eq!(
            manager
                .db()
                .get_messages(&child.id)
                .await
                .expect("initial message lookup")
                .len(),
            1
        );
        assert!(manager
            .db()
            .sub_agent_lifecycle_exists(agent_id)
            .await
            .expect("lifecycle lookup"));
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn cancellation_during_materialization_prevents_subagent_bootstrap() {
        let mut manager = test_manager().await;
        manager.llm_registry = Arc::new(ModelRegistry::new(&phoenix_llm::LlmConfig {
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        }));
        let manager = Arc::new(manager);
        let parent = manager
            .db()
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .expect("create parent");
        let agent_id = "cancel-during-materialization";
        let spec = SubAgentSpec {
            agent_id: agent_id.to_string(),
            task: "must never begin".to_string(),
            environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::NoFilesystem,
            timeout: std::time::Duration::from_secs(60),
            mode: SubAgentMode::Explore,
            model_id: "gpt-5.6-sol".to_string(),
            connection: "openai_responses".into(),
            effort: None,
            max_turns: 1,
            agent_name: None,
            persona: None,
        };
        let (response_tx, response_rx) = oneshot::channel();
        manager
            .handle_spawn_request(SubAgentSpawnRequest {
                invocation: phoenix_db::SubAgentSpawnInvocation {
                    batch_id: "cancel-during-materialization-batch".into(),
                    parent_conversation_id: parent.id.clone(),
                    assistant_message_id: "assistant".into(),
                    tool_use_id: "spawn".into(),
                },
                specs: vec![spec.clone()],
                parent_scope: None,
                parallel_work_qualified: false,
                parent_turn_link: opentelemetry::trace::SpanContext::NONE,
                response_tx,
                control: NativeSpawnControl::test_for_batch(
                    &parent.id,
                    "cancel-during-materialization-batch",
                ),
                activation_rx: {
                    let (tx, rx) = oneshot::channel();
                    let _ = tx.send(());
                    rx
                },
            })
            .await;
        assert!(matches!(
            response_rx.await.expect("admission response").outcome,
            SubAgentAdmissionResponse::Admitted
        ));

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .runtime_materialization_barriers
            .lock()
            .await
            .insert(agent_id.to_string(), Arc::clone(&barrier));
        let kick = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .kick_admitted_sub_agent(spec, opentelemetry::trace::SpanContext::NONE)
                    .await
            }
        });
        barrier.wait().await;
        let disposition = manager
            .db()
            .request_sub_agent_cancellation(
                agent_id,
                phoenix_db::SubAgentTerminalCause::Cancelled,
                Utc::now(),
            )
            .await
            .expect("durable cancellation");
        assert_eq!(
            disposition,
            phoenix_db::SubAgentCancellationOutcome::CancelledBeforeDispatch
        );
        barrier.wait().await;
        assert_eq!(kick.await.expect("kick task joins"), Ok(()));
        let lifecycle = manager
            .db()
            .sub_agent_lifecycle_exists(agent_id)
            .await
            .expect("lifecycle row");
        assert!(lifecycle);
        assert!(matches!(
            manager
                .db()
                .get_conversation(agent_id)
                .await
                .expect("cancelled child")
                .state,
            ConvState::Failed {
                error_kind: crate::db::ErrorKind::Cancelled,
                ..
            }
        ));
        assert!(
            !manager.runtimes.read().await.contains_key(agent_id),
            "terminal child runtime must be retired"
        );
        assert_eq!(
            manager
                .db()
                .get_messages(agent_id)
                .await
                .expect("initial task remains singular")
                .len(),
            1
        );
    }

    fn cancellation_boundary_spec(agent_id: &str) -> SubAgentSpec {
        SubAgentSpec {
            agent_id: agent_id.into(),
            task: "cancellation admission boundary".into(),
            environment:
                phoenix_core::domain::sm_state::ConversationExecutionEnvironment::NoFilesystem,
            timeout: std::time::Duration::from_millis(1),
            mode: SubAgentMode::Explore,
            model_id: "gpt-5.6-sol".into(),
            connection: "openai_responses".into(),
            effort: None,
            max_turns: 1,
            agent_name: None,
            persona: None,
        }
    }

    async fn cancellation_boundary_fixture(
        ids: &[&str],
    ) -> (
        Arc<RuntimeManager>,
        crate::db::Conversation,
        Vec<SubAgentSpec>,
    ) {
        let mut manager = test_manager().await;
        manager.llm_registry = Arc::new(ModelRegistry::new(&phoenix_llm::LlmConfig {
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        }));
        let manager = Arc::new(manager);
        let parent = manager
            .db()
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let specs: Vec<_> = ids
            .iter()
            .map(|id| cancellation_boundary_spec(id))
            .collect();
        manager
            .admit_sub_agent_batch(
                "cancellation-boundary-batch",
                &specs,
                &parent.id,
                parent.attached_work_scope_id.clone(),
                false,
                &mut native_spawn::NativeSpawnLifecycleOwner::new(
                    NativeSpawnControl::test_for_batch(&parent.id, "cancellation-boundary-batch"),
                ),
            )
            .await
            .unwrap();
        (manager, parent, specs)
    }

    async fn insert_cancellation_boundary_handle(
        manager: &RuntimeManager,
        conversation_id: &str,
    ) -> (
        mpsc::Receiver<Event>,
        mpsc::Receiver<AcknowledgedRuntimeRequest>,
    ) {
        let (event_tx, event_rx) = mpsc::channel(4);
        let (acknowledged_event_tx, acknowledged_event_rx) = mpsc::channel(4);
        let (_state_tx, state_rx) = watch::channel(ConvState::Idle);
        manager.runtimes.write().await.insert(
            conversation_id.into(),
            ConversationHandle {
                event_tx: crate::runtime::ConversationEventSender::for_test_receiver(event_tx),
                acknowledged_event_tx:
                    crate::runtime::cancellation_inbox::AcknowledgedEventSender::for_test_receiver(
                        acknowledged_event_tx,
                    ),
                handoff_review_tx: None,
                turn_trigger: TurnTriggerSlot::default(),
                broadcast_tx: SseBroadcaster::new(SSE_BROADCAST_CAPACITY, 0),
                identity: Arc::new(()),
                state_rx,
                startup_llm_recovery_ack: Arc::new(AsyncMutex::new(None)),
            },
        );
        (event_rx, acknowledged_event_rx)
    }

    async fn assert_controller_fenced(
        manager: &RuntimeManager,
        owner: &ResourceScopeKey,
        child_id: &str,
    ) {
        assert!(
            matches!(
                manager
                    .bash_handles()
                    .reserve_spawn_for_controller(
                        owner,
                        &ResourceScopeKey::Unattached(child_id.into()),
                    )
                    .await,
                Err(phoenix_tools::bash::BashHandleError::SpawnFenced)
            ),
            "cancellation must fence {child_id} before event dispatch"
        );
    }

    #[tokio::test]
    async fn parent_cancellation_boundary_fences_entire_batch_before_dispatch_and_cleanup() {
        let (manager, parent, specs) = cancellation_boundary_fixture(&[
            "cancel-first",
            "cancel-second",
            "uncancelled-sibling",
        ])
        .await;
        let owner = ResourceScopeKey::Work(WorkScopeId::new());
        let mut leases = Vec::new();
        let mut receivers = Vec::new();
        for spec in &specs[..2] {
            leases.push(
                manager
                    .bash_handles()
                    .reserve_spawn_for_controller(
                        &owner,
                        &ResourceScopeKey::Unattached(spec.agent_id.clone()),
                    )
                    .await
                    .unwrap(),
            );
            assert!(matches!(
                manager.db().claim_sub_agent_initial_dispatch(&spec.agent_id, Utc::now()).await,
                phoenix_db::SubAgentInitialDispatchAuthority::Established(dispatch)
                    if dispatch.outcome == phoenix_db::SubAgentInitialDispatchOutcome::Claimed
            ));
            receivers.push(insert_cancellation_boundary_handle(&manager, &spec.agent_id).await);
        }
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .subagent_cancel_dispatch_barriers
            .lock()
            .await
            .insert(specs[0].agent_id.clone(), barrier.clone());
        let cancel = tokio::spawn({
            let manager = manager.clone();
            let parent_id = parent.id.clone();
            async move {
                manager
                    .handle_cancel_request(SubAgentCancelRequest {
                        ids: vec!["cancel-first".into(), "cancel-second".into()],
                        parent_conversation_id: parent_id,
                        cause: crate::state_machine::event::CancelCause::UserRequested,
                    })
                    .await;
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), barrier.wait())
            .await
            .expect("production child cancellation reaches dispatch");
        for spec in &specs[..2] {
            assert_controller_fenced(&manager, &owner, &spec.agent_id).await;
        }
        manager
            .handle_cancel_request(SubAgentCancelRequest {
                ids: vec![specs[0].agent_id.clone(), specs[1].agent_id.clone()],
                parent_conversation_id: parent.id,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            })
            .await;
        assert!(manager.bash_handles().reserve_spawn(&owner).await.is_ok());
        for controller in [
            ResourceScopeKey::Unattached(specs[2].agent_id.clone()),
            ResourceScopeKey::Coordinator,
        ] {
            assert!(manager
                .bash_handles()
                .reserve_spawn_for_controller(&owner, &controller)
                .await
                .is_ok());
        }
        barrier.wait().await;
        cancel.await.unwrap();
        for (receiver, _) in &mut receivers {
            assert!(matches!(receiver.try_recv(), Ok(Event::UserCancel { .. })));
            assert!(
                receiver.try_recv().is_err(),
                "repeat requests do not redeliver"
            );
        }
        let cleanup = manager
            .bash_handles()
            .retire_unattached_controller(&specs[0].agent_id);
        tokio::pin!(cleanup);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                std::future::Future::poll(cleanup.as_mut(), cx).is_pending()
            ))
            .await,
            "UserCancel delivery must not await pending launch custody"
        );
        drop(leases);
        assert!(!cleanup.await.unwrap().has_failures());
    }

    #[tokio::test]
    async fn timeout_cancellation_boundary_fences_before_real_timeout_dispatch() {
        let (manager, _parent, mut specs) = cancellation_boundary_fixture(&["timeout-child"]).await;
        let spec = specs.pop().unwrap();
        let owner = ResourceScopeKey::Work(WorkScopeId::new());
        let lease = manager
            .bash_handles()
            .reserve_spawn_for_controller(
                &owner,
                &ResourceScopeKey::Unattached(spec.agent_id.clone()),
            )
            .await
            .unwrap();
        let (mut events, _acknowledged) =
            insert_cancellation_boundary_handle(&manager, &spec.agent_id).await;
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .subagent_cancel_dispatch_barriers
            .lock()
            .await
            .insert(spec.agent_id.clone(), barrier.clone());
        manager
            .kick_admitted_sub_agent(spec.clone(), opentelemetry::trace::SpanContext::NONE)
            .await
            .unwrap();
        assert!(matches!(
            events.recv().await,
            Some(Event::PersistedSubAgentBootstrap)
        ));
        tokio::time::timeout(std::time::Duration::from_secs(30), barrier.wait())
            .await
            .expect("real per-child timeout reaches dispatch");
        assert_controller_fenced(&manager, &owner, &spec.agent_id).await;
        barrier.wait().await;
        assert!(matches!(
            events.recv().await,
            Some(Event::UserCancel {
                cause: crate::state_machine::event::CancelCause::Timeout,
                ..
            })
        ));
        let cleanup = manager
            .bash_handles()
            .retire_unattached_controller(&spec.agent_id);
        tokio::pin!(cleanup);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                std::future::Future::poll(cleanup.as_mut(), cx).is_pending()
            ))
            .await
        );
        drop(lease);
        assert!(!cleanup.await.unwrap().has_failures());
    }

    #[tokio::test]
    async fn direct_cancellation_boundary_fences_before_acknowledged_dispatch() {
        let (manager, _parent, specs) =
            cancellation_boundary_fixture(&["direct-cancel-child"]).await;
        let child_id = &specs[0].agent_id;
        let owner = ResourceScopeKey::Work(WorkScopeId::new());
        let lease = manager
            .bash_handles()
            .reserve_spawn_for_controller(&owner, &ResourceScopeKey::Unattached(child_id.clone()))
            .await
            .unwrap();
        let (_events, mut acknowledged) =
            insert_cancellation_boundary_handle(&manager, child_id).await;
        let cancel = tokio::spawn({
            let manager = manager.clone();
            let child_id = child_id.clone();
            async move {
                manager
                    .send_event(
                        &child_id,
                        Event::UserCancel {
                            reason: None,
                            cause: crate::state_machine::event::CancelCause::UserRequested,
                        },
                    )
                    .await
            }
        });
        let request = tokio::time::timeout(std::time::Duration::from_secs(30), acknowledged.recv())
            .await
            .unwrap()
            .unwrap();
        let request = request.into_event();
        assert!(matches!(request.event, Event::UserCancel { .. }));
        assert_controller_fenced(&manager, &owner, child_id).await;
        assert!(!cancel.is_finished(), "runtime settlement remains required");
        request
            .acknowledgement
            .send(Ok(AcknowledgedEventOutcome::StaleAuthority))
            .unwrap();
        assert_eq!(cancel.await.unwrap(), Ok(()));
        assert!(!manager.runtimes.read().await.contains_key(child_id));
        assert_controller_fenced(&manager, &owner, child_id).await;
        drop(lease);
        assert!(!manager
            .bash_handles()
            .retire_unattached_controller(child_id)
            .await
            .unwrap()
            .has_failures());
    }

    #[tokio::test]
    async fn idempotent_cancellation_boundary_fences_all_established_db_outcomes() {
        for prepared in ["before-dispatch", "already-requested", "already-terminal"] {
            let (manager, parent, specs) = cancellation_boundary_fixture(&[prepared]).await;
            let owner = ResourceScopeKey::Work(WorkScopeId::new());
            let (mut parent_events, _acknowledged) =
                insert_cancellation_boundary_handle(&manager, &parent.id).await;
            if prepared == "already-requested" {
                assert!(matches!(
                    manager
                        .db()
                        .claim_sub_agent_initial_dispatch(prepared, Utc::now())
                        .await,
                    phoenix_db::SubAgentInitialDispatchAuthority::Established(_)
                ));
                assert_eq!(
                    manager
                        .db()
                        .request_sub_agent_cancellation(
                            prepared,
                            phoenix_db::SubAgentTerminalCause::Cancelled,
                            Utc::now(),
                        )
                        .await
                        .unwrap(),
                    phoenix_db::SubAgentCancellationOutcome::DeliverToRuntime(
                        phoenix_db::SubAgentTerminalCause::Cancelled,
                    )
                );
            } else if prepared == "already-terminal" {
                manager
                    .db()
                    .record_sub_agent_terminal(
                        prepared,
                        phoenix_db::SubAgentTerminalCause::SubmitResult,
                        Utc::now(),
                    )
                    .await
                    .unwrap();
            }
            assert!(manager
                .bash_handles()
                .reserve_spawn_for_controller(
                    &owner,
                    &ResourceScopeKey::Unattached(prepared.into()),
                )
                .await
                .is_ok());
            manager
                .handle_cancel_request(SubAgentCancelRequest {
                    ids: vec![specs[0].agent_id.clone()],
                    parent_conversation_id: parent.id,
                    cause: crate::state_machine::event::CancelCause::UserRequested,
                })
                .await;
            assert_controller_fenced(&manager, &owner, prepared).await;
            if prepared == "before-dispatch" {
                assert!(matches!(
                    parent_events.try_recv(),
                    Ok(Event::SubAgentResult { .. })
                ));
            } else {
                assert!(parent_events.try_recv().is_err());
            }
        }
    }

    #[tokio::test]
    async fn ordinary_work_cancellation_boundary_preserves_owner_and_controller_admission() {
        let manager = Arc::new(test_manager().await);
        let owner = create_handleless_work_conv(&manager, "ordinary-parent", "/tmp", None).await;
        let mut spec = cancellation_boundary_spec("ordinary-child");
        spec.environment =
            phoenix_core::domain::sm_state::ConversationExecutionEnvironment::Filesystem {
                working_dir: "/tmp".into(),
            };
        manager
            .admit_sub_agent_batch(
                "ordinary-cancel-batch",
                std::slice::from_ref(&spec),
                "ordinary-parent",
                owner.work_scope_id().cloned(),
                false,
                &mut native_spawn::NativeSpawnLifecycleOwner::new(
                    NativeSpawnControl::test_for_batch("ordinary-parent", "ordinary-cancel-batch"),
                ),
            )
            .await
            .unwrap();
        assert!(matches!(
            manager
                .db()
                .claim_sub_agent_initial_dispatch(&spec.agent_id, Utc::now())
                .await,
            phoenix_db::SubAgentInitialDispatchAuthority::Established(_)
        ));
        let (mut events, _acknowledged) =
            insert_cancellation_boundary_handle(&manager, &spec.agent_id).await;
        manager
            .handle_cancel_request(SubAgentCancelRequest {
                ids: vec![spec.agent_id.clone()],
                parent_conversation_id: "ordinary-parent".into(),
                cause: crate::state_machine::event::CancelCause::UserRequested,
            })
            .await;
        assert!(matches!(events.try_recv(), Ok(Event::UserCancel { .. })));
        assert!(manager.bash_handles().reserve_spawn(&owner).await.is_ok());
        assert!(manager
            .bash_handles()
            .reserve_spawn_for_controller(
                &owner,
                &ResourceScopeKey::Unattached(spec.agent_id.clone()),
            )
            .await
            .is_ok());
        let (_events, mut acknowledged) =
            insert_cancellation_boundary_handle(&manager, &spec.agent_id).await;
        let cancel = tokio::spawn({
            let manager = manager.clone();
            async move {
                manager
                    .send_event(
                        "ordinary-child",
                        Event::UserCancel {
                            reason: None,
                            cause: crate::state_machine::event::CancelCause::UserRequested,
                        },
                    )
                    .await
            }
        });
        let request = tokio::time::timeout(std::time::Duration::from_secs(30), acknowledged.recv())
            .await
            .expect("ordinary child cancellation reaches acknowledged dispatch")
            .unwrap();
        let request = request.into_event();
        assert!(manager
            .bash_handles()
            .reserve_spawn_for_controller(
                &owner,
                &ResourceScopeKey::Unattached("ordinary-child".into()),
            )
            .await
            .is_ok());
        request
            .acknowledgement
            .send(Ok(AcknowledgedEventOutcome::Settled))
            .unwrap();
        assert_eq!(cancel.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn terminal_subagent_cleanup_is_gated_by_typed_exit_disposition() {
        let manager = test_manager().await;
        let parent = manager
            .db()
            .get_or_create_coordinator(
                Some("gpt-5.4"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .expect("create unattached parent");
        let child = manager
            .db()
            .create_subagent_conversation(
                "unattached-cleanup-child",
                "unattached-cleanup-child",
                "/tmp",
                &parent.id,
                "gpt-5.4",
                &ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .expect("create unattached sub-agent");
        let scope = ResourceScopeKey::Unattached(child.id.clone());
        let _ = manager.bash_handles().get_or_create(&scope).await;

        let owner = ResourceScopeKey::Work(WorkScopeId::new());
        for disposition in [
            executor::RuntimeExitDisposition::Interrupted,
            executor::RuntimeExitDisposition::RecreateFromDatabase,
        ] {
            manager.handle_runtime_exit(&child, disposition).await;
            assert!(manager
                .bash_handles()
                .reserve_spawn_for_controller(&owner, &scope)
                .await
                .is_ok());
        }

        manager
            .handle_runtime_exit(&child, executor::RuntimeExitDisposition::Terminal)
            .await;
        assert!(matches!(
            manager.bash_handles().reserve_spawn(&scope).await,
            Err(phoenix_tools::bash::BashHandleError::SpawnFenced)
        ));
        assert!(matches!(
            manager
                .bash_handles()
                .reserve_spawn_for_controller(&owner, &scope)
                .await,
            Err(phoenix_tools::bash::BashHandleError::SpawnFenced)
        ));
        assert!(manager.bash_handles().reserve_spawn(&owner).await.is_ok());
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn durable_coordinator_fan_in_joins_child_controller_before_db_acceptance() {
        for startup_ids in [false, true] {
            let manager = Arc::new(test_manager().await);
            let parent = manager
                .db()
                .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
                .await
                .unwrap();
            let child_id = "durable-controller-child";
            let spec = SubAgentSpec {
                agent_id: child_id.into(),
                task: "durable research".into(),
                environment:
                    phoenix_core::domain::sm_state::ConversationExecutionEnvironment::NoFilesystem,
                timeout: std::time::Duration::from_secs(60),
                mode: SubAgentMode::Explore,
                model_id: "gpt-6-astra".into(),
                connection: "mock".into(),
                effort: None,
                max_turns: 1,
                agent_name: None,
                persona: None,
            };
            manager
                .admit_sub_agent_batch(
                    "durable-controller-batch",
                    &[spec],
                    &parent.id,
                    parent.attached_work_scope_id.clone(),
                    false,
                    &mut native_spawn::NativeSpawnLifecycleOwner::new(
                        NativeSpawnControl::test_for_batch(&parent.id, "durable-controller-batch"),
                    ),
                )
                .await
                .unwrap();
            manager
                .db()
                .update_conversation_state(
                    child_id,
                    &ConvState::Completed {
                        result: "durable exact result".into(),
                    },
                )
                .await
                .unwrap();
            let parent_state = ConvState::CancellingSubAgents {
                pending: vec![phoenix_core::domain::sm_state::PendingSubAgent {
                    agent_id: child_id.into(),
                    task: "durable research".into(),
                    mode: SubAgentMode::Explore,
                }],
                completed_results: vec![],
                spawn_tool_id: None,
                cause: phoenix_core::domain::sm_event::CancelCause::UserRequested,

                forced_tool_retirement:
                    phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
            };
            manager
                .db()
                .update_conversation_state(&parent.id, &parent_state)
                .await
                .unwrap();
            if startup_ids {
                manager
                    .startup_obligated_conversations
                    .write()
                    .await
                    .insert(parent.id.clone());
            } else {
                manager
                    .db()
                    .establish_parent_reconcile_action(&parent.id)
                    .await
                    .unwrap();
            }
            let owner = ResourceScopeKey::Work(WorkScopeId::new());
            let controller = ResourceScopeKey::Unattached(child_id.into());
            let registry = manager.bash_handles().clone();
            let lease = registry
                .reserve_spawn_for_controller(&owner, &controller)
                .await
                .unwrap();
            let reconciliation = tokio::spawn({
                let manager = manager.clone();
                async move { manager.reconcile_startup_obligated_parents().await }
            });
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    match registry
                        .reserve_spawn_for_controller(&owner, &controller)
                        .await
                    {
                        Err(phoenix_tools::bash::BashHandleError::SpawnFenced) => break,
                        Ok(reservation) => drop(reservation),
                        Err(error) => panic!("unexpected admission error: {error}"),
                    }
                    assert!(
                        !reconciliation.is_finished(),
                        "reconciliation bypassed controller retirement"
                    );
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("reconciliation closes the exact controller gate");
            assert!(!reconciliation.is_finished());
            assert_eq!(
                manager
                    .db()
                    .get_conversation(&parent.id)
                    .await
                    .unwrap()
                    .state,
                parent_state
            );
            let accepted: Option<i64> = sqlx::query_scalar(
                "SELECT parent_accepted_at_unix_micros FROM sub_agent_runs WHERE child_conversation_id = ?1",
            ).bind(child_id).fetch_one(manager.db().pool()).await.unwrap();
            assert!(accepted.is_none());
            drop(lease);
            reconciliation.await.unwrap().unwrap();
            assert_eq!(
                manager
                    .db()
                    .get_conversation(&parent.id)
                    .await
                    .unwrap()
                    .state,
                ConvState::Idle
            );
            let accepted: Option<i64> = sqlx::query_scalar(
                "SELECT parent_accepted_at_unix_micros FROM sub_agent_runs WHERE child_conversation_id = ?1",
            ).bind(child_id).fetch_one(manager.db().pool()).await.unwrap();
            assert!(accepted.is_some());
            assert!(registry.reserve_spawn(&owner).await.is_ok());
        }
    }

    #[tokio::test]
    async fn terminal_subagent_cleanup_is_rejected_after_fatal_closure() {
        let manager = test_manager().await;
        let parent = manager
            .db()
            .get_or_create_coordinator(
                Some("gpt-5.4"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .expect("create unattached parent");
        let child = manager
            .db()
            .create_subagent_conversation(
                "closed-cleanup-child",
                "closed-cleanup-child",
                "/tmp",
                &parent.id,
                "gpt-5.4",
                &ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .expect("create unattached sub-agent");
        let scope = ResourceScopeKey::Unattached(child.id.clone());
        let _ = manager.bash_handles().get_or_create(&scope).await;
        manager.signal_fatal_local_authority("test_terminal_cleanup");

        manager
            .handle_runtime_exit(&child, executor::RuntimeExitDisposition::Terminal)
            .await;

        assert!(manager.bash_handles().reserve_spawn(&scope).await.is_ok());
    }

    #[tokio::test]
    async fn admitted_terminal_cleanup_remains_owned_until_settlement() {
        let manager = Arc::new(test_manager().await);
        let parent = manager
            .db()
            .get_or_create_coordinator(
                Some("gpt-5.4"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .expect("create unattached parent");
        let child = manager
            .db()
            .create_subagent_conversation(
                "admitted-cleanup-child",
                "admitted-cleanup-child",
                "/tmp",
                &parent.id,
                "gpt-5.4",
                &ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .expect("create unattached sub-agent");
        let scope = ResourceScopeKey::Unattached(child.id.clone());
        let _ = manager.bash_handles().get_or_create(&scope).await;
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        *manager.terminal_cleanup_barrier.lock().await = Some(Arc::clone(&barrier));
        let cleanup = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .handle_runtime_exit(&child, executor::RuntimeExitDisposition::Terminal)
                    .await;
            })
        };

        barrier.wait().await;
        manager.signal_fatal_local_authority("test_terminal_cleanup");
        assert_eq!(
            manager.fatal_local_authority_fence.owners_at_first_close(),
            Some(1)
        );
        barrier.wait().await;
        cleanup.await.unwrap();
        assert!(matches!(
            manager.bash_handles().reserve_spawn(&scope).await,
            Err(phoenix_tools::bash::BashHandleError::SpawnFenced)
        ));
    }

    #[tokio::test]
    async fn bash_reconciliation_is_rejected_after_fatal_closure() {
        let manager = Arc::new(test_manager().await);
        manager.signal_fatal_local_authority("test_bash_reconciliation");

        manager
            .reconcile_work_scope_after_bash_terminal(WorkScopeReconciliationRequest {
                work_scope: ResourceScopeKey::Work(
                    phoenix_core::work_scope::WorkScopeId::parse("closed-scope").unwrap(),
                ),
                terminal_generation: 0,
            })
            .await;

        assert_eq!(
            manager.fatal_local_authority_fence.owners_at_first_close(),
            Some(0)
        );
    }

    #[tokio::test]
    async fn admitted_bash_reconciliation_remains_owned_until_settlement() {
        let manager = Arc::new(test_manager().await);
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        *manager.bash_reconciliation_barrier.lock().await = Some(Arc::clone(&barrier));
        let reconciliation = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .reconcile_work_scope_after_bash_terminal(WorkScopeReconciliationRequest {
                        work_scope: ResourceScopeKey::Work(
                            phoenix_core::work_scope::WorkScopeId::parse("admitted-scope").unwrap(),
                        ),
                        terminal_generation: 0,
                    })
                    .await;
            })
        };

        barrier.wait().await;
        manager.signal_fatal_local_authority("test_bash_reconciliation");
        assert_eq!(
            manager.fatal_local_authority_fence.owners_at_first_close(),
            Some(1)
        );
        barrier.wait().await;
        reconciliation.await.unwrap();
    }

    #[tokio::test]
    async fn work_scope_updates_route_to_unattached_subagent_scope() {
        let manager = Arc::new(test_manager().await);
        let parent = manager
            .db()
            .get_or_create_coordinator(
                Some("gpt-5.4"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .expect("create unattached parent");
        let child = manager
            .db()
            .create_subagent_conversation(
                "unattached-update-child",
                "unattached-update-child",
                "/tmp",
                &parent.id,
                "gpt-5.4",
                &ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .expect("create unattached sub-agent");
        manager
            .inject_handle_for_test(&child.id, ConvState::Idle)
            .await;
        let handle = manager
            .try_get_handle(&child.id)
            .await
            .expect("injected runtime");
        let mut events = handle.broadcast_tx.subscribe();
        let scope = ResourceScopeKey::Unattached(child.id.clone());

        manager.broadcast_work_scope_update(&scope).await;

        assert!(matches!(
            events.try_recv(),
            Ok(SseEvent::WorkScopeUpdate { .. })
        ));
    }

    #[tokio::test]
    async fn deleted_unattached_owner_is_not_live() {
        let manager = test_manager().await;
        assert!(!manager
            .scope_has_live_conversation(&ResourceScopeKey::Unattached(
                "deleted-unattached-owner".to_string(),
            ))
            .await
            .unwrap());
    }

    struct RecordingLlm {
        requests: std::sync::atomic::AtomicUsize,
    }

    struct PersistedStateRecordingLlm {
        db: crate::db::Database,
        conversation_id: String,
        observed_state: std::sync::Mutex<Option<ConvState>>,
        entered: Notify,
        release: Notify,
    }

    struct FailingLlm;

    struct CoordinatorParentBashLlm {
        work_scope_id: String,
        result: Mutex<Option<serde_json::Value>>,
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for CoordinatorParentBashLlm {
        async fn complete(
            &self,
            request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            use phoenix_llm::ContentBlock;
            let result = request
                .messages
                .iter()
                .flat_map(|message| &message.content)
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } if tool_use_id == "parent-bash" => {
                        Some(serde_json::from_str(content).unwrap())
                    }
                    _ => None,
                });
            let end_turn = result.is_some();
            let content = if let Some(result) = result {
                *self.result.lock().unwrap() = Some(result);
                ContentBlock::text("Parent command started")
            } else {
                ContentBlock::tool_use(
                    "parent-bash",
                    "bash",
                    serde_json::json!({
                        "op":"run",
                        "cmd":"for ((i=0; i<600; i++)); do test -e release-parent-bash && break; sleep 0.1; done",
                        "work_scope_id":self.work_scope_id,
                        "wait_seconds":0
                    }),
                )
            };
            Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![content],
                end_turn,
                phoenix_llm::Usage::default(),
            ))
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5"
        }
    }

    #[allow(clippy::too_many_lines)] // Real parent launch, discovery, inspection, and cleanup.
    #[tokio::test]
    async fn coordinator_parent_bash_keeps_coordinator_control_with_initialized_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let scope = db
            .initialize_coordinator_work_scope(home.to_str().unwrap())
            .await
            .unwrap();
        let llm = Arc::new(CoordinatorParentBashLlm {
            work_scope_id: scope.work_scope_id.to_string(),
            result: Mutex::new(None),
        });
        let manager = Arc::new(RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::for_test_with_sonnet(llm.clone())),
            PlatformCapability::None {
                details: "Coordinator Bash does not require a sandbox".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        ));
        let parent = manager
            .db()
            .get_or_create_coordinator(
                Some("claude-sonnet-5"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();
        let owner = ResourceScopeKey::Work(scope.work_scope_id.clone());
        assert_eq!(parent.attached_work_scope_id, Some(scope.work_scope_id));
        let runtime = manager.get_or_create(&parent.id).await.unwrap();
        manager
            .send_event(
                &parent.id,
                Event::UserMessage {
                    text: "Start a parent-owned command".into(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: "parent-bash-user".into(),
                    user_agent: None,
                    skill_invocation: None,
                },
            )
            .await
            .unwrap();
        let mut states = runtime.state_rx.clone();
        let completion = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            states
                .wait_for(|state| matches!(state, ConvState::Idle | ConvState::Error { .. }))
                .await
                .map(|_| ())
        })
        .await;
        let result = llm.result.lock().unwrap().clone();
        let registered =
            if let Some(id) = result.as_ref().and_then(|result| result["handle"].as_str()) {
                manager
                    .bash_handles()
                    .get_by_id(&phoenix_tools::bash::handle::HandleId::new(id))
                    .await
            } else {
                None
            };
        let discovered = manager.bash_handles().live_coordinator_handles().await;
        let inspection = if let Some(registered) = &registered {
            phoenix_tools::process_inspection::assemble_inspection(
                &registered.handle.handle_id.0,
                Some(&ResourceScopeKey::Coordinator),
                None,
                Some(&phoenix_core::work_scope::EffectiveResourceAccess::new(
                    parent.id.clone(),
                    crate::work_scope::ResourceAuthority::Restricted,
                )),
                None,
                manager.bash_handles(),
            )
            .await
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        let stop = if let Some(registered) = &registered {
            Some(
                phoenix_tools::bash::stop_exact_handle_for_scope(
                    manager.bash_handles(),
                    &ResourceScopeKey::Coordinator,
                    &registered.handle.handle_id.0,
                )
                .await,
            )
        } else {
            None
        };
        // Release the bounded command before any regression assertion can panic.
        std::fs::write(home.join("release-parent-bash"), "release").unwrap();
        if let Some(registered) = &registered {
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                registered
                    .handle
                    .exit_observer()
                    .wait_for(Option::is_some)
                    .await
                    .map(|_| ())
            })
            .await
            .expect("parent command exits after release")
            .expect("exit lifecycle remains available");
        }
        manager.begin_process_shutdown();
        manager.drain_process_shutdown().await;

        completion.unwrap().unwrap();
        assert_eq!(*states.borrow(), ConvState::Idle);
        assert_eq!(result.unwrap()["status"], "still_running");
        let registered = registered.expect("real parent Bash handle registered");
        assert_eq!(registered.owner, owner);
        assert_eq!(
            registered.handle.controller_scope,
            ResourceScopeKey::Coordinator
        );
        assert_eq!(registered.handle.working_dir, home);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].handle_id, registered.handle.handle_id);
        assert_eq!(inspection.unwrap().owner, owner);
        #[cfg(target_os = "linux")]
        stop.unwrap()
            .expect("Coordinator can stop its exact live handle");
    }

    struct CoordinatorResearchLlm {
        requests: Mutex<Vec<phoenix_llm::LlmRequest>>,
        work_scope_id: String,
        background_error: Option<bool>,
        bash_registry: Mutex<Option<Arc<BashHandleRegistry>>>,
        background_handle: Mutex<Option<(String, Arc<phoenix_tools::bash::handle::Handle>)>>,
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for CoordinatorResearchLlm {
        #[allow(clippy::too_many_lines)] // Scripted real-tool journey and its ordering assertions.
        async fn complete(
            &self,
            request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            use phoenix_llm::ContentBlock;
            let conv_id = &request.telemetry.as_ref().unwrap().conversation_id;
            let turn = {
                let mut requests = self.requests.lock().unwrap();
                let turn = requests
                    .iter()
                    .filter(|prior| &prior.telemetry.as_ref().unwrap().conversation_id == conv_id)
                    .count();
                requests.push(request.clone());
                turn
            };
            let research = request.system[0]
                .text
                .starts_with("You are an inline research agent");
            let content = match (research, turn) {
                (false, 0) => ContentBlock::tool_use(
                    "delegate",
                    "spawn_agents",
                    serde_json::json!({"tasks":[{"task":format!("Query SELECT 42 AS evidence, run pwd and write delegated to evidence.txt using WorkScope {}, and report research-evidence-42", self.work_scope_id)}]}),
                ),
                (true, 0) => ContentBlock::tool_use(
                    "research-query",
                    "query_database",
                    serde_json::json!({"sql":"SELECT 42 AS evidence"}),
                ),
                (true, 1) => {
                    assert!(request.messages.iter().flat_map(|message| &message.content).any(|block| matches!(block,
                        ContentBlock::ToolResult { tool_use_id, content, is_error: false, .. }
                        if tool_use_id == "research-query" && content.contains("42") && content.contains("evidence"))));
                    ContentBlock::tool_use(
                        "research-bash",
                        "bash",
                        serde_json::json!({"op":"run","cmd": if self.background_error.is_some() { "sleep 300" } else { "pwd; printf delegated > evidence.txt" },"work_scope_id":self.work_scope_id,"wait_seconds": if self.background_error.is_some() { 0 } else { 10 }}),
                    )
                }
                (true, 2) => {
                    if let Some(error) = self.background_error {
                        let content = request
                            .messages
                            .iter()
                            .flat_map(|message| &message.content)
                            .find_map(|block| match block {
                                ContentBlock::ToolResult {
                                    tool_use_id,
                                    content,
                                    is_error: false,
                                    ..
                                } if tool_use_id == "research-bash" => Some(content),
                                _ => None,
                            })
                            .expect("background Bash result");
                        let value: serde_json::Value = serde_json::from_str(content).unwrap();
                        assert_eq!(value["status"], "still_running");
                        let registry = self.bash_registry.lock().unwrap().clone().unwrap();
                        let registered = registry
                            .get_by_id(&phoenix_tools::bash::handle::HandleId(
                                value["handle"].as_str().unwrap().into(),
                            ))
                            .await
                            .unwrap();
                        assert!(registered.handle.state().await.is_live());
                        *self.background_handle.lock().unwrap() =
                            Some((conv_id.clone(), registered.handle));
                        ContentBlock::tool_use(
                            "research-result",
                            if error {
                                "submit_error"
                            } else {
                                "submit_result"
                            },
                            if error {
                                serde_json::json!({"error":"research-evidence-42"})
                            } else {
                                serde_json::json!({"result":"research-evidence-42"})
                            },
                        )
                    } else {
                        assert!(request.messages.iter().flat_map(|message| &message.content).any(|block| matches!(block,
                        ContentBlock::ToolResult { tool_use_id, content, is_error: false, .. }
                        if tool_use_id == "research-bash" && content.contains("\"status\":\"exited\"") && content.contains("\"exit_code\":0")
                            // A run result does not repeat the command (REQ-BASH-002).
                            && !content.contains("evidence.txt"))), "child request: {request:#?}");
                        ContentBlock::tool_use(
                            "research-result",
                            "submit_result",
                            serde_json::json!({"result":"research-evidence-42"}),
                        )
                    }
                }
                (false, 1) => {
                    if self.background_error.is_some() {
                        let (child_id, handle) =
                            self.background_handle.lock().unwrap().clone().unwrap();
                        let stopped_before_resume = handle.state().await.is_terminal();
                        let registry = self.bash_registry.lock().unwrap().clone().unwrap();
                        // Settle the fixture's process before a regression assertion can panic.
                        registry
                            .retire_unattached_controller(&child_id)
                            .await
                            .unwrap();
                        assert!(
                            stopped_before_resume,
                            "parent resumed while exact child Bash process remained live"
                        );
                    }
                    assert!(
                        request
                            .messages
                            .iter()
                            .flat_map(|message| &message.content)
                            .any(|block| matches!(block,
                        ContentBlock::ToolResult { tool_use_id, content, .. }
                        if tool_use_id == "delegate" && content.contains("research-evidence-42"))),
                        "parent request: {request:#?}"
                    );
                    ContentBlock::text("Research received")
                }
                _ => panic!("unexpected research round trip"),
            };
            let end_turn = matches!(content, ContentBlock::Text { .. });
            Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![content],
                end_turn,
                phoenix_llm::Usage::default(),
            ))
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5"
        }
    }

    #[tokio::test]
    async fn coordinator_inline_research_queries_runs_bash_and_returns_through_normal_fan_in() {
        coordinator_inline_research_round_trip(None).await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn coordinator_inline_research_result_and_error_stop_background_bash_before_parent_resumes(
    ) {
        for error in [false, true] {
            coordinator_inline_research_round_trip(Some(error)).await;
        }
    }

    #[allow(clippy::too_many_lines)] // One fixture proves delegation, tool execution, and fan-in.
    async fn coordinator_inline_research_round_trip(background_error: Option<bool>) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let db = Database::open_in_memory().await.unwrap();
        let scope = db
            .initialize_coordinator_work_scope(home.to_str().unwrap())
            .await
            .unwrap();
        let llm = Arc::new(CoordinatorResearchLlm {
            requests: Mutex::new(Vec::new()),
            work_scope_id: scope.work_scope_id.to_string(),
            background_error,
            bash_registry: Mutex::new(None),
            background_handle: Mutex::new(None),
        });
        let manager = Arc::new(RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::for_test_with_sonnet(llm.clone())),
            PlatformCapability::None {
                details: "no sandbox needed for research".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        ));
        *llm.bash_registry.lock().unwrap() = Some(manager.bash_handles().clone());
        manager.start_sub_agent_handler().await;
        let parent = manager
            .db()
            .get_or_create_coordinator(
                Some("claude-sonnet-5"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();
        let handle = manager.get_or_create(&parent.id).await.unwrap();
        manager
            .send_event(
                &parent.id,
                Event::UserMessage {
                    text: "Delegate this research".into(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: "research-user".into(),
                    user_agent: None,
                    skill_invocation: None,
                },
            )
            .await
            .unwrap();
        let mut states = handle.state_rx.clone();
        let completion = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            states
                .wait_for(|state| matches!(state, ConvState::Idle | ConvState::Error { .. }))
                .await
                .map(|_| ())
        })
        .await;
        if background_error.is_some() {
            let child_ids: HashSet<_> = llm
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| {
                    request.system[0]
                        .text
                        .starts_with("You are an inline research agent")
                })
                .map(|request| request.telemetry.as_ref().unwrap().conversation_id.clone())
                .collect();
            for child_id in child_ids {
                manager
                    .bash_handles()
                    .retire_unattached_controller(&child_id)
                    .await
                    .unwrap();
            }
        }
        completion
            .expect("research and parent fan-in complete")
            .expect("parent runtime remains available");
        assert_eq!(*states.borrow(), ConvState::Idle);
        let requests = llm.requests.lock().unwrap().clone();
        if background_error.is_none() {
            assert_eq!(
                std::fs::read_to_string(home.join("evidence.txt")).unwrap(),
                "delegated"
            );
        }
        assert_eq!(requests.len(), 5);
        let child_requests: Vec<_> = requests
            .iter()
            .filter(|request| {
                request.system[0]
                    .text
                    .starts_with("You are an inline research agent")
            })
            .collect();
        assert_eq!(child_requests.len(), 3);
        for request in &child_requests {
            let tools: std::collections::BTreeSet<_> = request
                .tool_availability
                .declarations()
                .iter()
                .map(|tool| tool.name.as_str())
                .collect();
            assert_eq!(
                tools,
                std::collections::BTreeSet::from([
                    "think",
                    "query_database",
                    "search_conversations",
                    "read_conversation",
                    "resolve_reference",
                    "read_file",
                    "bash",
                    "submit_result",
                    "submit_error"
                ])
            );
        }
        let child_id = &child_requests[0]
            .telemetry
            .as_ref()
            .unwrap()
            .conversation_id;
        let child = manager.db().get_conversation(child_id).await.unwrap();
        assert_eq!(child.runtime_role, crate::work_scope::RuntimeRole::SubAgent);
        assert_eq!(
            child.parent_conversation_id.as_deref(),
            Some(parent.id.as_str())
        );
        assert!(child.attached_work_scope_id.is_none());
        assert!(child.cwd.is_empty());
        if background_error == Some(true) {
            assert!(matches!(child.state, ConvState::Failed { .. }));
        } else {
            assert!(matches!(child.state, ConvState::Completed { .. }));
        }
        manager.begin_process_shutdown();
        manager.drain_process_shutdown().await;
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for FailingLlm {
        async fn complete(
            &self,
            _request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            Err(phoenix_llm::LlmError::invalid_request(
                "unrelated direct dispatch failed",
            ))
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5"
        }
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for RecordingLlm {
        async fn complete(
            &self,
            _request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            self.requests
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(phoenix_llm::LlmResponse {
                provider_replay: None,
                content: Vec::new(),
                end_turn: true,
                usage: phoenix_llm::Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            })
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5"
        }
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for PersistedStateRecordingLlm {
        async fn complete(
            &self,
            _request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            let conversation = self
                .db
                .get_conversation(&self.conversation_id)
                .await
                .map_err(|error| phoenix_llm::LlmError::invalid_request(error.to_string()))?;
            *self.observed_state.lock().expect("observed state lock") = Some(conversation.state);
            self.entered.notify_one();
            tokio::time::timeout(std::time::Duration::from_secs(30), self.release.notified())
                .await
                .expect("test released provider");
            Ok(phoenix_llm::LlmResponse {
                provider_replay: None,
                content: Vec::new(),
                end_turn: true,
                usage: phoenix_llm::Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            })
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5"
        }
    }

    async fn test_manager_with_recording_llm(llm: Arc<RecordingLlm>) -> RuntimeManager {
        let db = crate::db::Database::open_in_memory().await.expect("db");
        RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::for_test_with_sonnet(llm)),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        )
    }

    async fn test_manager_with_failing_llm() -> RuntimeManager {
        let db = crate::db::Database::open_in_memory().await.expect("db");
        RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(FailingLlm))),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        )
    }

    async fn insert_acknowledged_idle_handle(
        manager: &RuntimeManager,
        conversation_id: &str,
    ) -> mpsc::Receiver<AcknowledgedRuntimeRequest> {
        let (event_tx, _event_rx) = mpsc::channel(1);
        let (acknowledged_event_tx, acknowledged_event_rx) = mpsc::channel(1);
        let (_state_tx, state_rx) = watch::channel(ConvState::Idle);
        manager.runtimes.write().await.insert(
            conversation_id.to_string(),
            ConversationHandle {
                event_tx: crate::runtime::ConversationEventSender::for_test_receiver(event_tx),
                acknowledged_event_tx:
                    crate::runtime::cancellation_inbox::AcknowledgedEventSender::for_test_receiver(
                        acknowledged_event_tx,
                    ),
                handoff_review_tx: None,
                turn_trigger: TurnTriggerSlot::default(),
                broadcast_tx: SseBroadcaster::new(SSE_BROADCAST_CAPACITY, 0),
                identity: Arc::new(()),
                state_rx,
                startup_llm_recovery_ack: Arc::new(AsyncMutex::new(None)),
            },
        );
        acknowledged_event_rx
    }

    #[tokio::test]
    async fn send_event_requires_runtime_settlement() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "send-event-settlement";
        let mut acknowledged_event_rx =
            insert_acknowledged_idle_handle(&manager, conversation_id).await;

        let sender = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .send_event(conversation_id, Event::DismissError)
                    .await
            })
        };
        let request = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            acknowledged_event_rx.recv(),
        )
        .await
        .expect("runtime event delivery must not hang")
        .expect("event must reach the runtime settlement channel");
        let AcknowledgedEventRequest {
            acknowledgement, ..
        } = request.into_event();
        assert!(!sender.is_finished(), "channel admission is not success");
        drop(acknowledgement);
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(1), sender)
                .await
                .expect("runtime settlement rejection must not hang")
                .unwrap(),
            Err("runtime stopped before event settled".to_string())
        );
    }

    #[tokio::test]
    async fn startup_readiness_race_after_fence_close_returns_fatal_local_authority_exit() {
        let manager = Arc::new(test_manager().await);
        let closer = Arc::clone(&manager);

        let error = manager
            .start_direct_turn_worker_with_startup_hook(move || {
                closer.signal_fatal_local_authority("test_startup_readiness_race");
            })
            .await
            .unwrap_err();

        assert_eq!(error, crate::FatalLocalAuthorityExit);
        assert!(manager.fatal_local_authority_is_latched());
    }

    #[tokio::test]
    async fn creation_worker_readiness_race_returns_typed_fatal_exit() {
        let manager = Arc::new(test_manager().await);
        let closer = Arc::clone(&manager);

        let error = manager
            .start_creation_worker_with_startup_hook(move || {
                closer.signal_fatal_local_authority("test_creation_worker_readiness_race");
            })
            .await
            .unwrap_err();

        assert_eq!(error, crate::FatalLocalAuthorityExit);
        assert!(manager.fatal_local_authority_is_latched());
    }

    #[tokio::test]
    async fn continuation_startup_closure_returns_typed_fatal_exit() {
        let manager = test_manager().await;
        manager.signal_fatal_local_authority("test_continuation_startup_closure");

        let error = manager.require_startup_local_authority().unwrap_err();

        assert_eq!(error, crate::FatalLocalAuthorityExit);
    }

    #[tokio::test]
    async fn committed_opening_publication_carries_receipt_without_aggregate_get() {
        let db = crate::db::Database::open_in_memory().await.unwrap();
        let root = db
            .create_conversation(
                "opening-publication",
                "opening-publication",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        let boundary = crate::db::MessageContent::Continuation(crate::db::ContinuationContent {
            summary: "exact context".into(),
        });
        db.add_message("live-boundary", &root.id, &boundary, None, None)
            .await
            .unwrap();
        db.update_conversation_state(
            &root.id,
            &ConvState::ContextExhausted {
                summary: "exact context".into(),
            },
        )
        .await
        .unwrap();
        let (outcome, _) = db
            .continue_conversation_with_intent(
                &root.id,
                crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                    phoenix_workflow::ClientTurnKey::try_from("live-key").unwrap(),
                    "exact context".into(),
                ),
            )
            .await
            .unwrap();
        let crate::db::ContinueOutcome::Created(successor) = outcome else {
            panic!("expected successor")
        };
        let message = db
            .add_message(
                &format!("{}:live-key", successor.id),
                &successor.id,
                &boundary,
                None,
                None,
            )
            .await
            .unwrap();
        let storage = traits::DatabaseStorage::new(db);
        let fence = FatalLocalAuthorityFence::new();
        let broadcaster =
            SseBroadcaster::new(16, 0).with_fatal_local_authority_fence(Arc::clone(&fence));
        let mut receiver = broadcaster.subscribe();
        let mut admitted = fence.try_acquire().unwrap();
        broadcaster
            .admitted_publication(&mut admitted)
            .persisted_opening_message(&storage, message.clone())
            .await
            .unwrap();
        let event = receiver.try_recv().unwrap();
        let crate::api::wire::SseWireEvent::Message {
            sequence_id,
            opening: Some(opening),
            ..
        } = event.into()
        else {
            panic!("missing committed opening observation")
        };
        assert_eq!(sequence_id, message.sequence_id);
        let json = serde_json::to_value(opening).unwrap();
        assert_eq!(json["status"], "accepted");
        assert_eq!(json["accepted_message_id"], message.message_id);
        assert_eq!(json["presentation"], "boundary");
        assert_eq!(json["edge"]["continuation_message_id"], "live-boundary");
        assert!(json.get("summary").is_none());
    }

    #[tokio::test]
    async fn queued_admitted_assistant_retains_owner_until_reserved_range_release() {
        let fence = FatalLocalAuthorityFence::new();
        let broadcaster =
            SseBroadcaster::new(16, 0).with_fatal_local_authority_fence(Arc::clone(&fence));
        let mut receiver = broadcaster.subscribe();
        let (reservation, _reserved_seq) = broadcaster
            .persisted_message_reservation_authority()
            .await
            .reserve_next_after(0)
            .expect("reserve one seq");
        let mut admitted = fence.try_acquire().expect("admit publication");
        let queued_seq = broadcaster.next_seq();
        let message = crate::db::Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            message_id: "queued-admitted".to_string(),
            conversation_id: "conversation".to_string(),
            sequence_id: queued_seq,
            message_type: crate::db::MessageType::Agent,
            content: crate::db::MessageContent::agent(vec![phoenix_llm::ContentBlock::text(
                "queued",
            )]),
            display_data: None,
            usage_data: None,
            created_at: Utc::now(),
        };
        broadcaster
            .admitted_publication(&mut admitted)
            .assistant_message(message)
            .expect("queue admitted publication");
        drop(admitted);

        fence.close("test_queued_admitted_publication");
        assert_eq!(fence.owners_at_first_close(), Some(1));
        assert_eq!(fence.owner_count(), 1);
        assert!(receiver.try_recv().is_err());

        drop(reservation);

        assert!(
            matches!(receiver.try_recv(), Ok(SseEvent::Message { message, .. }) if message.sequence_id == queued_seq)
        );
        assert_eq!(fence.owner_count(), 0);
    }

    #[tokio::test]
    async fn queued_ordinary_before_admitted_publication_remains_contiguous_after_close() {
        let fence = FatalLocalAuthorityFence::new();
        let broadcaster =
            SseBroadcaster::new(16, 0).with_fatal_local_authority_fence(Arc::clone(&fence));
        let mut receiver = broadcaster.subscribe();
        let (reservation, reserved_seq) = broadcaster
            .persisted_message_reservation_authority()
            .await
            .reserve_next_after(0)
            .expect("reserve one seq");
        broadcaster
            .send_reserved_seq(reserved_seq, |sequence_id| SseEvent::Token {
                sequence_id,
                text: "reserved".to_string(),
                request_id: "reserved-request".to_string(),
            })
            .unwrap();

        let ordinary_seq = broadcaster.next_seq();
        broadcaster
            .send_with_ring(
                SseEvent::Token {
                    sequence_id: ordinary_seq,
                    text: "ordinary".to_string(),
                    request_id: "ordinary-request".to_string(),
                },
                ordinary_seq,
                RingOp::Append,
            )
            .expect("queue ordinary publication");
        let mut admitted = fence.try_acquire().expect("admit successor publication");
        let admitted_seq = broadcaster.next_seq();
        broadcaster
            .admitted_publication(&mut admitted)
            .assistant_message(crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                message_id: "admitted-successor".to_string(),
                conversation_id: "conversation".to_string(),
                sequence_id: admitted_seq,
                message_type: crate::db::MessageType::Agent,
                content: crate::db::MessageContent::agent(vec![phoenix_llm::ContentBlock::text(
                    "admitted",
                )]),
                display_data: None,
                usage_data: None,
                created_at: Utc::now(),
            })
            .expect("queue admitted successor");
        drop(admitted);

        fence.close("test_mixed_queued_publications");
        assert_eq!(fence.owners_at_first_close(), Some(2));
        assert_eq!(fence.owner_count(), 2);
        drop(reservation);

        assert!(matches!(
            receiver.try_recv(),
            Ok(SseEvent::Token { sequence_id, .. }) if sequence_id == reserved_seq
        ));
        assert!(matches!(
            receiver.try_recv(),
            Ok(SseEvent::Token { sequence_id, .. }) if sequence_id == ordinary_seq
        ));
        assert!(matches!(
            receiver.try_recv(),
            Ok(SseEvent::Message { message, .. }) if message.sequence_id == admitted_seq
        ));
        assert_eq!(fence.owner_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn fatal_observation_records_once_even_with_repeated_close_and_shutdown_promotion() {
        use crate::operational_observations::{counter, FailureBoundary};

        let fence = FatalLocalAuthorityFence::new();
        fence.close("ordinary_tool_outcome_settlement");
        fence.close("startup_settlement_owner_disappeared");
        assert_eq!(fence.diagnostic_recordings.load(Ordering::Relaxed), 1);
        assert_eq!(*fence.tx.borrow(), Some("ordinary_tool_outcome_settlement"));

        for (boundary, category) in [
            (
                "startup_steering_authority",
                FailureBoundary::StartupRequiredAuthority,
            ),
            (
                "ordinary_tool_outcome_settlement",
                FailureBoundary::OrdinaryToolSettlement,
            ),
            (
                "startup_settlement_owner_disappeared",
                FailureBoundary::SettlementOwnerDisappeared,
            ),
        ] {
            let before = counter(category).count();
            let fence = FatalLocalAuthorityFence::new();
            let owner = fence.try_acquire().unwrap();
            fence.close_for_process_shutdown();
            let deadline = fence.fatal_deadline();
            assert_eq!(*fence.tx.borrow(), None);
            assert_eq!(fence.diagnostic_recordings.load(Ordering::Relaxed), 0);
            assert_eq!(fence.owners_at_first_close(), Some(1));
            assert!(fence.try_acquire().is_err());
            tokio::time::advance(std::time::Duration::from_secs(1)).await;
            fence.close(boundary);
            assert_eq!(*fence.tx.borrow(), Some(boundary));
            assert!(counter(category).count() > before);
            fence.close("a_later_unclassified_boundary");
            fence.close_for_process_shutdown();
            assert_eq!(*fence.tx.borrow(), Some(boundary));
            assert_eq!(fence.diagnostic_recordings.load(Ordering::Relaxed), 1);
            assert_eq!(fence.fatal_deadline(), deadline);
            assert_eq!(fence.owners_at_first_close(), Some(1));
            drop(owner);
            assert_eq!(fence.owner_count(), 0);
        }
    }

    #[tokio::test]
    async fn fatal_fence_shares_one_deadline_across_owner_and_runtime_map_drains() {
        let manager = Arc::new(test_manager().await);
        tokio::time::pause();
        let owner = manager.acquire_local_authority_pass().unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        *manager.fatal_runtime_map_barrier.lock().await = Some(Arc::clone(&barrier));
        let fence = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.fence_fatal_local_authority().await })
        };
        tokio::task::yield_now().await;
        tokio::time::advance(std::time::Duration::from_secs(20)).await;
        drop(owner);
        barrier.wait().await;

        tokio::time::advance(std::time::Duration::from_secs(11)).await;
        for _ in 0..3 {
            tokio::task::yield_now().await;
        }

        assert!(fence.is_finished());
        fence.await.unwrap();
    }

    #[tokio::test]
    async fn process_shutdown_closes_effect_admission_without_signalling_fatal_authority_loss() {
        let manager = test_manager().await;
        let existing = manager
            .acquire_local_authority_pass()
            .expect("admit work before shutdown");
        let fatal = manager.fatal_local_authority_receiver();

        manager.begin_process_shutdown();

        assert!(manager.acquire_local_authority_pass().is_err());
        assert!(manager.local_authority_is_closed());
        assert_eq!(*fatal.borrow(), None);
        assert_eq!(manager.fatal_authority_owners_at_first_close(), Some(1));
        drop(existing);
        manager.drain_process_shutdown().await;
        assert_eq!(*fatal.borrow(), None);
    }

    #[tokio::test]
    async fn fatal_fence_does_not_block_on_full_runtime_event_channel() {
        let manager = test_manager().await;
        let (event_tx, _event_rx) = mpsc::channel(1);
        event_tx.send(Event::DismissError).await.unwrap();
        let (acknowledged_event_tx, _acknowledged_event_rx) = mpsc::channel(1);
        let (_state_tx, state_rx) = watch::channel(ConvState::Idle);
        manager.runtimes.write().await.insert(
            "full-fatal-channel".to_string(),
            ConversationHandle {
                event_tx: crate::runtime::ConversationEventSender::for_test_receiver(event_tx),
                acknowledged_event_tx:
                    crate::runtime::cancellation_inbox::AcknowledgedEventSender::for_test_receiver(
                        acknowledged_event_tx,
                    ),
                handoff_review_tx: None,
                turn_trigger: TurnTriggerSlot::default(),
                broadcast_tx: SseBroadcaster::new(SSE_BROADCAST_CAPACITY, 0),
                identity: Arc::new(()),
                state_rx,
                startup_llm_recovery_ack: Arc::new(AsyncMutex::new(None)),
            },
        );

        manager.fence_fatal_local_authority().await;

        assert!(manager.fatal_local_authority_fence.is_closed());
    }

    #[tokio::test]
    async fn fatal_authority_latch_blocks_runtime_racing_drain_snapshot() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "fatal-authority-admission-race";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .runtime_materialization_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let materialization = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.get_or_create(conversation_id).await })
        };

        barrier.wait().await;
        let broadcaster = manager.conversation_broadcaster(conversation_id).await;
        let mut events = broadcaster.subscribe();
        manager.signal_fatal_local_authority("test_authority_boundary");
        manager.fence_fatal_local_authority().await;
        barrier.wait().await;

        let Err(error) = materialization.await.expect("materialization task joins") else {
            panic!("fatal latch must reject runtime insertion");
        };
        assert!(error.contains("runtime admission closed"));
        assert!(manager.try_get_handle(conversation_id).await.is_none());
        assert!(broadcaster
            .send_seq(|sequence_id| SseEvent::Token {
                sequence_id,
                text: "after-fatal".to_string(),
                request_id: "after-fatal-request".to_string(),
            })
            .is_err());
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn steering_wake_retires_runtime_when_guarded_reload_finds_no_work() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "steering-wake-empty-reload";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        manager
            .db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    text: "removed during startup".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "removed-before-wake".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "empty-reload-fingerprint",
            )
            .await
            .expect("seed queue");

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .runtime_materialization_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let wake = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move { manager.wake_deferred_steering(conversation_id).await })
        };

        barrier.wait().await;
        let projection_guard = manager.lock_steering_projection(conversation_id).await;
        assert!(manager
            .db()
            .remove_steering_entry(conversation_id, "removed-before-wake")
            .await
            .expect("remove final queue row"));
        drop(projection_guard);
        barrier.wait().await;

        let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), wake)
            .await
            .expect("wake must settle")
            .expect("wake task joins")
            .expect("empty guarded reload is a typed outcome");
        assert_eq!(outcome, SteeringWakeOutcome::NothingToDrain);
        assert!(manager.try_get_handle(conversation_id).await.is_none());
        assert!(manager
            .db()
            .get_messages(conversation_id)
            .await
            .expect("messages")
            .is_empty());
        assert_eq!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .expect("conversation")
                .state,
            ConvState::Idle
        );
    }

    #[tokio::test]
    async fn federated_steering_exact_persisted_replay_maps_to_duplicate_without_new_effect() {
        use phoenix_core::domain::instance_identity::{FederationCredentialVerifier, InstanceId};

        let manager = Arc::new(test_manager().await);
        let conversation_id = "federated-steering-replay";
        manager
            .db()
            .create_conversation(conversation_id, "replay", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        manager
            .inject_handle_for_test(conversation_id, ConvState::Idle)
            .await;

        let caller = InstanceId::new();
        let verifier = FederationCredentialVerifier::from_bearer(b"steering-replay-token");
        manager
            .db()
            .replace_federation_enrollment(caller, &"peer".parse().unwrap(), &verifier)
            .await
            .expect("enroll caller");
        let authority = crate::db::FederationSendAuthority::new(caller, verifier);
        let event = Event::SteerMessage {
            origin: phoenix_core::domain::db_schema::InputOrigin::RemoteApi {
                instance_id: caller,
            },
            text: "steer once".into(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            message_id: "federated-replay-message".into(),
            user_agent: None,
            skill_invocation: None,
        };
        let fingerprint = "federated-replay-fingerprint";
        manager
            .enqueue_federated_steer_message(
                conversation_id,
                event.clone(),
                fingerprint,
                &authority,
            )
            .await
            .expect("first steering admission");
        assert!(matches!(
            manager
                .enqueue_federated_steer_message(conversation_id, event, fingerprint, &authority)
                .await,
            Err(SteeringAdmissionError::FederationSteeringDuplicate)
        ));

        assert_eq!(
            manager
                .db()
                .get_steering_acceptance_fingerprint(conversation_id, "federated-replay-message",)
                .await
                .expect("read durable receipt"),
            Some(phoenix_db::SteeringAcceptanceFingerprint::Exact(
                fingerprint.to_string()
            ))
        );
        assert_eq!(
            manager
                .db()
                .get_steering_queue(conversation_id)
                .await
                .expect("read durable steering effects")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn steering_enqueue_holds_owner_across_persistence_and_executor_handoff() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "steering-fatal-owner";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        let (event_tx, mut event_rx) = mpsc::channel(1);
        let (acknowledged_event_tx, _acknowledged_event_rx) = mpsc::channel(1);
        let (_state_tx, state_rx) = watch::channel(ConvState::Idle);
        manager.runtimes.write().await.insert(
            conversation_id.to_string(),
            ConversationHandle {
                event_tx: crate::runtime::ConversationEventSender::for_test_receiver(event_tx),
                acknowledged_event_tx:
                    crate::runtime::cancellation_inbox::AcknowledgedEventSender::for_test_receiver(
                        acknowledged_event_tx,
                    ),
                handoff_review_tx: None,
                turn_trigger: TurnTriggerSlot::default(),
                broadcast_tx: SseBroadcaster::new(SSE_BROADCAST_CAPACITY, 0)
                    .with_fatal_local_authority_fence(Arc::clone(
                        &manager.fatal_local_authority_fence,
                    )),
                identity: Arc::new(()),
                state_rx,
                startup_llm_recovery_ack: Arc::new(AsyncMutex::new(None)),
            },
        );
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .steering_enqueue_handle_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let enqueue = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .enqueue_steer_message(
                        conversation_id,
                        Event::SteerMessage {
                            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                            text: "fenced steer".to_string(),
                            llm_text: None,
                            images: Vec::new(),
                            files: Vec::new(),
                            message_id: "fenced-steer".to_string(),
                            user_agent: None,
                            skill_invocation: None,
                        },
                        "fenced-steer-fingerprint",
                    )
                    .await
            })
        };

        barrier.wait().await;
        manager.signal_fatal_local_authority("test_authority_boundary");
        assert_eq!(
            manager.fatal_local_authority_fence.owners_at_first_close(),
            Some(1)
        );
        barrier.wait().await;
        enqueue
            .await
            .expect("enqueue joins")
            .expect("admitted steering persistence and handoff settle");
        assert!(matches!(
            event_rx.try_recv(),
            Ok(Event::SteerMessage { ref message_id, .. }) if message_id == "fenced-steer"
        ));
        assert_eq!(
            manager
                .db()
                .get_steering_queue(conversation_id)
                .await
                .expect("durable queue")
                .iter()
                .map(|entry| entry.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["fenced-steer"]
        );
    }

    #[tokio::test]
    async fn steering_enqueue_revalidates_runtime_after_projection_wait() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(llm).await);
        let conversation_id = "steering-enqueue-handle-revalidation";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        let initial = manager
            .get_or_create(conversation_id)
            .await
            .expect("initial runtime");
        let mut events = initial.broadcast_tx.subscribe();

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .steering_enqueue_handle_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let enqueue = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .enqueue_steer_message(
                        conversation_id,
                        Event::SteerMessage {
                            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                            text: "survives eviction".to_string(),
                            llm_text: None,
                            images: Vec::new(),
                            files: Vec::new(),
                            message_id: "survives-eviction".to_string(),
                            user_agent: None,
                            skill_invocation: None,
                        },
                        "handle-revalidation-fingerprint",
                    )
                    .await
            })
        };

        barrier.wait().await;
        let projection_guard = manager.lock_steering_projection(conversation_id).await;
        barrier.wait().await;
        manager
            .evict_runtime(conversation_id, EvictionReason::SteeringReconciliation)
            .await;
        drop(projection_guard);

        enqueue
            .await
            .expect("enqueue joins")
            .expect("enqueue reaches the replacement runtime");
        let delivered = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let SseEvent::Message { message, .. } =
                    events.recv().await.expect("runtime event")
                {
                    if message.message_id == "survives-eviction" {
                        break;
                    }
                }
            }
        })
        .await;
        assert!(
            delivered.is_ok(),
            "replacement runtime must drain the steer"
        );
        let replacement = manager
            .try_get_handle(conversation_id)
            .await
            .expect("replacement runtime remains registered");
        assert!(!Arc::ptr_eq(&initial.identity, &replacement.identity));
        assert!(manager
            .db()
            .get_steering_queue(conversation_id)
            .await
            .expect("durable queue")
            .is_empty());
    }

    #[tokio::test]
    async fn steering_enqueue_stays_accepted_when_post_commit_reconstruction_fails() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "steering-enqueue-reconstruction-failure";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        let _acknowledged_event_rx =
            insert_acknowledged_idle_handle(&manager, conversation_id).await;
        let mut stale_events = manager
            .try_get_handle(conversation_id)
            .await
            .expect("closed runtime handle")
            .broadcast_tx
            .subscribe();

        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .runtime_materialization_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let enqueue = {
            let manager = Arc::clone(&manager);
            tokio::spawn(async move {
                manager
                    .enqueue_steer_message(
                        conversation_id,
                        Event::SteerMessage {
                            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                            text: "durably accepted".to_string(),
                            llm_text: None,
                            images: Vec::new(),
                            files: Vec::new(),
                            message_id: "accepted-before-reconstruction".to_string(),
                            user_agent: None,
                            skill_invocation: None,
                        },
                        "reconstruction-failure-fingerprint",
                    )
                    .await
            })
        };

        barrier.wait().await;
        sqlx::query(
            "UPDATE work_scopes
             SET cwd = ?1
             WHERE id = (
                 SELECT work_scope_id FROM conversations WHERE id = ?2
             )",
        )
        .bind("/definitely/missing/pr626-reconstruction")
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .expect("make replacement runtime construction fail");
        barrier.wait().await;

        tokio::time::timeout(std::time::Duration::from_secs(2), enqueue)
            .await
            .expect("enqueue must settle")
            .expect("enqueue task joins")
            .expect("durable admission remains successful");
        assert_eq!(
            manager
                .db()
                .get_steering_queue(conversation_id)
                .await
                .expect("durable queue")
                .iter()
                .map(|entry| entry.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["accepted-before-reconstruction"]
        );
        assert!(manager.try_get_handle(conversation_id).await.is_none());
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while let Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) =
                stale_events.recv().await
            {}
        })
        .await
        .expect("bounded retry failure must close the stale broadcaster");
    }

    #[tokio::test]
    async fn failed_steering_reconstruction_waits_for_concurrent_construction() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "steering-release-concurrent-construction";
        let stale_broadcaster = manager.conversation_broadcaster(conversation_id).await;
        let mut stale_events = stale_broadcaster.subscribe();
        let (result_tx, _result_rx) = watch::channel(None);
        manager.runtime_creations.lock().await.insert(
            conversation_id.to_string(),
            Arc::new(RuntimeMaterializationSlot {
                result_tx: result_tx.clone(),
                authority: std::sync::Mutex::new(RuntimeMaterializationAuthority {
                    inherited: None,
                    accepting_transfers: true,
                }),
            }),
        );

        let release = {
            let manager = Arc::clone(&manager);
            let stale_broadcaster = stale_broadcaster.clone();
            tokio::spawn(async move {
                manager
                    .release_failed_reconstruction_broadcaster(conversation_id, &stale_broadcaster)
                    .await
            })
        };
        tokio::task::yield_now().await;
        assert!(
            !release.is_finished(),
            "release responsibility must wait for the concurrent construction"
        );

        {
            let mut creations = manager.runtime_creations.lock().await;
            result_tx.send_replace(Some(Err("persistent construction failure".to_string())));
            creations.remove(conversation_id);
        }

        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), release)
                .await
                .expect("release must settle after construction failure")
                .expect("release task joins")
        );
        drop(stale_broadcaster);
        assert!(matches!(
            stale_events.recv().await,
            Err(tokio::sync::broadcast::error::RecvError::Closed)
        ));
    }

    #[tokio::test]
    async fn approval_reconstruction_failure_releases_reserved_stream() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "missing-approval-reconstruction";
        let reserved = manager.conversation_broadcaster(conversation_id).await;
        let mut events = reserved.subscribe();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            manager.schedule_runtime_recreation(conversation_id.to_string(), reserved),
        )
        .await
        .expect("bounded reconstruction must finish")
        .expect("reconstruction task joins");
        assert!(!manager
            .evicted_broadcasters
            .read()
            .await
            .contains_key(conversation_id));
        while events.try_recv().is_ok() {}
        assert!(matches!(
            events.try_recv(),
            Err(broadcast::error::TryRecvError::Closed)
        ));
    }

    #[tokio::test]
    async fn approval_reconstruction_preserves_reserved_stream_on_success() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "successful-approval-reconstruction";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .unwrap();
        let reserved = manager.conversation_broadcaster(conversation_id).await;
        manager
            .schedule_runtime_recreation(conversation_id.to_string(), reserved.clone())
            .await
            .unwrap();
        let live = manager
            .try_get_handle(conversation_id)
            .await
            .expect("rebuilt runtime");
        assert!(reserved.same_channel(&live.broadcast_tx));
        assert!(!manager
            .evicted_broadcasters
            .read()
            .await
            .contains_key(conversation_id));
    }

    #[tokio::test]
    async fn committed_steering_dispatch_failure_persists_error_without_provider_request() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "steering-post-commit-error";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        manager
            .db()
            .update_conversation_model_and_effort(
                conversation_id,
                "claude-sonnet-5",
                Some(phoenix_core::domain::llm_types::ModelEffort::High),
                ServiceTier::Standard,
                "anthropic",
            )
            .await
            .expect("persist unsupported effort");
        manager
            .db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    text: "accepted once".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "committed-steer".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "post-commit-fingerprint",
            )
            .await
            .expect("seed queue");

        assert_eq!(
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                manager.wake_deferred_steering(conversation_id),
            )
            .await
            .expect("wake settles")
            .expect("dispatch failure is typed"),
            SteeringWakeOutcome::DispatchFailed
        );
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(manager
            .db()
            .get_steering_queue(conversation_id)
            .await
            .expect("queue")
            .is_empty());
        assert_eq!(
            manager
                .db()
                .get_messages(conversation_id)
                .await
                .expect("messages")
                .iter()
                .filter(|message| message.message_id == "committed-steer")
                .count(),
            1
        );
        assert!(matches!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .expect("conversation")
                .state,
            ConvState::Error {
                error_kind: crate::db::ErrorKind::InvalidRequest,
                ..
            }
        ));
        assert!(manager.try_get_handle(conversation_id).await.is_some());
    }

    #[tokio::test]
    async fn steering_wake_does_not_claim_an_unrelated_dispatch_failure() {
        let manager = Arc::new(test_manager_with_failing_llm().await);
        let conversation_id = "steering-unrelated-dispatch-error";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        manager
            .get_or_create(conversation_id)
            .await
            .expect("start idle runtime");
        manager
            .send_event(
                conversation_id,
                Event::UserCancel {
                    reason: Some("startup readiness fence".to_string()),
                    cause: crate::state_machine::event::CancelCause::UserRequested,
                },
            )
            .await
            .expect("wait for runtime startup");
        manager
            .db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    text: "still pending".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "pending-steer".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "pending-steer-fingerprint",
            )
            .await
            .expect("seed queue after runtime startup");

        manager
            .send_event(
                conversation_id,
                Event::UserMessage {
                    text: "unrelated direct turn".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "unrelated-direct".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
            )
            .await
            .expect("settle unrelated dispatch failure");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if matches!(
                    manager.effective_conversation_state(conversation_id).await,
                    Some(ConvState::Error { .. })
                ) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("unrelated provider failure reaches Error");

        assert_eq!(
            manager
                .wake_deferred_steering(conversation_id)
                .await
                .expect("wake acknowledgement"),
            SteeringWakeOutcome::Conflict
        );
        assert_eq!(
            manager
                .db()
                .get_steering_queue(conversation_id)
                .await
                .expect("pending queue")
                .iter()
                .map(|entry| entry.message_id.as_str())
                .collect::<Vec<_>>(),
            vec!["pending-steer"]
        );
    }

    #[tokio::test]
    async fn startup_reconciles_legacy_half_committed_continuation_without_dup_message() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "legacy-half-commit";
        manager
            .db()
            .create_conversation(conversation_id, conversation_id, "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(
                conversation_id,
                &ConvState::AwaitingContinuation {
                    request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                        operation_id:
                            phoenix_core::domain::sm_state::LEGACY_CONTINUATION_OPERATION_ID
                                .to_string(),
                        rejected_tool_calls: Vec::new(),
                        attempt: 1,
                    },
                },
            )
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "existing-summary",
                conversation_id,
                &crate::db::MessageContent::continuation("exact persisted summary"),
                None,
                None,
            )
            .await
            .unwrap();

        assert_eq!(
            manager
                .reconcile_legacy_half_committed_continuations()
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            ConvState::ContextExhausted {
                summary: "exact persisted summary".to_string()
            }
        );
        assert_eq!(
            manager
                .db()
                .get_messages(conversation_id)
                .await
                .unwrap()
                .len(),
            1,
            "startup reconciliation must reuse the existing continuation message"
        );
        assert_eq!(
            manager
                .reconcile_legacy_half_committed_continuations()
                .await
                .unwrap(),
            0,
            "reconciliation must be idempotent once the state is finalized"
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn startup_materializes_persisted_continuation_operations() {
        let manager = Arc::new(test_manager().await);
        for (id, state) in [
            (
                "awaiting-continuation",
                ConvState::AwaitingContinuation {
                    request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                        operation_id: "op-awaiting".to_string(),
                        rejected_tool_calls: Vec::new(),
                        attempt: phoenix_core::domain::retry_policy::GENERIC_MAX_ATTEMPTS,
                    },
                },
            ),
            (
                "recoverable-continuation",
                ConvState::RecoverableContinuationFailure {
                    failure: phoenix_core::domain::sm_state::RecoverableContinuationFailure {
                        request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                            operation_id: "op-recoverable".to_string(),
                            rejected_tool_calls: Vec::new(),
                            attempt: 1,
                        },
                        error_kind: crate::db::ErrorKind::ServerError,
                        message: "summary failed".to_string(),
                    },
                },
            ),
            (
                "awaiting-continuation-auth",
                ConvState::AwaitingRecovery {
                    message: "authentication required".to_string(),
                    error_kind: crate::db::ErrorKind::Auth,
                    recovery_kind: phoenix_core::domain::sm_state::RecoveryKind::Credential,
                    resume:
                        phoenix_core::domain::sm_state::RecoveryResumeTarget::ContinuationSummary {
                            request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                                operation_id: "op-auth".to_string(),
                                rejected_tool_calls: Vec::new(),
                                attempt: 2,
                            },
                        },
                },
            ),
            (
                "ordinary-overload",
                ConvState::ServerOverloadRetrying {
                    retry: phoenix_core::domain::sm_state::ServerOverloadRetry {
                        target: phoenix_core::domain::sm_state::ServerOverloadTarget::Ordinary,
                        phase: phoenix_core::domain::sm_state::ServerOverloadPhase::Waiting {
                            retry_at: Utc::now() + chrono::Duration::minutes(1),
                        },
                        attempt: 2,
                        started_at: Utc::now(),
                        deadline_at: Utc::now() + chrono::Duration::minutes(2),
                        logical_request_id: "logical-request".to_string(),
                        model_id: "test-model".to_string(),
                    },
                },
            ),
            (
                "continuation-overload",
                ConvState::ServerOverloadRetrying {
                    retry: phoenix_core::domain::sm_state::ServerOverloadRetry {
                        target:
                            phoenix_core::domain::sm_state::ServerOverloadTarget::Continuation {
                                operation_id: "op-overload".to_string(),
                                rejected_tool_calls: Vec::new(),
                            },
                        phase: phoenix_core::domain::sm_state::ServerOverloadPhase::Waiting {
                            retry_at: Utc::now() + chrono::Duration::minutes(1),
                        },
                        attempt: 2,
                        started_at: Utc::now(),
                        deadline_at: Utc::now() + chrono::Duration::minutes(2),
                        logical_request_id: "logical-request".to_string(),
                        model_id: "test-model".to_string(),
                    },
                },
            ),
            (
                "ordinary-overload-auth",
                ConvState::AwaitingRecovery {
                    message: "authentication required".to_string(),
                    error_kind: crate::db::ErrorKind::Auth,
                    recovery_kind: phoenix_core::domain::sm_state::RecoveryKind::Credential,
                    resume:
                        phoenix_core::domain::sm_state::RecoveryResumeTarget::ServerOverloadRetry {
                            retry: phoenix_core::domain::sm_state::ServerOverloadRetry {
                                target:
                                    phoenix_core::domain::sm_state::ServerOverloadTarget::Ordinary,
                                phase:
                                    phoenix_core::domain::sm_state::ServerOverloadPhase::InFlight,
                                attempt: 3,
                                started_at: Utc::now(),
                                deadline_at: Utc::now() + chrono::Duration::minutes(2),
                                logical_request_id: "logical-request".to_string(),
                                model_id: "test-model".to_string(),
                            },
                        },
                },
            ),
            (
                "continuation-overload-auth",
                ConvState::AwaitingRecovery {
                    message: "authentication required".to_string(),
                    error_kind: crate::db::ErrorKind::Auth,
                    recovery_kind: phoenix_core::domain::sm_state::RecoveryKind::Credential,
                    resume:
                        phoenix_core::domain::sm_state::RecoveryResumeTarget::ServerOverloadRetry {
                            retry: phoenix_core::domain::sm_state::ServerOverloadRetry {
                                target:
                                    phoenix_core::domain::sm_state::ServerOverloadTarget::Continuation {
                                        operation_id: "op-overload-auth".to_string(),
                                        rejected_tool_calls: Vec::new(),
                                    },
                                phase:
                                    phoenix_core::domain::sm_state::ServerOverloadPhase::InFlight,
                                attempt: 3,
                                started_at: Utc::now(),
                                deadline_at: Utc::now() + chrono::Duration::minutes(2),
                                logical_request_id: "logical-request".to_string(),
                                model_id: "test-model".to_string(),
                            },
                        },
                },
            ),
        ] {
            manager
                .db()
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
            manager
                .db()
                .update_conversation_state(id, &state)
                .await
                .unwrap();
        }
        manager
            .db()
            .create_conversation("idle", "idle", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .create_conversation(
                "legacy-conversation-turn-recovery",
                "legacy-conversation-turn-recovery",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(
                "legacy-conversation-turn-recovery",
                &ConvState::AwaitingRecovery {
                    message: "authentication required".to_string(),
                    error_kind: crate::db::ErrorKind::Auth,
                    recovery_kind: phoenix_core::domain::sm_state::RecoveryKind::Credential,
                    resume: phoenix_core::domain::sm_state::RecoveryResumeTarget::ConversationTurn,
                },
            )
            .await
            .unwrap();
        let coordinator = manager
            .db()
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(
                &coordinator.id,
                &ConvState::AwaitingContinuation {
                    request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                        operation_id: "op-coordinator".to_string(),
                        rejected_tool_calls: Vec::new(),
                        attempt: phoenix_core::domain::retry_policy::GENERIC_MAX_ATTEMPTS,
                    },
                },
            )
            .await
            .unwrap();

        assert_eq!(manager.resume_pending_continuations().await.unwrap(), 8);
        for (id, operation_id) in [
            ("awaiting-continuation", "op-awaiting"),
            (coordinator.id.as_str(), "op-coordinator"),
        ] {
            let mut state_rx = manager
                .runtimes
                .read()
                .await
                .get(id)
                .expect("startup materializes the continuation owner")
                .state_rx
                .clone();
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                loop {
                    if matches!(
                        &*state_rx.borrow_and_update(),
                        ConvState::RecoverableContinuationFailure { failure }
                            if failure.request.operation_id == operation_id
                    ) {
                        break;
                    }
                    state_rx
                        .changed()
                        .await
                        .expect("continuation owner survives until failure settlement");
                }
            })
            .await
            .expect("startup continuation durably settles its unavailable route");
            let ConvState::RecoverableContinuationFailure { failure } =
                manager.db().get_conversation(id).await.unwrap().state
            else {
                panic!("startup must durably preserve the failed continuation operation");
            };
            assert_eq!(failure.request.operation_id, operation_id);
            assert_eq!(failure.error_kind, crate::db::ErrorKind::Network);
            assert_eq!(
                failure.request.attempt,
                phoenix_core::domain::retry_policy::GENERIC_MAX_ATTEMPTS
            );
            assert!(
                failure
                    .message
                    .contains("is unavailable through its selected connection"),
                "{failure:?}"
            );
        }
        let runtimes = manager.runtimes.read().await;
        assert!(runtimes.contains_key("awaiting-continuation"));
        assert!(runtimes.contains_key("recoverable-continuation"));
        assert!(runtimes.contains_key("awaiting-continuation-auth"));
        assert!(runtimes.contains_key("ordinary-overload"));
        assert!(runtimes.contains_key("continuation-overload"));
        let ordinary_overload_auth_tx = runtimes
            .get("ordinary-overload-auth")
            .expect("ordinary overload recovery is materialized")
            .event_tx
            .clone();
        let continuation_overload_auth_tx = runtimes
            .get("continuation-overload-auth")
            .expect("continuation overload recovery is materialized")
            .event_tx
            .clone();
        assert!(runtimes.contains_key(&coordinator.id));
        assert!(!runtimes.contains_key("idle"));
        assert!(!runtimes.contains_key("legacy-conversation-turn-recovery"));
        let materialized_count = runtimes.len();
        drop(runtimes);

        manager.resume_pending_continuations().await.unwrap();
        let runtimes = manager.runtimes.read().await;
        assert_eq!(
            runtimes.len(),
            materialized_count,
            "runtime keys changed: {:?}",
            runtimes.keys().collect::<Vec<_>>()
        );
        assert!(ordinary_overload_auth_tx.same_channel(
            &runtimes
                .get("ordinary-overload-auth")
                .expect("ordinary overload recovery remains materialized once")
                .event_tx
        ));
        assert!(continuation_overload_auth_tx.same_channel(
            &runtimes
                .get("continuation-overload-auth")
                .expect("continuation overload recovery remains materialized once")
                .event_tx
        ));
    }

    #[tokio::test]
    async fn continuation_retry_rejects_unchanged_capacity_conflict() {
        let manager = Arc::new(test_manager().await);
        let id = "fixed-capacity-admission";
        manager
            .db()
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(
                id,
                &ConvState::RecoverableContinuationFailure {
                    failure: phoenix_core::domain::sm_state::RecoverableContinuationFailure {
                        request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                            operation_id: "fixed".to_string(),
                            rejected_tool_calls: vec![],
                            attempt: 1,
                        },
                        error_kind: crate::db::ErrorKind::ContextCapacityConflict,
                        message: "cannot fit".to_string(),
                    },
                },
            )
            .await
            .unwrap();
        assert!(manager
            .admit_continuation_retry(id, "fixed".to_string())
            .await
            .unwrap_err()
            .contains("cannot fit unchanged"));
        assert!(matches!(
            manager.db().get_conversation(id).await.unwrap().state,
            ConvState::RecoverableContinuationFailure { .. }
        ));
    }

    #[tokio::test]
    async fn continuation_regeneration_rejects_existing_successor() {
        let manager = Arc::new(test_manager().await);
        let id = "successor-recovery-admission";
        manager
            .db()
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(
                id,
                &ConvState::ContextExhausted {
                    summary: "legacy".to_string(),
                },
            )
            .await
            .unwrap();
        manager.db().continue_conversation(id).await.unwrap();
        assert!(manager
            .admit_continuation_retry(id, "new".to_string())
            .await
            .unwrap_err()
            .contains("successor"));
        assert!(matches!(
            manager.db().get_conversation(id).await.unwrap().state,
            ConvState::ContextExhausted { .. }
        ));
    }

    #[tokio::test]
    async fn continuation_retry_admission_waits_for_executor_acknowledgement() {
        let conversation_id = "retry-admission";
        let db = crate::db::Database::open_in_memory().await.expect("db");
        let llm = Arc::new(PersistedStateRecordingLlm {
            db: db.clone(),
            conversation_id: conversation_id.to_string(),
            observed_state: std::sync::Mutex::new(None),
            entered: Notify::new(),
            release: Notify::new(),
        });
        let manager = Arc::new(RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::for_test_with_sonnet(llm.clone())),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        ));
        let request = phoenix_core::domain::sm_state::ContinuationSummaryRequest {
            operation_id: "retry-operation".to_string(),
            rejected_tool_calls: Vec::new(),
            attempt: 1,
        };
        let recoverable = ConvState::RecoverableContinuationFailure {
            failure: phoenix_core::domain::sm_state::RecoverableContinuationFailure {
                request: request.clone(),
                error_kind: crate::db::ErrorKind::ServerError,
                message: "summary failed".to_string(),
            },
        };
        manager
            .db()
            .create_conversation(conversation_id, conversation_id, "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(conversation_id, &recoverable)
            .await
            .unwrap();
        let handle = manager.get_or_create(conversation_id).await.unwrap();
        let mut state_rx = handle.state_rx.clone();

        manager
            .admit_continuation_retry(conversation_id, request.operation_id.clone())
            .await
            .unwrap();
        state_rx.changed().await.unwrap();
        let observed = state_rx.borrow().clone();
        let accepted_request = match &observed {
            ConvState::AwaitingContinuation { request } => request,
            other => panic!("retry admission must retain its operation: {other:?}"),
        };
        assert_eq!(accepted_request.operation_id, request.operation_id);
        assert_eq!(accepted_request.attempt, 2);
        assert_eq!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            observed
        );
        tokio::time::timeout(std::time::Duration::from_secs(30), llm.entered.notified())
            .await
            .expect("admitted continuation reaches provider");
        assert_eq!(
            llm.observed_state
                .lock()
                .expect("observed state lock")
                .as_ref(),
            Some(&observed)
        );
        llm.release.notify_one();
    }

    #[tokio::test]
    async fn browser_retirement_fences_late_bash_spawn_admission() {
        let mgr = test_manager().await;
        let scope_id = phoenix_core::work_scope::WorkScopeId::parse("retired-browser-scope")
            .expect("scope id");
        sqlx::query(
            "INSERT INTO work_scopes
             (id, authority_kind, lifecycle, environment_kind, cwd, created_at, updated_at)
             VALUES (?1, 'work', 'active', 'unowned_cwd', '/tmp', datetime('now'), datetime('now'))",
        )
        .bind(scope_id.as_str())
        .execute(mgr.db().pool())
        .await
        .expect("insert active scope");
        let scope = ResourceScopeKey::Work(scope_id.clone());

        mgr.retire_scope_after_browser_teardown(&scope).await;

        let lifecycle: String =
            sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                .bind(scope_id.as_str())
                .fetch_one(mgr.db().pool())
                .await
                .expect("read lifecycle");
        assert_eq!(lifecycle, "retired");
        assert!(matches!(
            mgr.bash_handles().reserve_spawn(&scope).await,
            Err(phoenix_tools::bash::registry::BashHandleError::SpawnFenced)
        ));
    }

    #[tokio::test]
    async fn browser_retirement_waits_for_pending_launch_and_rejects_uncertainty() {
        for unregistered in [false, true] {
            let mgr = test_manager().await;
            let scope_id = phoenix_core::work_scope::WorkScopeId::parse("pending-browser-scope")
                .expect("scope id");
            sqlx::query(
                "INSERT INTO work_scopes
                 (id, authority_kind, lifecycle, environment_kind, cwd, created_at, updated_at)
                 VALUES (?1, 'work', 'active', 'unowned_cwd', '/tmp', datetime('now'), datetime('now'))",
            )
            .bind(scope_id.as_str())
            .execute(mgr.db().pool())
            .await
            .expect("insert active scope");
            let scope = ResourceScopeKey::Work(scope_id.clone());
            let mut reservation = mgr.bash_handles().reserve_spawn(&scope).await.unwrap();
            let retirement = mgr.retire_scope_after_browser_teardown(&scope);
            tokio::pin!(retirement);

            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut retirement,)
                    .await
                    .is_err()
            );
            let lifecycle: String =
                sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                    .bind(scope_id.as_str())
                    .fetch_one(mgr.db().pool())
                    .await
                    .unwrap();
            assert_eq!(
                lifecycle, "active",
                "pending launch must block DB retirement"
            );
            assert!(matches!(
                mgr.bash_handles().reserve_spawn(&scope).await,
                Err(phoenix_tools::bash::registry::BashHandleError::SpawnFenced)
            ));

            if unregistered {
                reservation.mark_unregistered();
            }
            drop(reservation);
            tokio::time::timeout(std::time::Duration::from_secs(2), &mut retirement)
                .await
                .expect("settled launch must release retirement waiter");
            // Exercise a later browser edge after the reservation has already settled.
            mgr.retire_scope_after_browser_teardown(&scope).await;
            let lifecycle: String =
                sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                    .bind(scope_id.as_str())
                    .fetch_one(mgr.db().pool())
                    .await
                    .unwrap();
            assert_eq!(lifecycle, if unregistered { "active" } else { "retired" });
            assert!(matches!(
                mgr.bash_handles().reserve_spawn(&scope).await,
                Err(phoenix_tools::bash::registry::BashHandleError::SpawnFenced)
            ));
        }
    }

    #[tokio::test]
    async fn browser_retirement_reopens_admission_when_database_rejects_retirement() {
        for database_error in [false, true] {
            let mgr = test_manager().await;
            let scope_id = if database_error {
                let scope_id =
                    phoenix_core::work_scope::WorkScopeId::parse("db-error-browser-scope")
                        .expect("scope id");
                sqlx::query(
                    "INSERT INTO work_scopes
                     (id, authority_kind, lifecycle, environment_kind, cwd, created_at, updated_at)
                     VALUES (?1, 'work', 'active', 'unowned_cwd', '/tmp', datetime('now'), datetime('now'))",
                )
                .bind(scope_id.as_str())
                .execute(mgr.db().pool())
                .await
                .unwrap();
                sqlx::query(
                    "CREATE TRIGGER reject_browser_retirement
                     BEFORE UPDATE OF lifecycle ON work_scopes
                     WHEN NEW.lifecycle = 'retired'
                     BEGIN SELECT RAISE(ABORT, 'injected retirement failure'); END",
                )
                .execute(mgr.db().pool())
                .await
                .unwrap();
                scope_id
            } else {
                mgr.db()
                    .initialize_coordinator_work_scope("/tmp")
                    .await
                    .unwrap()
                    .work_scope_id
            };
            let scope = ResourceScopeKey::Work(scope_id.clone());

            mgr.retire_scope_after_browser_teardown(&scope).await;

            let lifecycle: String =
                sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                    .bind(scope_id.as_str())
                    .fetch_one(mgr.db().pool())
                    .await
                    .unwrap();
            assert_eq!(lifecycle, "active");
            let reservation = mgr.bash_handles().reserve_spawn(&scope).await;
            assert!(
                reservation.is_ok(),
                "DB rejection must reopen its own fence"
            );
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn browser_retirement_preserves_existing_retirement_permit() {
        use phoenix_tools::bash::{
            handle::{FinalCause, Handle, HandleId},
            registry::{BashHandleError, BashRetirementOutcome},
            ring::RING_BUFFER_BYTES,
        };

        for database_error in [false, true] {
            for cancel in [false, true] {
                let mgr = test_manager().await;
                let scope_id = if database_error {
                    let scope_id =
                        phoenix_core::work_scope::WorkScopeId::parse("held-browser-scope").unwrap();
                    sqlx::query(
                        "INSERT INTO work_scopes
                         (id, authority_kind, lifecycle, environment_kind, cwd, created_at, updated_at)
                         VALUES (?1, 'work', 'active', 'unowned_cwd', '/tmp', datetime('now'), datetime('now'))",
                    )
                    .bind(scope_id.as_str())
                    .execute(mgr.db().pool())
                    .await
                    .unwrap();
                    sqlx::query(
                        "CREATE TRIGGER reject_held_browser_retirement
                         BEFORE UPDATE OF lifecycle ON work_scopes
                         WHEN NEW.lifecycle = 'retired'
                         BEGIN SELECT RAISE(ABORT, 'injected retirement failure'); END",
                    )
                    .execute(mgr.db().pool())
                    .await
                    .unwrap();
                    scope_id
                } else {
                    mgr.db()
                        .initialize_coordinator_work_scope("/tmp")
                        .await
                        .unwrap()
                        .work_scope_id
                };
                let scope = ResourceScopeKey::Work(scope_id.clone());
                let handle = Handle::new_live(
                    scope.clone(),
                    HandleId::new("held-by-retirement"),
                    "held command".into(),
                    None,
                    "/tmp".into(),
                    12345,
                    12345,
                    RING_BUFFER_BYTES,
                );
                if !cancel {
                    handle
                        .transition_to_terminal(
                            FinalCause::Exited { exit_code: Some(0) },
                            std::time::Duration::ZERO,
                            std::time::SystemTime::now(),
                            0,
                        )
                        .await;
                }
                mgr.bash_handles()
                    .register_existing_handle(&scope, Arc::clone(&handle))
                    .await;
                let permit = mgr.bash_handles().begin_retirement(&scope).await;
                assert!(mgr.bash_handles().owner_handles(&scope).await.is_empty());
                assert!(mgr
                    .bash_handles()
                    .get_by_id(&handle.handle_id)
                    .await
                    .is_none());
                assert_eq!(permit.exact_process_groups.len(), usize::from(cancel));

                mgr.retire_scope_after_browser_teardown(&scope).await;
                mgr.retire_scope_after_browser_teardown(&scope).await;

                let lifecycle: String =
                    sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                        .bind(scope_id.as_str())
                        .fetch_one(mgr.db().pool())
                        .await
                        .unwrap();
                assert_eq!(lifecycle, "active");
                assert!(matches!(
                    mgr.bash_handles().reserve_spawn(&scope).await,
                    Err(BashHandleError::SpawnFenced)
                ));
                if cancel {
                    mgr.bash_handles().cancel_retirement(permit).await;
                    let restored = mgr
                        .bash_handles()
                        .get_by_id(&handle.handle_id)
                        .await
                        .unwrap();
                    assert!(Arc::ptr_eq(&restored.handle, &handle));
                    assert!(restored.handle.state().await.is_live());
                    assert!(mgr.bash_handles().reserve_spawn(&scope).await.is_ok());
                } else {
                    let outcome = mgr.bash_handles().complete_retirement(&permit).await;
                    assert!(matches!(outcome, BashRetirementOutcome::Retired(_)));
                    assert_eq!(
                        outcome.report().teardown_generation,
                        Some(permit.generation())
                    );
                    assert!(matches!(
                        mgr.bash_handles().reserve_spawn(&scope).await,
                        Err(BashHandleError::SpawnFenced)
                    ));
                }
            }
        }
    }

    #[tokio::test]
    async fn browser_retirement_is_rejected_after_fatal_closure() {
        let mgr = test_manager().await;
        let scope_id =
            phoenix_core::work_scope::WorkScopeId::parse("closed-browser-scope").expect("scope id");
        sqlx::query(
            "INSERT INTO work_scopes
             (id, authority_kind, lifecycle, environment_kind, cwd, created_at, updated_at)
             VALUES (?1, 'work', 'active', 'unowned_cwd', '/tmp', datetime('now'), datetime('now'))",
        )
        .bind(scope_id.as_str())
        .execute(mgr.db().pool())
        .await
        .expect("insert active scope");
        let scope = ResourceScopeKey::Work(scope_id.clone());
        mgr.signal_fatal_local_authority("test_browser_retirement");

        mgr.retire_scope_after_browser_teardown(&scope).await;

        let lifecycle: String =
            sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                .bind(scope_id.as_str())
                .fetch_one(mgr.db().pool())
                .await
                .expect("read lifecycle");
        assert_eq!(lifecycle, "active");
    }

    #[tokio::test]
    async fn admitted_browser_retirement_remains_owned_until_settlement() {
        let mgr = Arc::new(test_manager().await);
        let scope_id = phoenix_core::work_scope::WorkScopeId::parse("admitted-browser-scope")
            .expect("scope id");
        sqlx::query(
            "INSERT INTO work_scopes
             (id, authority_kind, lifecycle, environment_kind, cwd, created_at, updated_at)
             VALUES (?1, 'work', 'active', 'unowned_cwd', '/tmp', datetime('now'), datetime('now'))",
        )
        .bind(scope_id.as_str())
        .execute(mgr.db().pool())
        .await
        .expect("insert active scope");
        let scope = ResourceScopeKey::Work(scope_id.clone());
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        *mgr.browser_retirement_barrier.lock().await = Some(Arc::clone(&barrier));
        let retirement = {
            let mgr = Arc::clone(&mgr);
            let scope = scope.clone();
            tokio::spawn(async move { mgr.retire_scope_after_browser_teardown(&scope).await })
        };

        barrier.wait().await;
        mgr.signal_fatal_local_authority("test_browser_retirement");
        assert_eq!(
            mgr.fatal_local_authority_fence.owners_at_first_close(),
            Some(1)
        );
        barrier.wait().await;
        retirement.await.unwrap();

        let lifecycle: String =
            sqlx::query_scalar("SELECT lifecycle FROM work_scopes WHERE id = ?1")
                .bind(scope_id.as_str())
                .fetch_one(mgr.db().pool())
                .await
                .expect("read lifecycle");
        assert_eq!(lifecycle, "retired");
    }

    /// Register a lingering runtime handle for `conv_id` without spawning a
    /// real conversation runtime — mirrors the handle the executor inserts.
    async fn register_lingering_handle(mgr: &RuntimeManager, conv_id: &str) {
        let (event_tx, _event_rx) = mpsc::channel(1);
        let (acknowledged_event_tx, _acknowledged_event_rx) = mpsc::channel(1);
        let (_state_tx, state_rx) = watch::channel(ConvState::Idle);
        mgr.runtimes.write().await.insert(
            conv_id.to_string(),
            ConversationHandle {
                event_tx: crate::runtime::ConversationEventSender::for_test_receiver(event_tx),
                acknowledged_event_tx:
                    crate::runtime::cancellation_inbox::AcknowledgedEventSender::for_test_receiver(
                        acknowledged_event_tx,
                    ),
                handoff_review_tx: None,
                turn_trigger: TurnTriggerSlot::default(),
                broadcast_tx: SseBroadcaster::new(SSE_BROADCAST_CAPACITY, 0),
                identity: Arc::new(()),
                state_rx,
                startup_llm_recovery_ack: Arc::new(AsyncMutex::new(None)),
            },
        );
    }

    #[tokio::test]
    async fn non_terminal_unarchived_conversation_counts_as_live() {
        let mgr = test_manager().await;
        mgr.db()
            .create_conversation("conv-live", "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        register_lingering_handle(&mgr, "conv-live").await;

        let scope = conversation_scope(&mgr, "conv-live").await;
        assert!(
            mgr.scope_has_live_conversation(&scope).await.unwrap(),
            "a non-terminal, unarchived owner with a live handle is live"
        );
    }

    #[tokio::test]
    async fn handleless_conversation_reuses_manager_owned_broadcaster() {
        let mgr = test_manager().await;
        let first = mgr.conversation_broadcaster("invalid-cwd-shell").await;
        let mut receiver = first.subscribe();
        let second = mgr.conversation_broadcaster("invalid-cwd-shell").await;

        mgr.publish_continuation_link("invalid-cwd-shell", "successor")
            .await;
        assert!(matches!(
            receiver.try_recv().unwrap(),
            SseEvent::ConversationUpdate { update, .. }
                if update.continued_in_conv_id.as_deref() == Some("successor")
        ));

        let idle = ConvState::Idle;
        second
            .send_seq(|seq| SseEvent::StateChange {
                sequence_id: seq,
                presentation_mode: idle.presentation_mode().to_string(),
                state: idle.clone(),
                state_updated_at: Utc::now(),
            })
            .expect("shared channel has receiver");
        assert!(matches!(
            receiver.recv().await.unwrap(),
            SseEvent::StateChange {
                state: ConvState::Idle,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn existing_broadcaster_lookup_holds_materialization_fence() {
        let mgr = test_manager().await;
        let first = mgr.conversation_broadcaster("lookup-fence").await;
        let reservations = mgr.evicted_broadcasters.write().await;
        let lookup = mgr.existing_conversation_broadcaster("lookup-fence");
        tokio::pin!(lookup);
        tokio::select! {
            biased;
            _ = &mut lookup => panic!("lookup must wait for reservations"),
            () = std::future::ready(()) => {}
        }
        assert!(mgr.runtimes.try_write().is_err());
        drop(reservations);
        assert!(first.same_channel(&lookup.await.unwrap()));
    }

    #[tokio::test]
    async fn concurrent_runtime_callers_share_one_materialization_result() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "single-flight-invalid-cwd";
        mgr.db()
            .create_conversation(conversation_id, "slug", "", true, None, None)
            .await
            .expect("create");

        let first = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };
        let second = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };

        let Err(first_error) = first.await.expect("first caller joins") else {
            panic!("invalid cwd unexpectedly materialized");
        };
        let Err(second_error) = second.await.expect("second caller joins") else {
            panic!("invalid cwd unexpectedly materialized");
        };
        assert_eq!(first_error, second_error);
        assert!(mgr.runtime_creations.lock().await.is_empty());
    }

    #[tokio::test]
    async fn concurrent_materialization_failure_broadcasts_one_error() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "single-flight-one-error";
        let broadcaster = mgr.conversation_broadcaster(conversation_id).await;
        let mut receiver = broadcaster.subscribe();
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        mgr.runtime_materialization_panics
            .lock()
            .await
            .insert(conversation_id.to_string());

        let first = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };
        let second = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };
        assert!(first.await.expect("first caller joins").is_err());
        assert!(second.await.expect("second caller joins").is_err());

        let first_event = receiver.try_recv();
        assert!(
            matches!(first_event, Ok(SseEvent::Error { .. })),
            "expected one materialization error event, got {first_event:?}"
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn panicked_runtime_materialization_seals_before_authority_retry() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "single-flight-panic-retry";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        mgr.runtime_materialization_panics
            .lock()
            .await
            .insert(conversation_id.to_string());
        let inherited_owner = mgr.acquire_local_authority_pass().unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        *mgr.runtime_result_fixed_barrier.lock().await = Some(Arc::clone(&barrier));
        let ordinary = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };
        barrier.wait().await;
        let inherited = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move {
                mgr.get_or_create_with_authority(conversation_id, inherited_owner)
                    .await
            })
        };
        tokio::task::yield_now().await;
        barrier.wait().await;

        let Err(error) = ordinary.await.unwrap() else {
            panic!("panicked ordinary materialization unexpectedly succeeded");
        };
        assert!(error.contains("runtime materialization task failed"));
        inherited.await.unwrap().unwrap();
        assert!(mgr.runtime_creations.lock().await.is_empty());
    }

    #[tokio::test]
    async fn recovery_system_marker_is_persisted_and_broadcast_with_one_sequence() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "recovery-marker-broadcast";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        let broadcaster = mgr.conversation_broadcaster(conversation_id).await;
        let mut receiver = broadcaster.subscribe();

        let mut admitted = mgr.acquire_local_authority_pass().unwrap();
        mgr.persist_and_broadcast_system_message(
            &mut admitted,
            &broadcaster,
            conversation_id,
            "recovery marker".to_string(),
        )
        .await
        .expect("persist and broadcast marker");

        let SseEvent::Message { message, .. } = receiver.try_recv().expect("message broadcast")
        else {
            panic!("expected persisted message event");
        };
        let persisted = mgr
            .db()
            .get_messages(conversation_id)
            .await
            .expect("messages");
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].message_id, message.message_id);
        assert_eq!(persisted[0].sequence_id, message.sequence_id);
        let next_sequence = broadcaster.next_seq();
        assert!(next_sequence > message.sequence_id);
    }

    #[tokio::test]
    async fn reserved_broadcaster_stays_reachable_during_materialization() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "materialization-reachable-broadcaster";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        mgr.runtime_materialization_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));

        let materialization = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };
        barrier.wait().await;
        let first = mgr.conversation_broadcaster(conversation_id).await;
        let second = mgr.conversation_broadcaster(conversation_id).await;
        assert!(first.same_channel(&second));
        barrier.wait().await;

        let handle = materialization
            .await
            .expect("materialization joins")
            .expect("materialization succeeds");
        assert!(first.same_channel(&handle.broadcast_tx));
    }

    #[tokio::test]
    async fn coordinator_language_refuses_in_flight_materialization() {
        use phoenix_core::llm_language::LlmLanguage;
        let mgr = Arc::new(test_manager().await);
        let home = tempfile::tempdir().unwrap();
        mgr.db()
            .initialize_coordinator_work_scope(home.path().to_str().unwrap())
            .await
            .unwrap();
        let coordinator = mgr
            .db()
            .get_or_create_coordinator(None, LlmLanguage::Caveman)
            .await
            .unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        mgr.runtime_materialization_barriers
            .lock()
            .await
            .insert(coordinator.id.clone(), Arc::clone(&barrier));
        let materialization = {
            let mgr = Arc::clone(&mgr);
            let id = coordinator.id.clone();
            tokio::spawn(async move { mgr.get_or_create(&id).await })
        };
        barrier.wait().await;
        assert!(!mgr
            .change_idle_coordinator_language(&coordinator.id, LlmLanguage::Adhd)
            .await
            .unwrap());
        assert_eq!(
            mgr.db()
                .get_conversation(&coordinator.id)
                .await
                .unwrap()
                .llm_language,
            LlmLanguage::Caveman
        );
        barrier.wait().await;
        materialization.await.unwrap().unwrap();
        assert!(mgr
            .change_idle_coordinator_language(&coordinator.id, LlmLanguage::Adhd)
            .await
            .unwrap());
        assert!(mgr.try_get_handle(&coordinator.id).await.is_none());
    }

    #[tokio::test]
    async fn send_waits_for_recovery_publication_before_classifying_new_turn() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "send-during-recovery-publication";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        manager
            .db()
            .add_message(
                "interrupted-user",
                conversation_id,
                &crate::db::MessageContent::user("resume interrupted work"),
                None,
                None,
            )
            .await
            .expect("seed interrupted transcript");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        manager
            .runtime_materialization_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let send = {
            let service = crate::send_chat_service::SendChatApplicationService::new(
                manager.db().clone(),
                Arc::clone(&manager),
            );
            tokio::spawn(async move {
                service
                    .send(crate::send_chat_service::SendChatRequest {
                        origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                        conversation_id: conversation_id.to_string(),
                        text: "new message during recovery".to_string(),
                        message_id: "new-message".to_string(),
                        images: Vec::new(),
                        files: Vec::new(),
                        user_agent: None,
                        expansion_policy:
                            crate::send_chat_service::MessageExpansionPolicy::LiteralText,
                    })
                    .await
            })
        };
        barrier.wait().await;

        let repository = manager.db().workflow_repository();
        assert!(repository
            .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
                conversation_id.to_string(),
            ))
            .await
            .expect("load turn while materialization is blocked")
            .is_none());
        assert!(manager.try_get_handle(conversation_id).await.is_none());
        assert!(!send.is_finished());
        barrier.wait().await;

        assert_eq!(
            send.await.expect("send task joins").expect("send succeeds"),
            crate::send_chat_service::SendChatOutcome::Delivered
        );
        assert!(manager.try_get_handle(conversation_id).await.is_some());
    }

    #[tokio::test]
    async fn authority_arriving_after_worker_result_retries_failed_slot() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "fixed-result-materialization-authority";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        let inherited_owner = mgr.acquire_local_authority_pass().unwrap();
        mgr.signal_fatal_local_authority("test_fixed_result_materialization");
        let result_barrier = Arc::new(tokio::sync::Barrier::new(2));
        *mgr.runtime_result_fixed_barrier.lock().await = Some(Arc::clone(&result_barrier));
        let ordinary = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create_inner(conversation_id, None).await })
        };
        result_barrier.wait().await;
        let inherited = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move {
                mgr.get_or_create_with_authority(conversation_id, inherited_owner)
                    .await
            })
        };
        tokio::task::yield_now().await;
        result_barrier.wait().await;

        assert!(ordinary.await.unwrap().is_err());
        inherited.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn authority_arriving_after_final_checkpoint_retries_failed_slot() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "sealed-materialization-authority";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        let sealed_barrier = Arc::new(tokio::sync::Barrier::new(2));
        *mgr.runtime_authority_sealed_barrier.lock().await = Some(Arc::clone(&sealed_barrier));
        let ordinary = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };
        sealed_barrier.wait().await;
        let authority = mgr.acquire_local_authority_pass().unwrap();
        mgr.signal_fatal_local_authority("test_sealed_materialization");
        let inherited = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move {
                mgr.get_or_create_with_authority(conversation_id, authority)
                    .await
            })
        };
        tokio::task::yield_now().await;
        sealed_barrier.wait().await;

        assert!(ordinary.await.unwrap().is_err());
        inherited.await.unwrap().unwrap();
        assert!(!mgr
            .runtime_creations
            .lock()
            .await
            .contains_key(conversation_id));
    }

    #[tokio::test]
    async fn late_inherited_authority_transfers_into_existing_materialization() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "late-inherited-materialization-authority";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        mgr.runtime_materialization_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let ordinary = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };
        barrier.wait().await;
        let authority = mgr.acquire_local_authority_pass().unwrap();
        let transfer_barrier = Arc::new(tokio::sync::Barrier::new(2));
        *mgr.runtime_authority_transfer_barrier.lock().await = Some(Arc::clone(&transfer_barrier));
        let inherited = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move {
                mgr.get_or_create_with_authority(conversation_id, authority)
                    .await
            })
        };
        transfer_barrier.wait().await;

        mgr.signal_fatal_local_authority("test_late_inherited_materialization");
        assert_eq!(
            mgr.fatal_local_authority_fence.owners_at_first_close(),
            Some(1)
        );
        transfer_barrier.wait().await;
        barrier.wait().await;

        let ordinary_handle = ordinary.await.unwrap().unwrap();
        let inherited_handle = inherited.await.unwrap().unwrap();
        assert!(Arc::ptr_eq(
            &ordinary_handle.identity,
            &inherited_handle.identity
        ));
        assert!(ordinary_handle
            .broadcast_tx
            .same_channel(&inherited_handle.broadcast_tx));
        assert!(ordinary_handle
            .event_tx
            .same_channel(&inherited_handle.event_tx));
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            ordinary_handle.event_tx.closed(),
        )
        .await
        .expect("the materialized runtime retires after fatal admission closure");
        assert!(inherited_handle.event_tx.is_closed());
        assert_eq!(
            ordinary_handle.state_rx.borrow().presentation_mode(),
            "idle"
        );
        assert_eq!(
            inherited_handle.state_rx.borrow().presentation_mode(),
            "idle"
        );
        assert_eq!(
            mgr.observed_local_authority_failure_boundary(),
            Some("test_late_inherited_materialization")
        );
        assert!(!mgr
            .runtime_creations
            .lock()
            .await
            .contains_key(conversation_id));
    }

    #[tokio::test]
    async fn inherited_runtime_materialization_survives_fatal_closure() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "inherited-materialization-authority";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        let authority = mgr.acquire_local_authority_pass().unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        mgr.runtime_materialization_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let materialization = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move {
                mgr.get_or_create_with_authority(conversation_id, authority)
                    .await
            })
        };

        barrier.wait().await;
        mgr.signal_fatal_local_authority("test_inherited_materialization");
        assert_eq!(
            mgr.fatal_local_authority_fence.owners_at_first_close(),
            Some(1)
        );
        barrier.wait().await;

        let handle = materialization
            .await
            .expect("materialization joins")
            .expect("inherited materialization succeeds");
        assert_eq!(handle.state_rx.borrow().presentation_mode(), "idle");
    }

    #[tokio::test]
    async fn runtime_materialization_inherits_preexisting_stream_broadcaster() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "materialization-inherits-broadcaster";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        let reserved = mgr.conversation_broadcaster(conversation_id).await;

        let handle = mgr
            .get_or_create(conversation_id)
            .await
            .expect("materialize runtime");

        assert!(reserved.same_channel(&handle.broadcast_tx));
    }

    #[tokio::test]
    async fn runtime_startup_waits_for_steering_mutation_before_publishing_handle() {
        let mgr = Arc::new(test_manager().await);
        let conversation_id = "startup-steering-fence";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        mgr.db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    text: "cancel before startup".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "cancel-before-startup".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "startup-test-fingerprint",
            )
            .await
            .expect("seed queue");

        let startup_guard = mgr.lock_steering_projection(conversation_id).await;
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        mgr.runtime_materialization_barriers
            .lock()
            .await
            .insert(conversation_id.to_string(), Arc::clone(&barrier));
        let materialization = {
            let mgr = Arc::clone(&mgr);
            tokio::spawn(async move { mgr.get_or_create(conversation_id).await })
        };
        barrier.wait().await;
        barrier.wait().await;

        assert!(mgr.try_get_handle(conversation_id).await.is_none());
        assert!(mgr
            .db()
            .remove_steering_entry(conversation_id, "cancel-before-startup")
            .await
            .expect("delete queued row"));
        drop(startup_guard);

        materialization
            .await
            .expect("materialization joins")
            .expect("materialization succeeds");
        assert!(mgr
            .db()
            .get_steering_queue(conversation_id)
            .await
            .expect("durable queue")
            .is_empty());
    }

    #[tokio::test]
    async fn determine_resume_state_preserves_creation_cancelled() {
        let mgr = test_manager().await;
        mgr.db()
            .create_conversation("cancelled", "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        mgr.db()
            .update_conversation_state(
                "cancelled",
                &ConvState::CreationCancelled {
                    job_id: "job".to_string(),
                },
            )
            .await
            .expect("set cancelled");

        let (state, _ts, needs_auto_continue) = mgr
            .determine_resume_state("cancelled")
            .await
            .expect("resume");

        assert!(matches!(
            state,
            ConvState::CreationCancelled { ref job_id } if job_id == "job"
        ));
        assert!(!needs_auto_continue);
    }

    #[tokio::test]
    async fn offline_terminal_recovery_does_not_reserve_broadcaster() {
        let mgr = Arc::new(test_manager().await);
        mgr.start_sub_agent_handler().await;
        let conversation_id = "offline-terminal-recovery";
        assert!(mgr
            .existing_conversation_broadcaster(conversation_id)
            .await
            .is_none());
        mgr.complete_database_terminal_recovery(
            conversation_id,
            DatabaseTerminalRecovery::Committed {
                projection: Box::new(phoenix_db::workflow::PersistedConversationProjection {
                    state: ConvState::Idle,
                    state_updated_at: Utc::now(),
                }),
            },
        )
        .await;
        assert!(!mgr
            .evicted_broadcasters
            .read()
            .await
            .contains_key(conversation_id));
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn determine_resume_state_preserves_materialized_active_direct_turn() {
        use phoenix_core::domain::sm_event::{
            PreparedDirectTurnDelivery, PreparedDirectTurnPayload,
            SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnIdentity,
        };
        use phoenix_db::workflow::{
            AcceptAuthoritativeTurn, ClaimAuthoritativeTurnInput, MaterializeAuthoritativeTurnInput,
        };
        use phoenix_workflow::{
            AcceptedDisposition, ClientTurnKey, ConversationAuthority, LeaseExpiry, PreparedTurn,
            ProcessIncarnation, Timestamp, TurnOutcome,
        };

        let mgr = test_manager().await;
        let conversation_id = "materialized-direct-turn";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");

        let payload = PreparedDirectTurnPayload::from_parts(
            SubmittedDirectTurnIdentity {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                text: "resume me".to_string(),
                images: Vec::new(),
                files: Vec::new(),
                message_id: "direct-message".to_string(),
                user_agent: None,
                skill_invocation: None,
                expansion_policy: SubmittedDirectTurnExpansionPolicy::LiteralText,
            },
            PreparedDirectTurnDelivery {
                text: "resume me".to_string(),
                llm_text: None,
                images: Vec::new(),
                files: Vec::new(),
                user_agent: None,
                skill_invocation: None,
            },
        );
        let conversation = ConversationAuthority(conversation_id.to_string());
        let repo = mgr.db().workflow_repository();
        let accepted = repo
            .accept_authoritative_turn(&AcceptAuthoritativeTurn {
                client_key: ClientTurnKey::new("direct-message").expect("client key"),
                prepared: PreparedTurn::from_exact_payload(
                    &conversation,
                    payload.to_exact_bytes().expect("encode payload"),
                ),
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(1),
            })
            .await
            .established()
            .expect("acceptance durability is established")
            .expect("accept direct turn");
        let TurnOutcome::Created { turn_id, .. } = accepted.outcome else {
            panic!("expected newly accepted turn")
        };
        let workflow_id = repo
            .workflow_id_for_turn(turn_id)
            .await
            .expect("load workflow id")
            .expect("workflow exists");
        let claim = repo
            .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
                turn_id,
                workflow_id,
                process_incarnation: ProcessIncarnation(1),
                now: Timestamp(2),
                lease_until: LeaseExpiry(30),
            })
            .await
            .expect("claim direct turn");
        repo.materialize_authoritative_turn(&MaterializeAuthoritativeTurnInput {
            turn_id,
            authority: claim.authority.expect("claim authority"),
            prepared: payload,
            sequence_id: 1,
            created_at: Timestamp(3),
            accepted_state: ConvState::LlmRequesting { attempt: 1 },
            state_updated_at: Utc::now(),
            now: Timestamp(3),
        })
        .await
        .established()
        .expect("materialize direct turn");

        mgr.db()
            .reset_all_to_idle()
            .await
            .expect("run startup reset");
        assert!(matches!(
            mgr.db()
                .get_conversation(conversation_id)
                .await
                .expect("load reset conversation")
                .state,
            ConvState::LlmRequesting { .. }
        ));

        let (state, _state_updated_at, needs_auto_continue) = mgr
            .determine_resume_state(conversation_id)
            .await
            .expect("reconstruct runtime state");
        assert!(matches!(state, ConvState::LlmRequesting { attempt: 1 }));
        assert!(!needs_auto_continue);

        let replay_response =
            phoenix_core::domain::provider_replay::AnthropicResponseSet::with_public_content(
                phoenix_core::domain::provider_replay::AnthropicResponseIdentity {
                    response_id: "recovery-private-response".into(),
                    model: "claude-opus-5-5".into(),
                },
                vec![phoenix_core::domain::llm_types::ContentBlock::ToolUse {
                    id: "tool-recovery".into(),
                    name: "bash".into(),
                    input: serde_json::json!({}),
                }],
                vec![
                    phoenix_core::domain::provider_replay::AnthropicPrivateBlock::Thinking {
                        index: phoenix_core::domain::provider_replay::ContentIndex(0),
                        thinking: String::new(),
                        signature: "private-signature".into(),
                    },
                ],
            )
            .expect("valid replay response")
            .with_owner_message_id("direct-final-response".into());
        mgr.db()
            .update_state_and_replay(
                conversation_id,
                &ConvState::LlmRequesting { attempt: 1 },
                Utc::now(),
                &phoenix_core::domain::provider_replay::ProviderReplayUpdate::Anthropic(
                    replay_response,
                ),
            )
            .await
            .expect("seed private replay before database recovery");

        repo.persist_terminal_obligation(
            &phoenix_db::workflow::DirectTurnTerminalObligationInput {
                turn_id,
                expected_generation: 0,
                terminal: phoenix_workflow::TurnTerminal::Completed,
                projection: phoenix_db::workflow::PersistedConversationProjection {
                    state: ConvState::Idle,
                    state_updated_at: Utc::now(),
                },
                response_message_id: Some("direct-final-response".to_string()),
            },
        )
        .await
        .expect("persist exact terminal obligation before settlement failure");
        let recovered = mgr
            .load_active_direct_turn_terminal_obligation(conversation_id)
            .await
            .expect("load owed terminal settlement")
            .expect("terminal obligation exists");
        assert_eq!(recovered.projection.state, ConvState::Idle);
        assert_eq!(recovered.turn_id, turn_id);
        assert_eq!(recovered.expected_generation, 0);

        mgr.set_startup_obligated_conversations(HashSet::from([conversation_id.to_string()]))
            .await;
        let broadcaster = mgr.conversation_broadcaster(conversation_id).await;
        let mut terminal_events = broadcaster.subscribe();
        let mgr = Arc::new(mgr);
        mgr.start_sub_agent_handler().await;
        let recovery = mgr
            .settle_database_terminal_obligation(conversation_id)
            .await
            .expect("settle database-only terminal obligation");
        assert!(recovery.committed());
        assert!(!mgr
            .startup_obligated_conversations
            .read()
            .await
            .contains(conversation_id));
        assert!(terminal_events.try_recv().is_err());
        mgr.complete_database_terminal_recovery(conversation_id, recovery)
            .await;
        assert!(matches!(
            terminal_events.try_recv(),
            Ok(SseEvent::StateChange {
                state: ConvState::Idle,
                ..
            })
        ));
        assert!(terminal_events.try_recv().is_err());

        assert!(mgr
            .db()
            .load_provider_replay_state(conversation_id)
            .await
            .expect("load replay after recovery")
            .is_none());

        let durable_turn = repo
            .load_authoritative_turn(turn_id)
            .await
            .expect("load settled turn")
            .expect("turn exists");
        assert!(matches!(
            durable_turn.lifecycle,
            phoenix_workflow::TurnLifecycle::Terminal {
                terminal: phoenix_workflow::TurnTerminal::Completed,
                ..
            }
        ));
        assert!(!durable_turn.owns_conversation());
        assert_eq!(
            mgr.db()
                .get_conversation(conversation_id)
                .await
                .expect("load settled conversation")
                .state,
            ConvState::Idle
        );
    }

    async fn materialize_restart_direct_turn(manager: &RuntimeManager, conversation_id: &str) {
        manager
            .db()
            .create_conversation(conversation_id, "restart", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        materialize_restart_direct_turn_on_existing_conversation(manager, conversation_id).await;
    }

    async fn materialize_restart_direct_turn_on_existing_conversation(
        manager: &RuntimeManager,
        conversation_id: &str,
    ) {
        materialize_restart_direct_turn_encoding(
            manager,
            conversation_id,
            false,
            "restart-user-message",
            1,
        )
        .await;
    }

    #[allow(clippy::too_many_lines)] // Shared fixture covers acceptance, claiming, and materialization.
    async fn materialize_restart_direct_turn_encoding(
        manager: &RuntimeManager,
        conversation_id: &str,
        historical_source: bool,
        message_id: &str,
        sequence_id: i64,
    ) {
        use phoenix_core::domain::sm_event::{
            PreparedDirectTurnDelivery, PreparedDirectTurnPayload,
            SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnIdentity,
        };
        use phoenix_db::workflow::{
            AcceptAuthoritativeTurn, ClaimAuthoritativeTurnInput, MaterializeAuthoritativeTurnInput,
        };
        use phoenix_workflow::{
            AcceptedDisposition, ClientTurnKey, ConversationAuthority, LeaseExpiry, PreparedTurn,
            ProcessIncarnation, Timestamp, TurnOutcome,
        };

        let identity = SubmittedDirectTurnIdentity {
            origin: if historical_source {
                phoenix_core::domain::db_schema::InputOrigin::InternalConversation {
                    product_conversation_id: manager
                        .db()
                        .get_conversation(conversation_id)
                        .await
                        .unwrap()
                        .product_conversation_id,
                    transcript_id: "source-before-upgrade".into(),
                    source_call: None,
                }
            } else {
                phoenix_core::domain::db_schema::InputOrigin::UserApi
            },
            text: "resume exactly this turn".to_string(),
            images: Vec::new(),
            files: Vec::new(),
            message_id: message_id.to_string(),
            user_agent: None,
            skill_invocation: None,
            expansion_policy: SubmittedDirectTurnExpansionPolicy::LiteralText,
        };
        let delivery = PreparedDirectTurnDelivery {
            text: "resume exactly this turn".to_string(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            user_agent: None,
            skill_invocation: None,
        };
        let payload = PreparedDirectTurnPayload::from_parts(identity, delivery);
        let conversation = ConversationAuthority(conversation_id.to_string());
        let repo = manager.db().workflow_repository();
        let accepted = repo
            .accept_authoritative_turn(&AcceptAuthoritativeTurn {
                client_key: ClientTurnKey::new(message_id).expect("client key"),
                prepared: PreparedTurn::from_exact_payload(
                    &conversation,
                    if historical_source {
                        String::from_utf8(payload.to_exact_bytes().unwrap())
                            .unwrap()
                            .replace(",\"source_call\":null", "")
                            .into_bytes()
                    } else {
                        payload.to_exact_bytes().expect("encode payload")
                    },
                ),
                disposition: AcceptedDisposition::Runtime,
                accepted_at: Timestamp(1),
            })
            .await
            .established()
            .expect("acceptance durability is established")
            .expect("accept direct turn");
        let TurnOutcome::Created { turn_id, .. } = accepted.outcome else {
            panic!("expected newly accepted turn")
        };
        let workflow_id = repo
            .workflow_id_for_turn(turn_id)
            .await
            .expect("load workflow id")
            .expect("workflow exists");
        let claim = repo
            .claim_authoritative_turn(&ClaimAuthoritativeTurnInput {
                turn_id,
                workflow_id,
                process_incarnation: ProcessIncarnation(1),
                now: Timestamp(2),
                lease_until: LeaseExpiry(30),
            })
            .await
            .expect("claim direct turn");
        repo.materialize_authoritative_turn(&MaterializeAuthoritativeTurnInput {
            turn_id,
            authority: claim.authority.expect("claim authority"),
            prepared: payload,
            sequence_id,
            created_at: Timestamp(3),
            accepted_state: ConvState::LlmRequesting { attempt: 1 },
            state_updated_at: Utc::now(),
            now: Timestamp(3),
        })
        .await
        .established()
        .expect("materialize direct turn");
    }

    #[tokio::test]
    async fn startup_resumes_materialized_tool_result_baton_without_browser_kick() {
        use phoenix_core::domain::llm_types::ContentBlock;
        use phoenix_core::domain::sm_state::{AssistantMessage, ToolCall, ToolInput};

        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-owed-tool-result";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .update_conversation_state(
                conversation_id,
                &ConvState::ToolExecuting {
                    current_tool: ToolCall::new(
                        "tool-running",
                        ToolInput::Bash(
                            phoenix_core::domain::bash_types::BashInvocation::from_context(
                                phoenix_core::domain::bash_types::BashToolInput::run(
                                    "printf 'unknown external effect'",
                                ),
                            )
                            .expect("valid disposable bash input"),
                        ),
                    ),
                    remaining_tools: Vec::new(),
                    completed_results: vec![],
                    pending_sub_agents: Vec::new(),
                    assistant_message: AssistantMessage::new(
                        "restart-assistant-tool-use".to_string(),
                        vec![ContentBlock::tool_use(
                            "tool-running",
                            "bash",
                            serde_json::json!({"op": "run", "cmd": "printf 'unknown external effect'"}),
                        )],
                        None,
                        None,
                    ),
                },
            )
            .await
            .expect("persist interrupted tool round");

        manager
            .db()
            .reset_all_to_idle()
            .await
            .expect("materialize interrupted tool result");
        assert!(manager
            .db()
            .has_owed_baton(conversation_id)
            .await
            .expect("classify durable baton"));
        assert!(manager.try_get_handle(conversation_id).await.is_none());

        manager
            .settle_persisted_llm_requests()
            .await
            .expect("startup resolves durable baton");

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        let messages = manager.db().get_messages(conversation_id).await.unwrap();
        assert!(messages.iter().any(|message| {
            matches!(
                &message.content,
                crate::db::MessageContent::Tool(tool)
                    if tool.tool_use_id == "tool-running" && tool.is_error
            )
        }));
    }

    #[tokio::test]
    async fn cancelled_direct_turn_is_not_resumed_from_tool_result_tail() {
        use crate::runtime::traits::{
            ActiveDirectTurnSettlement, ActiveDirectTurnTerminal, MessageStore,
        };
        use phoenix_core::domain::db_schema::ToolContent;

        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-cancelled-baton";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .add_message(
                "cancelled-agent-tool-use",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::tool_use(
                        "cancelled-tool",
                        "think",
                        serde_json::json!({"thoughts": "cancelled"}),
                    ),
                ]),
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "cancelled-tool-result",
                conversation_id,
                &crate::db::MessageContent::Tool(ToolContent::with_images(
                    "cancelled-tool".to_string(),
                    "interrupted".to_string(),
                    true,
                    Vec::new(),
                )),
                None,
                None,
            )
            .await
            .unwrap();
        let storage = DatabaseStorage::new(manager.db().clone());
        let active = MessageStore::load_active_direct_turn(&storage, conversation_id)
            .await
            .unwrap()
            .unwrap()
            .into_active();
        MessageStore::settle_active_direct_turn(
            &storage,
            &ActiveDirectTurnSettlement {
                conversation_id: conversation_id.to_string(),
                turn: active,
                terminal: ActiveDirectTurnTerminal::Cancelled,
                state: ConvState::Idle,
                state_updated_at: Utc::now(),
                execution_occurrence_message_id: None,
            },
        )
        .await
        .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();
        let handle = manager
            .get_or_create(conversation_id)
            .await
            .expect("client open may materialize idle runtime but cannot recreate work");

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(*handle.state_rx.borrow(), ConvState::Idle);
    }

    #[tokio::test]
    async fn newer_queued_input_joins_owed_baton_before_single_dispatch() {
        use phoenix_core::domain::db_schema::MessageContent;
        use phoenix_core::domain::llm_types::ContentBlock;
        use phoenix_core::domain::sm_state::{AssistantMessage, ThinkInput, ToolCall, ToolInput};

        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-baton-newer-input";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .update_conversation_state(
                conversation_id,
                &ConvState::ToolExecuting {
                    current_tool: ToolCall::new(
                        "older-tool",
                        ToolInput::Think(ThinkInput {
                            thoughts: "older".to_string(),
                        }),
                    ),
                    remaining_tools: Vec::new(),
                    completed_results: vec![],
                    pending_sub_agents: Vec::new(),
                    assistant_message: AssistantMessage::new(
                        "older-assistant".to_string(),
                        vec![ContentBlock::tool_use(
                            "older-tool",
                            "think",
                            serde_json::json!({"thoughts": "older"}),
                        )],
                        None,
                        None,
                    ),
                },
            )
            .await
            .unwrap();
        manager.db().reset_all_to_idle().await.unwrap();
        manager
            .db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
                    text: "newer accepted direction".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "newer-direction".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "newer-direction-fingerprint",
            )
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(manager
            .db()
            .get_steering_queue(conversation_id)
            .await
            .unwrap()
            .is_empty());
        assert!(manager
            .db()
            .get_messages(conversation_id)
            .await
            .unwrap()
            .iter()
            .any(|message| matches!(&message.content, MessageContent::User(user) if user.text == "newer accepted direction")));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn exhausted_baton_drains_newer_accepted_input_before_failure() {
        use crate::runtime::recovery::RESTART_SYSTEM_MESSAGE_MARKER;
        use phoenix_core::domain::db_schema::{SystemContent, ToolContent};
        use phoenix_core::domain::llm_types::ContentBlock;

        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-exhausted-with-newer-input";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        for (message_id, content) in [
            (
                "exhausted-agent",
                crate::db::MessageContent::agent(vec![ContentBlock::tool_use(
                    "exhausted-tool",
                    "think",
                    serde_json::json!({"thoughts": "old"}),
                )]),
            ),
            (
                "exhausted-tool-result",
                crate::db::MessageContent::Tool(ToolContent::with_images(
                    "exhausted-tool".to_string(),
                    "interrupted".to_string(),
                    true,
                    Vec::new(),
                )),
            ),
            (
                "exhausted-restart-1",
                crate::db::MessageContent::System(SystemContent {
                    text: format!("{RESTART_SYSTEM_MESSAGE_MARKER} first"),
                }),
            ),
            (
                "exhausted-restart-2",
                crate::db::MessageContent::System(SystemContent {
                    text: format!("{RESTART_SYSTEM_MESSAGE_MARKER} second"),
                }),
            ),
        ] {
            manager
                .db()
                .add_message(message_id, conversation_id, &content, None, None)
                .await
                .unwrap();
        }
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::Idle)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "exhausted-occurrence-input",
                conversation_id,
                &crate::db::MessageContent::user("accepted input before crashes"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'exhausted-occurrence-input', 'interaction_response')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        for index in 0..2 {
            manager
                .db()
                .add_message(
                    &format!("queued-occurrence-restart-{index}"),
                    conversation_id,
                    &crate::db::MessageContent::System(SystemContent {
                        text: RESTART_SYSTEM_MESSAGE_MARKER.to_string(),
                    }),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        manager
            .db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
                    text: "new direction after crashes".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "post-crash-direction".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "post-crash-direction-fingerprint",
            )
            .await
            .unwrap();

        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            manager.settle_persisted_llm_requests(),
        )
        .await
        .expect("startup recovery acknowledged queued input")
        .unwrap();

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(manager
            .db()
            .get_steering_queue(conversation_id)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn repeated_crash_terminalizes_baton_as_explicit_failure() {
        use crate::runtime::recovery::RESTART_SYSTEM_MESSAGE_MARKER;
        use phoenix_core::domain::db_schema::{SystemContent, ToolContent};
        use phoenix_core::domain::llm_types::ContentBlock;

        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-loop-bounded-failure";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        for (message_id, content) in [
            (
                "loop-agent-1",
                crate::db::MessageContent::agent(vec![ContentBlock::tool_use(
                    "loop-tool-1",
                    "think",
                    serde_json::json!({"thoughts": "first"}),
                )]),
            ),
            (
                "loop-tool-result-1",
                crate::db::MessageContent::Tool(ToolContent::with_images(
                    "loop-tool-1".to_string(),
                    "interrupted".to_string(),
                    true,
                    Vec::new(),
                )),
            ),
            (
                "loop-restart-1",
                crate::db::MessageContent::System(SystemContent {
                    text: format!("{RESTART_SYSTEM_MESSAGE_MARKER} first"),
                }),
            ),
            (
                "loop-agent-2",
                crate::db::MessageContent::agent(vec![ContentBlock::tool_use(
                    "loop-tool-2",
                    "think",
                    serde_json::json!({"thoughts": "second"}),
                )]),
            ),
            (
                "loop-tool-result-2",
                crate::db::MessageContent::Tool(ToolContent::with_images(
                    "loop-tool-2".to_string(),
                    "interrupted".to_string(),
                    true,
                    Vec::new(),
                )),
            ),
            (
                "loop-restart-2",
                crate::db::MessageContent::System(SystemContent {
                    text: format!("{RESTART_SYSTEM_MESSAGE_MARKER} second"),
                }),
            ),
            (
                "loop-agent-3",
                crate::db::MessageContent::agent(vec![ContentBlock::tool_use(
                    "loop-tool-3",
                    "think",
                    serde_json::json!({"thoughts": "third"}),
                )]),
            ),
            (
                "loop-tool-result-3",
                crate::db::MessageContent::Tool(ToolContent::with_images(
                    "loop-tool-3".to_string(),
                    "interrupted".to_string(),
                    true,
                    Vec::new(),
                )),
            ),
        ] {
            manager
                .db()
                .add_message(message_id, conversation_id, &content, None, None)
                .await
                .unwrap();
        }
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::Idle)
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        let conversation = manager
            .db()
            .get_conversation(conversation_id)
            .await
            .unwrap();
        assert!(matches!(conversation.state, ConvState::Error { .. }));
        assert!(!manager.db().has_owed_baton(conversation_id).await.unwrap());
    }

    #[tokio::test]
    async fn startup_ignores_tool_result_without_active_direct_turn_baton() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-prose-only";
        manager
            .db()
            .create_conversation(conversation_id, "idle", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "prose-user",
                conversation_id,
                &crate::db::MessageContent::user("please follow through after restart"),
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "prose-assistant",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::text(
                        "I promise to continue after restart.",
                    ),
                ]),
                None,
                None,
            )
            .await
            .unwrap();

        assert!(!manager.db().has_owed_baton(conversation_id).await.unwrap());
        manager.settle_persisted_llm_requests().await.unwrap();

        assert!(manager.try_get_handle(conversation_id).await.is_none());
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn global_startup_resumes_materialized_tool_result_baton() {
        use phoenix_core::domain::llm_types::ContentBlock;
        use phoenix_core::domain::sm_state::{AssistantMessage, ToolCall, ToolInput};

        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let coordinator = manager
            .db()
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        materialize_restart_direct_turn_on_existing_conversation(&manager, &coordinator.id).await;
        manager
            .db()
            .update_conversation_state(
                &coordinator.id,
                &ConvState::ToolExecuting {
                    current_tool: ToolCall::new(
                        "global-deploy-followthrough",
                        ToolInput::Bash(
                            phoenix_core::domain::bash_types::BashInvocation::from_context(
                                phoenix_core::domain::bash_types::BashToolInput::run(
                                    "printf 'disposable deployment followthrough'",
                                ),
                            )
                            .expect("valid disposable bash input"),
                        ),
                    ),
                    remaining_tools: Vec::new(),
                    completed_results: vec![],
                    pending_sub_agents: Vec::new(),
                    assistant_message: AssistantMessage::new(
                        "global-deploy-assistant".to_string(),
                        vec![ContentBlock::tool_use(
                            "global-deploy-followthrough",
                            "bash",
                            serde_json::json!({"op": "run", "cmd": "printf 'disposable deployment followthrough'"}),
                        )],
                        None,
                        None,
                    ),
                },
            )
            .await
            .unwrap();
        manager.db().reset_all_to_idle().await.unwrap();
        manager
            .db()
            .update_conversation_state(&coordinator.id, &ConvState::LlmRequesting { attempt: 1 })
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn startup_resumes_mixed_text_and_tool_result_baton() {
        use phoenix_core::domain::db_schema::ToolContent;
        use phoenix_core::domain::llm_types::ContentBlock;

        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-nonresumable-idle-baton";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .add_message(
                "nonresumable-agent",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    ContentBlock::text("The requested work is complete."),
                    ContentBlock::tool_use(
                        "nonresumable-tool",
                        "think",
                        serde_json::json!({"thoughts": "done"}),
                    ),
                ]),
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "nonresumable-tool-result",
                conversation_id,
                &crate::db::MessageContent::Tool(ToolContent::with_images(
                    "nonresumable-tool".to_string(),
                    "done".to_string(),
                    false,
                    Vec::new(),
                )),
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::Idle)
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn startup_does_not_resume_historical_wake_pointer() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "historical-wake-startup";
        manager
            .db()
            .create_conversation(conversation_id, "History", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "historical-startup-input",
                conversation_id,
                &crate::db::MessageContent::user("Historical background observation"),
                Some(&serde_json::json!({"type": "wake_result", "adopted": true})),
                None,
            )
            .await
            .unwrap();
        sqlx::query("INSERT INTO steering_execution_occurrences (conversation_id, message_id, source_kind) VALUES (?1, 'historical-startup-input', 'wake')")
            .bind(conversation_id).execute(manager.db().pool()).await.unwrap();
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::LlmRequesting { attempt: 1 })
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        let pointer: String = sqlx::query_scalar(
            "SELECT source_kind FROM steering_execution_occurrences WHERE conversation_id = ?1",
        )
        .bind(conversation_id)
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
        assert_eq!(pointer, "wake");
    }

    #[tokio::test]
    async fn startup_resumes_typed_seeded_and_interaction_occurrences() {
        for (source_kind, conversation_id) in [
            ("seeded_fork", "restart-seeded-fork"),
            ("interaction_response", "restart-interaction-response"),
        ] {
            let llm = Arc::new(RecordingLlm {
                requests: std::sync::atomic::AtomicUsize::new(0),
            });
            let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
            manager
                .db()
                .create_conversation(conversation_id, "typed input", "/tmp", true, None, None)
                .await
                .unwrap();
            manager
                .db()
                .add_message(
                    &format!("{conversation_id}-input"),
                    conversation_id,
                    &crate::db::MessageContent::user("accepted durable input"),
                    None,
                    None,
                )
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO steering_execution_occurrences
                     (conversation_id, message_id, source_kind)
                 VALUES (?1, ?2, ?3)",
            )
            .bind(conversation_id)
            .bind(format!("{conversation_id}-input"))
            .bind(source_kind)
            .execute(manager.db().pool())
            .await
            .unwrap();

            manager.settle_persisted_llm_requests().await.unwrap();

            assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn coordinator_question_reply_reaches_the_coordinator_once() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(llm.clone()).await);
        let global = manager
            .db()
            .get_or_create_coordinator(
                Some("claude-sonnet-5"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();
        let request_id = "6f1f8c2e-2b1d-4a57-9d8e-3f5f2a7c9b10";
        let questions = vec![phoenix_core::domain::sm_state::UserQuestion {
            question: "Merge now?".into(),
            header: "Merge".into(),
            options: Vec::new(),
            multi_select: false,
        }];
        manager
            .db()
            .post_coordinator_question(request_id, &global.id, &questions, 10)
            .await
            .unwrap();
        let reply = crate::coordinator_question_delivery::answer_reply(
            request_id,
            &questions,
            &std::collections::HashMap::from([("Merge now?".to_string(), "Yes".to_string())]),
            None,
        );
        manager
            .db()
            .settle_coordinator_question(
                request_id,
                phoenix_db::CoordinatorQuestionClose::Answered { reply: &reply },
                20,
            )
            .await
            .unwrap();

        crate::coordinator_delivery::deliver_pass(&manager).await;
        crate::coordinator_delivery::deliver_pass(&manager).await;

        // Accepted input is a durable turn keyed by the client message id.
        let delivered: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turns WHERE conversation_id = ?1 AND client_turn_key = ?2
               AND origin_kind = 'coordinator_question_reply'",
        )
        .bind(&global.id)
        .bind(phoenix_core::domain::db_schema::coordinator_question_reply_message_id(request_id))
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
        assert_eq!(delivered, 1);
        assert!(manager
            .db()
            .undelivered_coordinator_question_replies(16)
            .await
            .unwrap()
            .is_empty());
        assert!(manager
            .db()
            .open_coordinator_questions()
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn watch_wait_input_is_claimed_executed_and_settled_once() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(llm.clone()).await);
        let global = manager
            .db()
            .get_or_create_coordinator(
                Some("claude-sonnet-5"),
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();
        let source = manager
            .db()
            .create_conversation(
                "worker-wait-source",
                "Worker wait source",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .watch_product_conversation(&source.product_conversation_id)
            .await
            .unwrap();
        let waiting = ConvState::AwaitingTaskApproval {
            task_file: "tasks/12345-p1-ready--example.md".into(),
            title: "Example".into(),
            priority: phoenix_core::task_source::Priority::P1,
            plan: "Review".into(),
            reviewed_proposal: None,
        };
        manager
            .db()
            .update_conversation_state(&source.id, &waiting)
            .await
            .unwrap();
        let event = manager
            .db()
            .pending_coordinator_watch_events(16)
            .await
            .unwrap()
            .remove(0);
        crate::coordinator_delivery::deliver_pass(&manager).await;
        let handle = manager.get_or_create(&global.id).await.unwrap();
        let mut states = handle.state_rx.clone();
        manager.dispatch_standalone_turn(&global.id).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                if *states.borrow_and_update() == ConvState::Idle {
                    let terminal: Option<String> = sqlx::query_scalar(
                        "SELECT terminal_kind FROM durable_turns WHERE origin_subscription_event_id = ?1",
                    ).bind(&event.event_id).fetch_one(manager.db().pool()).await.unwrap();
                    if terminal.is_some() { break; }
                }
                states.changed().await.expect("runtime remains live through settlement");
            }
        }).await.expect("watch input settles through real worker and executor");
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            manager
                .db()
                .get_conversation(&source.id)
                .await
                .unwrap()
                .state,
            waiting
        );
        crate::coordinator_delivery::deliver_pass(&manager).await;
        manager.dispatch_standalone_turn(&global.id).await.unwrap();
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
        let terminal: String = sqlx::query_scalar(
            "SELECT terminal_kind FROM durable_turns WHERE origin_subscription_event_id = ?1 AND conversation_id = ?2",
        ).bind(&event.event_id).bind(&global.id).fetch_one(manager.db().pool()).await.unwrap();
        let unconsumed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM durable_turns WHERE conversation_id = ?1 AND terminal_kind IS NULL",
        ).bind(&global.id).fetch_one(manager.db().pool()).await.unwrap();
        assert_eq!(
            unconsumed, 0,
            "duplicate passes must leave no queued turn to execute later"
        );
        assert_eq!(terminal, "Completed");
    }

    #[tokio::test]
    async fn interaction_response_occurrence_wins_over_nonresumable_baton_shape() {
        let conversation_id = "restart-interaction-response-with-baton";
        let db = crate::db::Database::open_in_memory().await.expect("db");
        let llm = Arc::new(PersistedStateRecordingLlm {
            db: db.clone(),
            conversation_id: conversation_id.to_string(),
            observed_state: std::sync::Mutex::new(None),
            entered: Notify::new(),
            release: Notify::new(),
        });
        let manager = Arc::new(RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::for_test_with_sonnet(llm.clone())),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        ));
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::Idle)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "interaction-response-input",
                conversation_id,
                &crate::db::MessageContent::user("accepted answer"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'interaction-response-input', 'interaction_response')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();

        let settle = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { manager.settle_persisted_llm_requests().await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), llm.entered.notified())
            .await
            .expect("provider entered");
        {
            let observed_state = llm.observed_state.lock().expect("observed state lock");
            assert!(matches!(
                observed_state.as_ref(),
                Some(ConvState::LlmRequesting { .. })
            ));
        }
        llm.release.notify_one();
        settle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn response_less_occurrence_recovery_is_bounded() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-response-less-occurrence-exhausted";
        manager
            .db()
            .create_conversation(conversation_id, "typed input", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "response-less-occurrence",
                conversation_id,
                &crate::db::MessageContent::user("accepted durable input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'response-less-occurrence', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        for index in 0..2 {
            manager
                .db()
                .add_message(
                    &format!("response-less-marker-{index}"),
                    conversation_id,
                    &crate::db::MessageContent::System(crate::db::SystemContent {
                        text: recovery::RESTART_SYSTEM_MESSAGE_MARKER.to_string(),
                    }),
                    None,
                    None,
                )
                .await
                .unwrap();
        }

        let occurrence = manager
            .execution_occurrence_recovery(conversation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            occurrence.disposition,
            ExecutionOccurrenceDisposition::RestartLoopDetected
        );
    }

    #[tokio::test]
    async fn completed_occurrence_also_settles_active_baton() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-completed-occurrence-active-baton";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .add_message(
                "completed-occurrence-source",
                conversation_id,
                &crate::db::MessageContent::user("accepted seeded input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'completed-occurrence-source', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        manager
            .db()
            .add_message(
                "completed-occurrence-response",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::text("done"),
                ]),
                None,
                None,
            )
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        let storage = DatabaseStorage::new(manager.db().clone());
        assert!(storage
            .load_active_direct_turn(conversation_id)
            .await
            .unwrap()
            .is_none());
        assert!(!manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn stale_user_wait_with_interaction_response_resumes_provider() {
        let conversation_id = "restart-stale-user-wait-response";
        let db = crate::db::Database::open_in_memory().await.expect("db");
        let llm = Arc::new(PersistedStateRecordingLlm {
            db: db.clone(),
            conversation_id: conversation_id.to_string(),
            observed_state: std::sync::Mutex::new(None),
            entered: Notify::new(),
            release: Notify::new(),
        });
        let manager = Arc::new(RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::for_test_with_sonnet(llm.clone())),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        ));
        manager
            .db()
            .create_conversation(conversation_id, "wait", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "accepted-interaction-response",
                conversation_id,
                &crate::db::MessageContent::user("accepted answer"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'accepted-interaction-response', 'interaction_response')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        manager
            .db()
            .update_conversation_state(
                conversation_id,
                &ConvState::AwaitingUserResponse {
                    questions: Vec::new(),
                    tool_use_id: "answered-question".to_string(),
                    request_authority: crate::state_machine::state::QuestionRequestAuthority::new(),
                },
            )
            .await
            .unwrap();

        let settle = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { manager.settle_persisted_llm_requests().await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), llm.entered.notified())
            .await
            .expect("provider entered");
        assert!(matches!(
            llm.observed_state
                .lock()
                .expect("observed state lock")
                .as_ref(),
            Some(ConvState::LlmRequesting { .. })
        ));
        llm.release.notify_one();
        settle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn follow_up_wait_blocks_interaction_response_recovery() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-follow-up-question";
        manager
            .db()
            .create_conversation(conversation_id, "wait", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "answered-interaction",
                conversation_id,
                &crate::db::MessageContent::user("first answer"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'answered-interaction', 'interaction_response')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        manager
            .db()
            .add_message(
                "follow-up-agent",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::text("follow up"),
                ]),
                None,
                None,
            )
            .await
            .unwrap();
        let wait = ConvState::AwaitingUserResponse {
            questions: Vec::new(),
            tool_use_id: "follow-up-question".to_string(),
            request_authority: crate::state_machine::state::QuestionRequestAuthority::new(),
        };
        manager
            .db()
            .update_conversation_state(conversation_id, &wait)
            .await
            .unwrap();

        let (state, _, auto_continue) = manager
            .determine_resume_state(conversation_id)
            .await
            .unwrap();
        assert_eq!(state, wait);
        assert!(!auto_continue);
    }

    #[tokio::test]
    async fn queue_only_initialization_failure_remains_idle() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-queue-only-invalid-cwd";
        manager
            .db()
            .create_conversation(
                conversation_id,
                "queued",
                "/definitely/missing/queue-only-cwd",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
                    text: "queued input".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "queue-only-steering".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "queue-only-fingerprint",
            )
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        assert!(matches!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            ConvState::Idle
        ));
        assert_eq!(
            manager
                .db()
                .steering_queue_depth(conversation_id)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn initialization_failure_settles_ownerless_occurrence() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-occurrence-invalid-model";
        manager
            .db()
            .create_conversation(
                conversation_id,
                "typed input",
                "/definitely/missing/restart-recovery-cwd",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_model_and_effort(
                conversation_id,
                "claude-sonnet-5",
                Some(phoenix_core::domain::llm_types::ModelEffort::High),
                ServiceTier::Standard,
                "anthropic",
            )
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "invalid-model-occurrence",
                conversation_id,
                &crate::db::MessageContent::user("accepted seeded input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'invalid-model-occurrence', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        manager
            .db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
                    text: "queued after initialization failure".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "initialization-failure-steering".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "initialization-failure-fingerprint",
            )
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        assert!(manager
            .startup_llm_recovery_conversation_ids()
            .await
            .unwrap()
            .contains(&conversation_id.to_string()));
        assert!(!manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
        assert!(matches!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            ConvState::Idle
        ));
    }

    #[tokio::test]
    async fn text_only_response_settles_execution_occurrence_without_redispatch() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-occurrence-text-settled";
        manager
            .db()
            .create_conversation(conversation_id, "typed input", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "occurrence-text-input",
                conversation_id,
                &crate::db::MessageContent::user("accepted durable input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'occurrence-text-input', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        manager
            .db()
            .add_message(
                "occurrence-text-response",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::text("settled response"),
                ]),
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::LlmRequesting { attempt: 1 })
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
        assert!(matches!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            ConvState::Idle
        ));
    }

    #[tokio::test]
    async fn classified_baton_settlement_does_not_touch_replacement_turn() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-classified-baton-replaced";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        let classified = manager
            .owned_baton_recovery(conversation_id)
            .await
            .unwrap()
            .unwrap();
        let storage = DatabaseStorage::new(manager.db().clone());
        storage
            .settle_active_direct_turn(&ActiveDirectTurnSettlement {
                conversation_id: conversation_id.to_string(),
                turn: classified.turn.clone(),
                terminal: ActiveDirectTurnTerminal::Completed,
                state: ConvState::Idle,
                state_updated_at: Utc::now(),
                execution_occurrence_message_id: None,
            })
            .await
            .unwrap();
        materialize_restart_direct_turn_encoding(
            &manager,
            conversation_id,
            false,
            "replacement-user-message",
            4,
        )
        .await;
        let replacement = storage
            .load_active_direct_turn(conversation_id)
            .await
            .unwrap()
            .unwrap()
            .into_active();
        assert_ne!(replacement.turn_id, classified.turn.turn_id);

        manager
            .db()
            .add_message(
                "replacement-interaction-response",
                conversation_id,
                &crate::db::MessageContent::user("replacement answer"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'replacement-interaction-response', 'interaction_response')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();

        manager
            .persist_nonresumable_baton_settlement(
                conversation_id,
                &classified.turn,
                recovery::RecoveryReason::LastMessageNotTool,
            )
            .await
            .unwrap();

        assert_eq!(
            storage
                .load_active_direct_turn(conversation_id)
                .await
                .unwrap()
                .unwrap()
                .into_active(),
            replacement
        );
        assert_eq!(
            manager
                .db()
                .latest_execution_occurrence_message_id(conversation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("replacement-interaction-response")
        );
    }

    #[tokio::test]
    async fn terminal_conflict_still_settles_classified_occurrence() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-terminal-conflict-occurrence";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        let classified = manager
            .owned_baton_recovery(conversation_id)
            .await
            .unwrap()
            .unwrap();
        manager
            .db()
            .add_message(
                "conflicted-occurrence",
                conversation_id,
                &crate::db::MessageContent::user("accepted seeded input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'conflicted-occurrence', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        DatabaseStorage::new(manager.db().clone())
            .settle_active_direct_turn(&ActiveDirectTurnSettlement {
                conversation_id: conversation_id.to_string(),
                turn: classified.turn.clone(),
                terminal: ActiveDirectTurnTerminal::Completed,
                state: ConvState::Idle,
                state_updated_at: Utc::now(),
                execution_occurrence_message_id: None,
            })
            .await
            .unwrap();

        manager
            .persist_restart_loop_failure(
                conversation_id,
                &classified.turn,
                Some("conflicted-occurrence"),
            )
            .await
            .unwrap();

        assert!(!manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
        assert!(matches!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            ConvState::Idle
        ));
    }

    #[tokio::test]
    async fn newly_adopted_occurrence_blocks_exhausted_baton_failure() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-exhausted-new-occurrence";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        let classified = manager
            .owned_baton_recovery(conversation_id)
            .await
            .unwrap()
            .unwrap();
        manager
            .db()
            .add_message(
                "new-exhaustion-occurrence",
                conversation_id,
                &crate::db::MessageContent::user("new accepted seeded input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'new-exhaustion-occurrence', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        let prior_state = manager
            .db()
            .get_conversation(conversation_id)
            .await
            .unwrap()
            .state;

        manager
            .persist_restart_loop_failure(conversation_id, &classified.turn, None)
            .await
            .unwrap();

        assert_eq!(
            manager
                .db()
                .latest_execution_occurrence_message_id(conversation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("new-exhaustion-occurrence")
        );
        assert!(DatabaseStorage::new(manager.db().clone())
            .load_active_direct_turn(conversation_id)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            prior_state
        );
    }

    #[tokio::test]
    async fn replacement_occurrence_blocks_initialization_failure_settlement() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-initialization-occurrence-replaced";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        let baton = manager
            .owned_baton_recovery(conversation_id)
            .await
            .unwrap()
            .unwrap();
        for message_id in [
            "classified-initialization-occurrence",
            "replacement-initialization-occurrence",
        ] {
            manager
                .db()
                .add_message(
                    message_id,
                    conversation_id,
                    &crate::db::MessageContent::user("seeded input"),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'replacement-initialization-occurrence', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        let classified = ExecutionOccurrenceRecovery {
            source_message_id: "classified-initialization-occurrence".to_string(),
            disposition: ExecutionOccurrenceDisposition::Resume,
        };

        let prior_state = manager
            .db()
            .get_conversation(conversation_id)
            .await
            .unwrap()
            .state;

        manager
            .persist_startup_llm_initialization_failure(
                conversation_id,
                "invalid model",
                true,
                Some(&baton),
                Some(&classified),
            )
            .await
            .unwrap();

        assert_eq!(
            manager
                .db()
                .latest_execution_occurrence_message_id(conversation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("replacement-initialization-occurrence")
        );
        assert!(DatabaseStorage::new(manager.db().clone())
            .load_active_direct_turn(conversation_id)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            prior_state
        );
    }

    #[tokio::test]
    async fn replacement_occurrence_blocks_stale_exhausted_baton_failure() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-exhausted-occurrence-replaced";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        let baton = manager
            .owned_baton_recovery(conversation_id)
            .await
            .unwrap()
            .unwrap();
        for message_id in ["exhausted-old-occurrence", "replacement-new-occurrence"] {
            manager
                .db()
                .add_message(
                    message_id,
                    conversation_id,
                    &crate::db::MessageContent::user("seeded input"),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'replacement-new-occurrence', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        let stale = ExecutionOccurrenceRecovery {
            source_message_id: "exhausted-old-occurrence".to_string(),
            disposition: ExecutionOccurrenceDisposition::RestartLoopDetected,
        };

        assert!(manager
            .settle_restart_exhaustion(conversation_id, Some(&stale), Some(&baton), false, false,)
            .await
            .unwrap());
        assert_eq!(
            manager
                .db()
                .latest_execution_occurrence_message_id(conversation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("replacement-new-occurrence")
        );
        assert!(DatabaseStorage::new(manager.db().clone())
            .load_active_direct_turn(conversation_id)
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn exhausted_seeded_occurrence_atomically_releases_baton() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-interaction-occurrence-exhausted";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::Idle)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "exhausted-interaction-response",
                conversation_id,
                &crate::db::MessageContent::user("accepted answer"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'exhausted-interaction-response', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        for index in 0..2 {
            manager
                .db()
                .add_message(
                    &format!("exhausted-interaction-marker-{index}"),
                    conversation_id,
                    &crate::db::MessageContent::System(crate::db::SystemContent {
                        text: recovery::RESTART_SYSTEM_MESSAGE_MARKER.to_string(),
                    }),
                    None,
                    None,
                )
                .await
                .unwrap();
        }

        manager.settle_persisted_llm_requests().await.unwrap();

        let storage = DatabaseStorage::new(manager.db().clone());
        assert!(storage
            .load_active_direct_turn(conversation_id)
            .await
            .unwrap()
            .is_none());
        assert!(!manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
        assert!(matches!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            ConvState::Error { .. }
        ));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn exhausted_ownerless_occurrence_settles_as_failure() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-occurrence-exhausted";
        manager
            .db()
            .create_conversation(conversation_id, "typed input", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "exhausted-occurrence",
                conversation_id,
                &crate::db::MessageContent::user("accepted durable input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'exhausted-occurrence', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        manager
            .db()
            .add_message(
                "exhausted-tool-request",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::ToolUse {
                        id: "exhausted-tool".to_string(),
                        name: "think".to_string(),
                        input: serde_json::json!({"thoughts": "recover"}),
                    },
                ]),
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "exhausted-tool-result",
                conversation_id,
                &crate::db::MessageContent::Tool(
                    phoenix_core::domain::db_schema::ToolContent::with_images(
                        "exhausted-tool".to_string(),
                        "done".to_string(),
                        false,
                        Vec::new(),
                    ),
                ),
                None,
                None,
            )
            .await
            .unwrap();
        for index in 0..2 {
            manager
                .db()
                .add_message(
                    &format!("exhausted-marker-{index}"),
                    conversation_id,
                    &crate::db::MessageContent::System(crate::db::SystemContent {
                        text: recovery::RESTART_SYSTEM_MESSAGE_MARKER.to_string(),
                    }),
                    None,
                    None,
                )
                .await
                .unwrap();
        }

        let recovery = manager
            .execution_occurrence_recovery(conversation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            recovery.disposition,
            ExecutionOccurrenceDisposition::RestartLoopDetected
        );
        assert!(manager
            .settle_execution_occurrence_recovery(conversation_id, Some(&recovery))
            .await
            .unwrap());
        assert!(!manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
        assert!(matches!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .unwrap()
                .state,
            ConvState::Error { .. }
        ));
    }

    #[tokio::test]
    async fn completed_occurrence_settlement_preserves_replacement_occurrence() {
        let manager = Arc::new(test_manager().await);
        let conversation_id = "restart-occurrence-replaced-before-settlement";
        manager
            .db()
            .create_conversation(conversation_id, "typed input", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "classified-occurrence",
                conversation_id,
                &crate::db::MessageContent::user("accepted durable input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'classified-occurrence', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        manager
            .db()
            .add_message(
                "classified-response",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::text("settled response"),
                ]),
                None,
                None,
            )
            .await
            .unwrap();
        let classified = manager
            .execution_occurrence_recovery(conversation_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            classified.disposition,
            ExecutionOccurrenceDisposition::Completed
        );

        manager
            .db()
            .add_message(
                "replacement-occurrence",
                conversation_id,
                &crate::db::MessageContent::user("newer accepted seeded input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'replacement-occurrence', 'seeded_fork')
             ON CONFLICT(conversation_id) DO UPDATE SET
                 message_id = excluded.message_id,
                 source_kind = excluded.source_kind",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();

        assert!(!manager
            .settle_execution_occurrence_recovery(conversation_id, Some(&classified))
            .await
            .unwrap());
        assert_eq!(
            manager
                .db()
                .latest_execution_occurrence_message_id(conversation_id)
                .await
                .unwrap()
                .as_deref(),
            Some("replacement-occurrence")
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // One fixture proves the occurrence across its full state lifecycle.
    async fn typed_occurrence_preserves_wait_and_tool_states_until_idle_settlement() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-occurrence-wait";
        manager
            .db()
            .create_conversation(conversation_id, "wait", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "occurrence-wait-input",
                conversation_id,
                &crate::db::MessageContent::user("accepted durable input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'occurrence-wait-input', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        manager
            .db()
            .update_conversation_state(
                conversation_id,
                &ConvState::AwaitingUserResponse {
                    questions: Vec::new(),
                    tool_use_id: "question".to_string(),
                    request_authority: crate::state_machine::state::QuestionRequestAuthority::new(),
                },
            )
            .await
            .unwrap();

        manager.settle_persisted_llm_requests().await.unwrap();
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);

        manager
            .db()
            .add_message(
                "occurrence-agent-response",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::text("settled"),
                ]),
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .update_conversation_state(
                conversation_id,
                &ConvState::ToolExecuting {
                    current_tool: phoenix_core::domain::sm_state::ToolCall::new(
                        "occurrence-agent-tool",
                        phoenix_core::domain::sm_state::ToolInput::Think(
                            phoenix_core::domain::sm_state::ThinkInput {
                                thoughts: "continue".to_string(),
                            },
                        ),
                    ),
                    remaining_tools: Vec::new(),
                    completed_results: Vec::new(),
                    pending_sub_agents: Vec::new(),
                    assistant_message: phoenix_core::domain::sm_state::AssistantMessage::new(
                        "occurrence-agent-response".to_string(),
                        vec![phoenix_core::domain::llm_types::ContentBlock::tool_use(
                            "occurrence-agent-tool",
                            "think",
                            serde_json::json!({"thoughts": "continue"}),
                        )],
                        None,
                        None,
                    ),
                },
            )
            .await
            .unwrap();
        assert!(manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
        manager
            .db()
            .update_conversation_state(conversation_id, &ConvState::Idle)
            .await
            .unwrap();
        assert!(!manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn turn_terminalization_preserves_newer_execution_occurrence() {
        use crate::runtime::traits::{
            ActiveDirectTurnSettlement, ActiveDirectTurnTerminal, MessageStore,
        };

        let manager = Arc::new(test_manager().await);
        let conversation_id = "terminal-preserves-newer-occurrence";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .add_message(
                "newer-seeded-input",
                conversation_id,
                &crate::db::MessageContent::user("newer seeded input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'newer-seeded-input', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();
        let storage = DatabaseStorage::new(manager.db().clone());
        let active = MessageStore::load_active_direct_turn(&storage, conversation_id)
            .await
            .unwrap()
            .unwrap()
            .into_active();

        MessageStore::settle_active_direct_turn(
            &storage,
            &ActiveDirectTurnSettlement {
                conversation_id: conversation_id.to_string(),
                turn: active,
                terminal: ActiveDirectTurnTerminal::Completed,
                state: ConvState::Idle,
                state_updated_at: Utc::now(),
                execution_occurrence_message_id: None,
            },
        )
        .await
        .unwrap();

        assert!(manager
            .db()
            .has_execution_occurrence(conversation_id)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn typed_occurrence_persists_requesting_before_provider_dispatch() {
        let conversation_id = "restart-occurrence-persisted-requesting";
        let db = crate::db::Database::open_in_memory().await.expect("db");
        let llm = Arc::new(PersistedStateRecordingLlm {
            db: db.clone(),
            conversation_id: conversation_id.to_string(),
            observed_state: std::sync::Mutex::new(None),
            entered: Notify::new(),
            release: Notify::new(),
        });
        let manager = Arc::new(RuntimeManager::new(
            db,
            Arc::new(ModelRegistry::for_test_with_sonnet(llm.clone())),
            PlatformCapability::None {
                details: "test".into(),
            },
            Arc::new(McpClientManager::new()),
            None,
        ));
        manager
            .db()
            .create_conversation(conversation_id, "typed input", "/tmp", true, None, None)
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "occurrence-persist-input",
                conversation_id,
                &crate::db::MessageContent::user("accepted durable input"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO steering_execution_occurrences
                 (conversation_id, message_id, source_kind)
             VALUES (?1, 'occurrence-persist-input', 'seeded_fork')",
        )
        .bind(conversation_id)
        .execute(manager.db().pool())
        .await
        .unwrap();

        let settle = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { manager.settle_persisted_llm_requests().await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(30), llm.entered.notified())
            .await
            .expect("provider entered");
        {
            let observed_state = llm.observed_state.lock().expect("observed state lock");
            assert!(
                matches!(
                    observed_state.as_ref(),
                    Some(ConvState::LlmRequesting { .. })
                ),
                "provider observed {observed_state:?}"
            );
        }
        llm.release.notify_one();
        settle.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn restart_marker_failure_prevents_unbounded_provider_dispatch() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-marker-persistence-failure";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .add_message(
                "marker-failure-agent",
                conversation_id,
                &crate::db::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::tool_use(
                        "marker-failure-tool",
                        "think",
                        serde_json::json!({"thoughts": "resume"}),
                    ),
                ]),
                None,
                None,
            )
            .await
            .unwrap();
        manager
            .db()
            .add_message(
                "marker-failure-tool-result",
                conversation_id,
                &crate::db::MessageContent::Tool(
                    phoenix_core::domain::db_schema::ToolContent::with_images(
                        "marker-failure-tool".to_string(),
                        "interrupted".to_string(),
                        true,
                        Vec::new(),
                    ),
                ),
                None,
                None,
            )
            .await
            .unwrap();
        manager.db().reset_all_to_idle().await.unwrap();
        sqlx::query(
            "CREATE TRIGGER fail_restart_marker
             BEFORE INSERT ON messages
             WHEN NEW.content LIKE '%server-restart-auto-continue%'
             BEGIN SELECT RAISE(FAIL, 'injected restart marker failure'); END",
        )
        .execute(manager.db().pool())
        .await
        .unwrap();

        let result = manager.settle_persisted_llm_requests().await;

        assert!(result
            .expect_err("required restart marker failure must abort startup recovery")
            .contains("required restart recovery marker"));
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(manager.db().has_owed_baton(conversation_id).await.unwrap());
    }

    #[tokio::test]
    async fn startup_settles_pre_source_locator_turn_without_redispatch() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let id = "restart-pre-source-locator";
        manager
            .db()
            .create_conversation(id, "restart", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        materialize_restart_direct_turn_encoding(&manager, id, true, "restart-user-message", 1)
            .await;
        manager.db().reset_all_to_idle().await.unwrap();
        manager.settle_persisted_llm_requests().await.unwrap();
        assert_eq!(
            *manager.try_get_handle(id).await.unwrap().state_rx.borrow(),
            ConvState::Idle
        );
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        let messages = manager.db().get_messages(id).await.unwrap();
        assert_eq!(
            messages
                .iter()
                .filter(|m| m.message_id.ends_with(":restart-user-message"))
                .count(),
            1
        );
        assert!(messages
            .iter()
            .find(|m| m.message_id.ends_with(":restart-user-message"))
            .unwrap()
            .origin
            .source_call()
            .is_none());
    }

    #[tokio::test]
    async fn startup_settles_materialized_direct_turn_without_redispatch() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "restart-materialized-direct-turn";
        materialize_restart_direct_turn(&manager, conversation_id).await;
        manager
            .db()
            .reset_all_to_idle()
            .await
            .expect("run startup reset");

        manager
            .settle_persisted_llm_requests()
            .await
            .expect("settle durable owner");
        let handle = manager
            .try_get_handle(conversation_id)
            .await
            .expect("startup proactively materializes runtime");
        assert_eq!(*handle.state_rx.borrow(), ConvState::Idle);
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(matches!(
            manager
                .db()
                .get_conversation(conversation_id)
                .await
                .expect("load settled conversation")
                .state,
            ConvState::Idle
        ));
        assert_eq!(
            manager
                .db()
                .get_messages(conversation_id)
                .await
                .expect("load transcript")
                .iter()
                .filter(|message| message.message_id.ends_with(":restart-user-message"))
                .count(),
            1
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn startup_terminal_with_retained_steering_does_not_abort_other_recovery() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let terminal_id = "startup-a-terminal-with-queue";
        let recovering_id = "startup-z-interrupted-request";
        manager.start_sub_agent_handler().await;
        materialize_restart_direct_turn(&manager, recovering_id).await;
        manager.db().reset_all_to_idle().await.unwrap();
        manager
            .db()
            .create_conversation(terminal_id, "terminal", "/tmp", true, None, None)
            .await
            .unwrap();
        let terminal_state = ConvState::ContextExhausted {
            summary: "terminal context and retained direction".to_string(),
        };
        manager
            .db()
            .update_conversation_state(terminal_id, &terminal_state)
            .await
            .unwrap();
        let entry = crate::state_machine::event::SteerEntry {
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: "retained direction".to_string(),
            llm_text: Some("expanded retained direction".to_string()),
            images: Vec::new(),
            files: Vec::new(),
            message_id: "terminal-retained-steer".to_string(),
            user_agent: Some("startup-regression".to_string()),
            skill_invocation: None,
        };
        manager
            .db()
            .append_steering_entry(terminal_id, &entry, "terminal-retained-fingerprint")
            .await
            .unwrap();
        let state_before: (String, String) =
            sqlx::query_as("SELECT state, state_updated_at FROM conversations WHERE id = ?1")
                .bind(terminal_id)
                .fetch_one(manager.db().pool())
                .await
                .unwrap();
        let queue_before = manager.db().get_steering_queue(terminal_id).await.unwrap();
        assert_eq!(
            serde_json::to_value(&queue_before).unwrap(),
            serde_json::to_value(vec![entry]).unwrap()
        );
        assert_eq!(
            manager
                .startup_llm_recovery_conversation_ids()
                .await
                .unwrap(),
            vec![terminal_id.to_string(), recovering_id.to_string()],
            "the terminal row is selected from queued steering before the interrupted row"
        );

        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            manager.settle_persisted_llm_requests(),
        )
        .await
        .expect("terminal startup acknowledges settlement without waiting for a provider")
        .expect("a legitimate terminal row must not abort the startup recovery pass");

        let terminal = manager.db().get_conversation(terminal_id).await.unwrap();
        assert_eq!(terminal.state, terminal_state);
        let state_after: (String, String) =
            sqlx::query_as("SELECT state, state_updated_at FROM conversations WHERE id = ?1")
                .bind(terminal_id)
                .fetch_one(manager.db().pool())
                .await
                .unwrap();
        assert_eq!(state_after, state_before);
        assert_eq!(
            serde_json::to_value(manager.db().get_steering_queue(terminal_id).await.unwrap())
                .unwrap(),
            serde_json::to_value(queue_before).unwrap()
        );
        assert!(manager
            .db()
            .get_messages(terminal_id)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            manager
                .db()
                .get_conversation(recovering_id)
                .await
                .unwrap()
                .state,
            ConvState::Idle,
            "startup continues to settle the later interrupted request"
        );
        assert!(!manager.db().has_owed_baton(recovering_id).await.unwrap());
        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn startup_settlement_isolates_one_uninitializable_conversation() {
        let manager = Arc::new(test_manager().await);
        let bad_id = "restart-bad-model";
        let good_id = "restart-good-model";
        materialize_restart_direct_turn(&manager, bad_id).await;
        materialize_restart_direct_turn(&manager, good_id).await;
        sqlx::query(
            "UPDATE work_scopes SET cwd = '/'
             WHERE id = (SELECT work_scope_id FROM conversations WHERE id = ?1)",
        )
        .bind(bad_id)
        .execute(manager.db().pool())
        .await
        .expect("corrupt one persisted cwd");
        manager
            .db()
            .reset_all_to_idle()
            .await
            .expect("run startup reset");

        manager
            .settle_persisted_llm_requests()
            .await
            .expect("one bad row does not abort startup settlement");

        assert!(matches!(
            manager
                .db()
                .get_conversation(good_id)
                .await
                .expect("load settled good row")
                .state,
            ConvState::Idle
        ));
        assert!(matches!(
            manager
                .db()
                .get_conversation(bad_id)
                .await
                .expect("load isolated bad row")
                .state,
            ConvState::Idle
        ));
        let bad_turn = manager
            .db()
            .workflow_repository()
            .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(bad_id.to_string()))
            .await
            .expect("load failed turn");
        assert!(
            bad_turn.is_none(),
            "fallback releases durable turn ownership"
        );
    }

    #[tokio::test]
    async fn determine_resume_state_preserves_committed_steering_turn_until_first_response() {
        use phoenix_core::domain::db_schema::MessageContent;
        use phoenix_core::domain::llm_types::ContentBlock;

        let mgr = test_manager().await;
        let conversation_id = "committed-steering-turn";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        mgr.db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    text: "resume accepted steer".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "committed-steer".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "committed-steer-fingerprint",
            )
            .await
            .expect("accept steer");
        let content = MessageContent::user("resume accepted steer");
        mgr.db()
            .commit_steering_drain(
                conversation_id,
                &[crate::db::Message {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    message_id: "committed-steer".to_string(),
                    conversation_id: conversation_id.to_string(),
                    sequence_id: 1,
                    message_type: content.message_type(),
                    content,
                    display_data: None,
                    usage_data: None,
                    created_at: Utc::now(),
                }],
                &ConvState::LlmRequesting { attempt: 1 },
                Utc::now(),
            )
            .await
            .expect("commit steering drain");

        mgr.db()
            .reset_all_to_idle()
            .await
            .expect("run startup reset");
        assert!(matches!(
            mgr.db()
                .get_conversation(conversation_id)
                .await
                .expect("load preserved conversation")
                .state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        let (state, _, needs_auto_continue) = mgr
            .determine_resume_state(conversation_id)
            .await
            .expect("reconstruct committed steer");
        assert!(matches!(state, ConvState::LlmRequesting { attempt: 1 }));
        assert!(!needs_auto_continue);

        mgr.db()
            .add_message(
                "first-response",
                conversation_id,
                &MessageContent::agent(vec![ContentBlock::text("response settled")]),
                None,
                None,
            )
            .await
            .expect("persist first response");
        mgr.db()
            .update_conversation_state(conversation_id, &ConvState::LlmRequesting { attempt: 1 })
            .await
            .expect("simulate later ordinary request");
        mgr.db()
            .reset_all_to_idle()
            .await
            .expect("run bounded startup reset");
        assert_eq!(
            mgr.db()
                .get_conversation(conversation_id)
                .await
                .expect("load bounded reset")
                .state,
            ConvState::Idle
        );
    }

    #[tokio::test]
    async fn startup_replays_pending_approval_owner_once() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "pending-approval-startup-replay";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        manager
            .db()
            .update_conversation_state_at(
                conversation_id,
                &ConvState::LlmRequesting { attempt: 1 },
                Utc::now(),
            )
            .await
            .expect("persist requesting state");
        manager
            .db()
            .add_message(
                "approval-message",
                conversation_id,
                &phoenix_core::domain::db_schema::MessageContent::agent(vec![
                    phoenix_core::domain::llm_types::ContentBlock::text("approval pending"),
                ]),
                None,
                None,
            )
            .await
            .expect("persist approval message");
        sqlx::query(
            "INSERT INTO approval_request_obligations
             (conversation_id, approval_message_id, created_at_us)
             VALUES (?1, ?2, ?3)",
        )
        .bind(conversation_id)
        .bind("approval-message")
        .bind(Utc::now().timestamp_micros())
        .execute(manager.db().pool())
        .await
        .expect("persist approval owner");
        manager
            .db()
            .reset_all_to_idle()
            .await
            .expect("run startup reset");

        manager
            .settle_persisted_llm_requests()
            .await
            .expect("resume pending approval owner");

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn startup_replays_seeded_successor_once() {
        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "seeded-successor-startup-replay";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        manager
            .db()
            .update_conversation_state_at(
                conversation_id,
                &ConvState::SeededLlmRequesting {
                    seed_message_id: "seed-message".to_string(),
                    attempt: 1,
                },
                Utc::now(),
            )
            .await
            .expect("persist seeded state");

        manager
            .settle_persisted_llm_requests()
            .await
            .expect("resume seeded successor");

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn startup_replays_committed_steering_turn_once() {
        use phoenix_core::domain::db_schema::MessageContent;

        let llm = Arc::new(RecordingLlm {
            requests: std::sync::atomic::AtomicUsize::new(0),
        });
        let manager = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
        let conversation_id = "committed-steering-startup-replay";
        manager
            .db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        manager
            .db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
                    text: "resume accepted steer".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "committed-steer".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                },
                "committed-steer-fingerprint",
            )
            .await
            .expect("accept steer");
        let content = MessageContent::user("resume accepted steer");
        manager
            .db()
            .commit_steering_drain(
                conversation_id,
                &[crate::db::Message {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
                    message_id: "committed-steer".to_string(),
                    conversation_id: conversation_id.to_string(),
                    sequence_id: 1,
                    message_type: content.message_type(),
                    content,
                    display_data: None,
                    usage_data: None,
                    created_at: Utc::now(),
                }],
                &ConvState::LlmRequesting { attempt: 1 },
                Utc::now(),
            )
            .await
            .expect("commit steering drain");
        manager
            .db()
            .reset_all_to_idle()
            .await
            .expect("run startup reset");

        manager
            .settle_persisted_llm_requests()
            .await
            .expect("replay committed steering owner");

        assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn determine_resume_state_preserves_committed_skill_steering_turn() {
        use phoenix_core::domain::db_schema::{MessageContent, SkillContent};
        use phoenix_core::domain::skill_invocation::SkillInvocation;

        let mgr = test_manager().await;
        let conversation_id = "committed-skill-steering-turn";
        mgr.db()
            .create_conversation(conversation_id, "slug", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        mgr.db()
            .append_steering_entry(
                conversation_id,
                &crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    text: "/build".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "committed-skill-steer".to_string(),
                    user_agent: None,
                    skill_invocation: Some(SkillInvocation {
                        name: "build".to_string(),
                        body: "skill body".to_string(),
                        skill_dir: "/skills/build".to_string(),
                    }),
                },
                "committed-skill-steer-fingerprint",
            )
            .await
            .expect("accept skill steer");
        let content = MessageContent::Skill(SkillContent {
            name: "build".to_string(),
            body: "skill body".to_string(),
            trigger: "/build".to_string(),
            files: Vec::new(),
        });
        mgr.db()
            .commit_steering_drain(
                conversation_id,
                &[crate::db::Message {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    message_id: "committed-skill-steer".to_string(),
                    conversation_id: conversation_id.to_string(),
                    sequence_id: 1,
                    message_type: content.message_type(),
                    content,
                    display_data: None,
                    usage_data: None,
                    created_at: Utc::now(),
                }],
                &ConvState::LlmRequesting { attempt: 1 },
                Utc::now(),
            )
            .await
            .expect("commit skill steering drain");

        mgr.db()
            .reset_all_to_idle()
            .await
            .expect("run startup reset");
        assert!(matches!(
            mgr.db()
                .get_conversation(conversation_id)
                .await
                .expect("load preserved conversation")
                .state,
            ConvState::LlmRequesting { attempt: 1 }
        ));
        let (state, _, needs_auto_continue) = mgr
            .determine_resume_state(conversation_id)
            .await
            .expect("reconstruct committed skill steer");
        assert!(matches!(state, ConvState::LlmRequesting { attempt: 1 }));
        assert!(!needs_auto_continue);
    }

    #[tokio::test]
    async fn determine_resume_state_preserves_overload_retry() {
        use phoenix_core::domain::sm_state::{
            ServerOverloadPhase, ServerOverloadRetry, ServerOverloadTarget,
        };

        let mgr = test_manager().await;
        mgr.db()
            .create_conversation("overload", "overload", "/tmp", true, None, None)
            .await
            .expect("create");
        let started_at = Utc::now();
        let expected = ConvState::ServerOverloadRetrying {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Ordinary,
                phase: ServerOverloadPhase::InFlight,
                attempt: 3,
                started_at,
                deadline_at: started_at + chrono::Duration::minutes(5),

                logical_request_id: "logical-request".to_string(),
                model_id: "test-model".to_string(),
            },
        };
        mgr.db()
            .update_conversation_state("overload", &expected)
            .await
            .expect("persist overload retry");

        let (state, _ts, needs_auto_continue) = mgr
            .determine_resume_state("overload")
            .await
            .expect("resume overload retry");
        assert_eq!(state, expected);
        assert!(!needs_auto_continue);
    }

    #[tokio::test]
    async fn determine_resume_state_preserves_completed_and_failed() {
        let mgr = test_manager().await;
        for (id, terminal) in [
            (
                "completed",
                ConvState::Completed {
                    result: "done".to_string(),
                },
            ),
            (
                "failed",
                ConvState::Failed {
                    error: "boom".to_string(),
                    error_kind: crate::db::ErrorKind::SubAgentError,
                },
            ),
        ] {
            mgr.db()
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .expect("create");
            mgr.db()
                .update_conversation_state(id, &terminal)
                .await
                .expect("set terminal");

            let (state, _ts, needs_auto_continue) =
                mgr.determine_resume_state(id).await.expect("resume");
            assert_eq!(
                std::mem::discriminant(&state),
                std::mem::discriminant(&terminal)
            );
            assert!(!needs_auto_continue);
        }
    }

    #[tokio::test]
    async fn determine_resume_state_preserves_usage_limit_error() {
        // An executor recreated mid-run (e.g. model-upgrade eviction) for a
        // usage-limit-errored conversation must resume in Error, so the
        // auto-clear sweep's DismissError applies instead of being silently
        // rejected against a derived non-Error state.
        let mgr = test_manager().await;
        mgr.db()
            .create_conversation("ul", "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        let reset = Utc::now();
        mgr.db()
            .update_conversation_state(
                "ul",
                &ConvState::Error {
                    message: "You've hit your usage limit.".into(),
                    error_kind: crate::db::ErrorKind::UsageLimitReached,
                    resets_at: Some(reset),
                },
            )
            .await
            .expect("set error");

        let (state, _ts, needs_auto_continue) =
            mgr.determine_resume_state("ul").await.expect("resume");

        assert!(
            matches!(
                state,
                ConvState::Error {
                    error_kind: crate::db::ErrorKind::UsageLimitReached,
                    resets_at: Some(_),
                    ..
                }
            ),
            "usage-limit Error must be restored on recreate, got {state:?}"
        );
        assert!(!needs_auto_continue);
    }

    #[tokio::test]
    async fn determine_resume_state_preserves_user_resumable_errors() {
        use crate::db::ErrorKind;

        let mgr = test_manager().await;
        mgr.db()
            .create_conversation("net", "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        for error_kind in [
            ErrorKind::Auth,
            ErrorKind::RateLimit,
            ErrorKind::UsageLimitReached,
            ErrorKind::Network,
            ErrorKind::InvalidRequest,
            ErrorKind::PromptRejected,
            ErrorKind::InvalidResponse,
            ErrorKind::ServerError,
            ErrorKind::ServerOverloaded,
            ErrorKind::TimedOut,
        ] {
            let expected = ConvState::Error {
                message: "provider failure".into(),
                error_kind,
                resets_at: None,
            };
            mgr.db()
                .update_conversation_state("net", &expected)
                .await
                .unwrap();
            let persisted = mgr.db().get_conversation("net").await.unwrap();
            let (state, timestamp, needs) = mgr.determine_resume_state("net").await.unwrap();
            assert_eq!(state, expected);
            assert_eq!(timestamp, persisted.state_updated_at);
            assert!(!needs);
        }
        mgr.db().reset_all_to_idle().await.unwrap();
        assert_eq!(
            mgr.db().get_conversation("net").await.unwrap().state,
            ConvState::Idle
        );
    }

    #[tokio::test]
    async fn recreated_invalid_request_error_preserves_manual_dismiss_and_retry() {
        for dismiss in [true, false] {
            let llm = Arc::new(RecordingLlm {
                requests: std::sync::atomic::AtomicUsize::new(0),
            });
            let mgr = Arc::new(test_manager_with_recording_llm(Arc::clone(&llm)).await);
            let id = "recreated-invalid-request";
            mgr.db()
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
            seed_recovery_tool_tail(&mgr, id).await;
            let expected = ConvState::Error {
                message: "The access_programs parameter is not enabled for this organization."
                    .into(),
                error_kind: crate::db::ErrorKind::InvalidRequest,
                resets_at: None,
            };
            mgr.db()
                .update_conversation_state(id, &expected)
                .await
                .unwrap();
            let original = mgr.get_or_create(id).await.unwrap();
            assert_eq!(*original.state_rx.borrow(), expected);
            mgr.evict_runtime(
                id,
                EvictionReason::ModelUpgrade {
                    model_changed: false,
                },
            )
            .await;
            let recreated = mgr.get_or_create(id).await.unwrap();
            assert!(!Arc::ptr_eq(&original.identity, &recreated.identity));
            assert_eq!(*recreated.state_rx.borrow(), expected);
            assert_eq!(mgr.db().get_messages(id).await.unwrap().len(), 2);
            assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);

            let event = if dismiss {
                Event::DismissError
            } else {
                Event::UserMessage {
                    text: "continue".into(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: "manual-retry".into(),
                    user_agent: None,
                    skill_invocation: None,
                }
            };
            mgr.send_event(id, event)
                .await
                .expect("manual recovery settles after recreation");
            if dismiss {
                assert_eq!(
                    mgr.db().get_conversation(id).await.unwrap().state,
                    ConvState::Idle
                );
                assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
            } else {
                let mut states = recreated.state_rx.clone();
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    loop {
                        if *states.borrow_and_update() == ConvState::Idle {
                            break;
                        }
                        states
                            .changed()
                            .await
                            .expect("runtime stays live until completion");
                    }
                })
                .await
                .expect("manual request completes");
                assert_eq!(llm.requests.load(std::sync::atomic::Ordering::SeqCst), 1);
                assert!(mgr
                    .db()
                    .get_messages(id)
                    .await
                    .unwrap()
                    .iter()
                    .any(|m| m.message_id == "manual-retry"));
            }
        }
    }

    async fn seed_recovery_tool_tail(mgr: &RuntimeManager, id: &str) {
        use crate::db::MessageContent;
        let agent = MessageContent::agent(vec![phoenix_llm::ContentBlock::ToolUse {
            id: "completed-tool".into(),
            name: "think".into(),
            input: serde_json::json!({"thought": "done"}),
        }]);
        let tool = MessageContent::tool("completed-tool", "done", false);
        for (message_id, content) in [("agent-before-error", agent), ("tool-before-error", tool)] {
            mgr.db()
                .add_message(message_id, id, &content, None, None)
                .await
                .unwrap();
        }
        let messages = mgr.db().get_recovery_messages(id).await.unwrap();
        let tail = mgr.db().get_recovery_tail_status(id).await.unwrap();
        assert!(recovery::decide_recovery(&messages, &tail).needs_auto_continue);
    }

    #[tokio::test]
    async fn open_aggregate_archived_drift_still_counts_as_live() {
        let mgr = test_manager().await;
        mgr.db()
            .create_conversation("conv-arch", "slug", "/tmp", true, None, None)
            .await
            .expect("create");
        register_lingering_handle(&mgr, "conv-arch").await;

        // Sanity: live before archiving.
        let scope = conversation_scope(&mgr, "conv-arch").await;
        assert!(mgr.scope_has_live_conversation(&scope).await.unwrap());

        // Archive the (still non-terminal) conversation; the lingering
        // runtime handle stays registered, as it does in the real cascade.
        mgr.db()
            .set_legacy_conversation_archived("conv-arch")
            .await
            .expect("archive");
        let conv = mgr.db().get_conversation("conv-arch").await.expect("get");
        assert!(conv.archived, "precondition: archived flag set");
        assert!(
            !conv.state.is_terminal(),
            "precondition: row still reads non-terminal"
        );

        assert!(
            mgr.scope_has_live_conversation(&scope).await.unwrap(),
            "an Open aggregate must preserve its scope despite archived row drift"
        );
        sqlx::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history'
             WHERE id = (SELECT product_conversation_id FROM conversations WHERE id = 'conv-arch')",
        )
        .execute(mgr.db().pool())
        .await
        .unwrap();
        assert!(
            !mgr.scope_has_live_conversation(&scope).await.unwrap(),
            "History aggregate releases its scope"
        );
    }

    #[tokio::test]
    async fn history_subordinate_does_not_retain_scope_when_its_row_is_unarchived() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/history-subordinate";
        let scope = create_handleless_work_conv(&mgr, "history-parent", worktree, None).await;
        create_handleless_work_conv(
            &mgr,
            "history-subordinate",
            worktree,
            Some("history-parent"),
        )
        .await;
        mgr.db()
            .set_legacy_conversation_archived("history-parent")
            .await
            .expect("archive parent");
        sqlx::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history'
             WHERE id = (
                 SELECT product_conversation_id FROM conversations WHERE id = 'history-parent'
             )",
        )
        .execute(mgr.db().pool())
        .await
        .unwrap();

        let subordinate = mgr
            .db()
            .get_conversation("history-subordinate")
            .await
            .expect("get subordinate");
        assert!(!subordinate.archived, "precondition: subordinate row drift");
        assert!(
            !mgr.scope_has_live_conversation(&scope).await.unwrap(),
            "History lifecycle releases every ordinary aggregate member's scope"
        );
    }

    /// Regression: a non-terminal, non-archived sibling with NO runtime handle
    /// still preserves its shared worktree scope. Deleting the leaf
    /// (`excluded_conv_id`) must NOT let the cascade tear down the worktree /
    /// branch / bash because the parent — handle-less after a restart — still
    /// resolves to the same `ResourceScopeKey`.
    #[tokio::test]
    async fn handleless_non_terminal_sibling_preserves_worktree_scope() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        // Parent (surviving owner) — non-terminal, non-archived, NO handle.
        let scope = create_handleless_work_conv(&mgr, "parent", worktree, None).await;
        // Leaf sub-agent being deleted — inherit the parent's shared scope.
        create_handleless_work_conv(&mgr, "leaf", worktree, Some("parent")).await;

        assert!(
            mgr.scope_has_live_conversation_excluding(&scope, "leaf")
                .await
                .unwrap(),
            "handle-less non-terminal parent still owns the shared worktree scope"
        );
    }

    /// Counterpart: when the deleted leaf is genuinely the last live owner
    /// (the sibling has gone terminal), the scope is NOT preserved and the
    /// cascade tears down.
    #[tokio::test]
    async fn truly_last_owner_does_not_preserve_worktree_scope() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        let scope = create_handleless_work_conv(&mgr, "parent", worktree, None).await;
        create_handleless_work_conv(&mgr, "leaf", worktree, Some("parent")).await;

        // Parent reaches a terminal state — only the leaf remains live.
        mgr.db()
            .update_conversation_state(
                "parent",
                &ConvState::Completed {
                    result: "done".to_string(),
                },
            )
            .await
            .expect("terminate parent");

        assert!(
            !mgr.scope_has_live_conversation_excluding(&scope, "leaf")
                .await
                .unwrap(),
            "with the only other owner terminal, deleting the leaf leaves no live owner"
        );
    }

    /// Regression (REQ-BED-031): a `ContextExhausted` conversation owns its
    /// preserved worktree pending the user's `Continue` / `Abandon` / `MarkAsMerged`
    /// decision. Deleting a SIBLING sub-agent on the same worktree must NOT let
    /// the cleanup cascade conclude the scope is unowned and force-remove the
    /// worktree — that destroys uncommitted user work.
    #[tokio::test]
    async fn context_exhausted_sibling_preserves_worktree_scope() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        // The parent that hit ContextExhausted — owns the preserved worktree.
        let scope = create_handleless_work_conv(&mgr, "parent", worktree, None).await;
        mgr.db()
            .update_conversation_state(
                "parent",
                &ConvState::ContextExhausted {
                    summary: "ran out of context".to_string(),
                },
            )
            .await
            .expect("set context-exhausted");

        // Sibling sub-agent on the shared worktree being deleted.
        create_handleless_work_conv(&mgr, "leaf", worktree, Some("parent")).await;

        assert!(
            mgr.scope_has_live_conversation_excluding(&scope, "leaf")
                .await
                .unwrap(),
            "a ContextExhausted parent still owns the shared worktree — deleting a \
             sibling must not tear it down"
        );
    }

    /// A `ContextExhausted` parent that HAS been continued does NOT own the
    /// shared worktree — ownership has transferred to the live continuation
    /// (the leaf). When that leaf is itself being cleaned up (it is the
    /// `excluded_conv_id`), the continued parent must NOT count as an owner,
    /// or the leaf's worktree would be wrongly preserved and never torn down.
    /// This unifies continued `ContextExhausted` with the `HandedOff`
    /// chain-liveness rule.
    #[tokio::test]
    async fn continued_context_exhausted_parent_does_not_block_leaf_cleanup() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        // Parent hit ContextExhausted, then the user chose Continue — the
        // continuation (leaf) now owns the worktree.
        let scope = create_handleless_work_conv(&mgr, "parent", worktree, None).await;
        create_handleless_work_conv(&mgr, "leaf", worktree, Some("parent")).await;
        mgr.db()
            .update_conversation_state(
                "parent",
                &ConvState::ContextExhausted {
                    summary: "ran out of context".to_string(),
                },
            )
            .await
            .expect("set context-exhausted");
        // Wire the continuation edge the chain walk reads.
        wire_continuation(&mgr, "parent", "leaf").await;
        // Refresh the in-memory row so `continued_in_conv_id` is populated.
        let parent = mgr.db().get_conversation("parent").await.expect("get");
        assert_eq!(
            parent.continued_in_conv_id.as_deref(),
            Some("leaf"),
            "precondition: parent is continued by the leaf"
        );

        // The leaf (the live continuation) is being abandoned/cleaned: it is
        // the excluded_conv_id. With nothing else live on the chain, the
        // continued ContextExhausted parent must NOT own the scope, so the
        // leaf's worktree can be removed.
        assert!(
            !mgr.scope_has_live_conversation_excluding(&scope, "leaf")
                .await
                .unwrap(),
            "a CONTINUED ContextExhausted parent does not own the scope while its \
             continuation (the leaf) is being cleaned up"
        );

        // Counterpart: while the live continuation (leaf) is NOT the one being
        // cleaned (an unrelated sibling is), the live leaf still owns the
        // shared scope — the continued parent transferred ownership to it, so
        // the worktree stays preserved.
        create_handleless_work_conv(&mgr, "sibling", worktree, Some("parent")).await;
        assert!(
            mgr.scope_has_live_conversation_excluding(&scope, "sibling")
                .await
                .unwrap(),
            "the live continuation (leaf) owns the scope; deleting an unrelated \
             sibling must not tear it down"
        );
    }

    #[tokio::test]
    async fn handed_off_never_reacquires_scope_from_terminal_successor() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        // Parent handed off to a successor that itself reached a terminal
        // state — the chain has no live owner downstream.
        let scope = create_handleless_work_conv(&mgr, "parent", worktree, None).await;
        create_handleless_work_conv(&mgr, "successor", worktree, Some("parent")).await;
        mgr.db()
            .update_conversation_state(
                "parent",
                &ConvState::HandedOff {
                    successor_conv_id: "successor".to_string(),
                },
            )
            .await
            .expect("set handed-off");
        mgr.db()
            .update_conversation_state("successor", &ConvState::Terminal)
            .await
            .expect("terminate successor");
        // Wire the continuation edge the chain walk reads.
        wire_continuation(&mgr, "parent", "successor").await;

        assert!(
            !mgr.scope_has_live_conversation(&scope).await.unwrap(),
            "HandedOff permanently transfers ownership; a terminal successor leaves \
             the scope unowned and eligible for cleanup"
        );
    }

    #[tokio::test]
    async fn actual_direct_handoff_keeps_resource_scope_live_until_successor_terminates() {
        let mgr = test_manager().await;
        let parent = mgr
            .db()
            .create_conversation_with_project(
                "direct-cleanup",
                "direct-cleanup",
                "/tmp",
                false,
                None,
                None,
                None,
                &ConvMode::Direct,
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
            )
            .await
            .unwrap();
        let scope = ResourceScopeKey::Work(parent.attached_work_scope_id.clone().unwrap());
        mgr.db()
            .update_conversation_state(
                &parent.id,
                &ConvState::ContextExhausted {
                    summary: "continue".into(),
                },
            )
            .await
            .unwrap();
        let crate::db::ContinueOutcome::Created(child) =
            mgr.db().continue_conversation(&parent.id).await.unwrap()
        else {
            panic!();
        };
        mgr.db()
            .update_conversation_state(
                &parent.id,
                &ConvState::HandedOff {
                    successor_conv_id: child.id.clone(),
                },
            )
            .await
            .unwrap();
        assert_eq!(conversation_resource_scope(&child), Some(scope.clone()));
        assert!(mgr
            .scope_has_live_conversation_excluding(&scope, &parent.id)
            .await
            .unwrap());
        assert!(!mgr
            .scope_has_live_conversation_excluding(&scope, &child.id)
            .await
            .unwrap());
        mgr.db()
            .update_conversation_state(
                &child.id,
                &ConvState::Failed {
                    error: "finished".into(),
                    error_kind: crate::db::ErrorKind::InvalidRequest,
                },
            )
            .await
            .unwrap();
        assert!(!mgr.scope_has_live_conversation(&scope).await.unwrap());
    }

    #[tokio::test]
    async fn handed_off_scope_is_owned_only_by_live_continuation() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        let scope = create_handleless_work_conv(&mgr, "parent", worktree, None).await;
        create_handleless_work_conv(&mgr, "successor", worktree, Some("parent")).await;
        mgr.db()
            .update_conversation_state(
                "parent",
                &ConvState::HandedOff {
                    successor_conv_id: "successor".to_string(),
                },
            )
            .await
            .expect("set handed-off");
        // successor stays non-terminal (live).
        wire_continuation(&mgr, "parent", "successor").await;

        assert!(
            !mgr.scope_has_live_conversation_excluding(&scope, "successor")
                .await
                .unwrap(),
            "excluding the live successor exposes that HandedOff itself is not an owner"
        );

        // Deleting an unrelated leaf while the successor is still live: the
        // successor owns the scope.
        create_handleless_work_conv(&mgr, "leaf", worktree, Some("parent")).await;
        assert!(
            mgr.scope_has_live_conversation_excluding(&scope, "leaf")
                .await
                .unwrap(),
            "the live continuation owns the scope"
        );
    }

    /// Helper: wire a `continued_in_conv_id` edge `from` → `to`.
    async fn wire_continuation(mgr: &RuntimeManager, from: &str, to: &str) {
        let product_conversation_id = mgr
            .db()
            .get_conversation(from)
            .await
            .expect("get predecessor")
            .product_conversation_id;
        let mut tx = mgr
            .db()
            .pool()
            .begin()
            .await
            .expect("begin continuation fixture");
        sqlx::query("PRAGMA defer_foreign_keys = ON")
            .execute(&mut *tx)
            .await
            .expect("defer fixture foreign keys");
        sqlx::query(
            "INSERT INTO product_continuation_reservations (
                 predecessor_conversation_id, successor_conversation_id, product_conversation_id
             ) VALUES (?1, ?2, ?3)",
        )
        .bind(from)
        .bind(to)
        .bind(product_conversation_id.as_str())
        .execute(&mut *tx)
        .await
        .expect("reserve continuation edge");
        sqlx::query("UPDATE conversations SET continued_in_conv_id = ?1 WHERE id = ?2")
            .bind(to)
            .bind(from)
            .execute(&mut *tx)
            .await
            .expect("wire continuation");
        sqlx::query(
            "UPDATE conversations
             SET runtime_role = 'user', parent_conversation_id = NULL
             WHERE id = ?1 AND product_conversation_id = ?2",
        )
        .bind(to)
        .bind(product_conversation_id.as_str())
        .execute(&mut *tx)
        .await
        .expect("promote continuation transcript");
        sqlx::query(
            "DELETE FROM product_continuation_reservations
             WHERE predecessor_conversation_id = ?1",
        )
        .bind(from)
        .execute(&mut *tx)
        .await
        .expect("consume continuation reservation");
        tx.commit().await.expect("commit continuation fixture");
    }

    async fn set_context_exhausted(mgr: &RuntimeManager, id: &str) {
        mgr.db()
            .update_conversation_state(
                id,
                &ConvState::ContextExhausted {
                    summary: "ran out of context".to_string(),
                },
            )
            .await
            .expect("set context-exhausted");
    }

    /// Multi-hop regression: A→B→C where A and B are BOTH
    /// `ContextExhausted`-and-continued and C (the live leaf) is the row being
    /// cleaned up. An intermediate continued `ContextExhausted` (B) must NOT
    /// count as a live owner merely for being `ContextExhausted` — it ceded to
    /// its own downstream chain (C), which is excluded. With nothing live left,
    /// the scope is NOT owned, so the preserved worktree is removable. Before
    /// the fix B (then A) kept the worktree alive, leaking it after the live
    /// leaf was gone.
    #[tokio::test]
    async fn multi_hop_continued_context_exhausted_chain_does_not_block_leaf_cleanup() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        // A → B → C, all on the shared worktree.
        let scope = create_handleless_work_conv(&mgr, "A", worktree, None).await;
        create_handleless_work_conv(&mgr, "B", worktree, Some("A")).await;
        create_handleless_work_conv(&mgr, "C", worktree, Some("A")).await;
        set_context_exhausted(&mgr, "A").await;
        set_context_exhausted(&mgr, "B").await;
        wire_continuation(&mgr, "A", "B").await;
        wire_continuation(&mgr, "B", "C").await;

        // Preconditions: both intermediate nodes are continued.
        let a = mgr.db().get_conversation("A").await.expect("get A");
        let b = mgr.db().get_conversation("B").await.expect("get B");
        assert_eq!(a.continued_in_conv_id.as_deref(), Some("B"));
        assert_eq!(b.continued_in_conv_id.as_deref(), Some("C"));

        // C (the live leaf) is being deleted/abandoned: it is excluded. No
        // non-excluded member of the chain qualifies as a live owner, so the
        // worktree must be removable.
        assert!(
            !mgr.scope_has_live_conversation_excluding(&scope, "C")
                .await
                .unwrap(),
            "deleting the live leaf C of A→B→C (A,B both continued ContextExhausted) \
             must leave no live owner — an intermediate continued ContextExhausted \
             must not keep the worktree alive"
        );
    }

    /// Counterpart to the multi-hop fix: in A→B→C with A and B both
    /// `ContextExhausted`-and-continued and C still LIVE, deleting an UNRELATED
    /// sibling must not tear the worktree down — the live leaf C owns the scope,
    /// and ownership is correctly attributed through the two-hop chain.
    #[tokio::test]
    async fn multi_hop_chain_with_live_leaf_preserves_scope_for_unrelated_delete() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        let scope = create_handleless_work_conv(&mgr, "A", worktree, None).await;
        create_handleless_work_conv(&mgr, "B", worktree, Some("A")).await;
        create_handleless_work_conv(&mgr, "C", worktree, Some("A")).await; // stays non-terminal (live)
        set_context_exhausted(&mgr, "A").await;
        set_context_exhausted(&mgr, "B").await;
        wire_continuation(&mgr, "A", "B").await;
        wire_continuation(&mgr, "B", "C").await;

        // Unrelated sibling on the same worktree, the one being deleted.
        create_handleless_work_conv(&mgr, "sibling", worktree, Some("A")).await;

        assert!(
            mgr.scope_has_live_conversation_excluding(&scope, "sibling")
                .await
                .unwrap(),
            "the live leaf C of A→B→C owns the shared worktree; deleting an unrelated \
             sibling must not tear it down"
        );
    }

    /// A non-terminal sibling on a DIFFERENT worktree must not preserve this
    /// scope — the DB query is keyed on `worktree_path`, so unrelated live
    /// conversations are not false positives.
    #[tokio::test]
    async fn sibling_on_other_worktree_does_not_preserve_scope() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";

        let scope = create_handleless_work_conv(&mgr, "leaf", worktree, None).await;
        create_handleless_work_conv(&mgr, "unrelated", "/repo/.phoenix/worktrees/other", None)
            .await;

        assert!(
            !mgr.scope_has_live_conversation_excluding(&scope, "leaf")
                .await
                .unwrap(),
            "a live conversation on a different worktree does not own this scope"
        );
    }

    /// A genuinely absent work-scope row (`DbError::ConversationNotFound`) is
    /// `Ok(false)` — a definitive
    /// "not live", not an error. A non-NotFound DB error propagates as
    /// `Err` instead, leaving each caller to pick its policy (idle reaper
    /// preserves, cleanup cascade fails the operation). That error path
    /// needs DB fault injection the in-memory test DB does not expose, so it
    /// is exercised at the caller layer (`handlers.rs` cascade tests) and by
    /// inspection of the match arm rather than a unit test here.
    #[tokio::test]
    async fn missing_conversation_scope_is_not_live() {
        let mgr = test_manager().await;
        let scope = ResourceScopeKey::Work(phoenix_core::work_scope::WorkScopeId::new());
        assert!(
            !mgr.scope_has_live_conversation(&scope).await.unwrap(),
            "an absent conversation row resolves to not-live"
        );
    }

    /// An unreadable DB makes liveness unknowable: a non-NotFound error
    /// propagates as `Err` rather than being swallowed to a bool. This is the
    /// input the idle-reaper hook maps to "preserve" (its `Err => true` arm)
    /// and the cleanup cascade maps to "fail the operation". Fault injection:
    /// closing the pool makes the worktree query fail with a non-NotFound
    /// `DbError`.
    #[tokio::test]
    async fn unreadable_db_propagates_error_for_caller_policy() {
        let mgr = test_manager().await;
        let worktree = "/repo/.phoenix/worktrees/shared";
        let scope = create_handleless_work_conv(&mgr, "owner", worktree, None).await;

        mgr.db().pool().close().await;

        assert!(
            mgr.scope_has_live_conversation(&scope).await.is_err(),
            "an unreadable DB must surface as Err, not a swallowed bool — the \
             idle reaper preserves on Err, the cascade fails on Err"
        );
    }
}
