//! Mock implementations for testing
//!
//! These mocks enable integration testing without real I/O.

use super::traits::*;
use crate::db::{Message, MessageContent, MessageType, UsageData};
use crate::state_machine::state::SubAgentOutcome;
use crate::state_machine::ConvState;
use crate::tools::browser::BrowserSessionManager;
use crate::tools::{ToolContext, ToolOutput};
use async_trait::async_trait;
use phoenix_core::domain::db_schema::FinalizedToolResult;
use phoenix_core::domain::sm_event::{DirectTurnAttemptAuthority, PreparedDirectTurnPayload};
use phoenix_db::workflow::DirectTurnMaterializationEligibility;
use phoenix_llm::ModelRegistry;
use phoenix_llm::{LlmError, LlmRequest, LlmResponse, PromptCacheKey, ToolDefinition};
use phoenix_workflow::Timestamp;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

// ============================================================================
// Mock LLM Client
// ============================================================================

/// Mock LLM client that returns queued responses
#[allow(dead_code)]
pub struct MockLlmClient {
    responses: Mutex<VecDeque<Result<LlmResponse, LlmError>>>,
    freeze_failure: Mutex<Option<LlmError>>,
    input_counts: Mutex<VecDeque<phoenix_llm::ProviderInputCount>>,
    counted_requests: Mutex<Vec<LlmRequest>>,
    model_id: String,
    /// Record of all requests made
    pub requests: Mutex<Vec<LlmRequest>>,
    request_count_tx: tokio::sync::watch::Sender<u64>,
}

#[allow(dead_code)]
impl MockLlmClient {
    pub fn new(model_id: impl Into<String>) -> Self {
        let (request_count_tx, _) = tokio::sync::watch::channel(0);
        Self {
            responses: Mutex::new(VecDeque::new()),
            freeze_failure: Mutex::new(None),
            input_counts: Mutex::new(VecDeque::new()),
            counted_requests: Mutex::new(Vec::new()),
            model_id: model_id.into(),
            requests: Mutex::new(Vec::new()),
            request_count_tx,
        }
    }

    /// Queue a successful response
    pub fn queue_response(&self, response: LlmResponse) {
        self.responses.lock().unwrap().push_back(Ok(response));
    }

    /// Queue an error response
    pub fn queue_error(&self, error: LlmError) {
        self.responses.lock().unwrap().push_back(Err(error));
    }

    pub fn queue_input_count(&self, count: phoenix_llm::ProviderInputCount) {
        self.input_counts.lock().unwrap().push_back(count);
    }

    pub fn recorded_counts(&self) -> Vec<LlmRequest> {
        self.counted_requests.lock().unwrap().clone()
    }

    pub fn fail_freeze_once(&self, error: LlmError) {
        *self.freeze_failure.lock().unwrap() = Some(error);
    }

    /// Get recorded requests
    pub fn recorded_requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn subscribe_request_count(&self) -> tokio::sync::watch::Receiver<u64> {
        self.request_count_tx.subscribe()
    }
}

#[async_trait]
impl LlmClient for MockLlmClient {
    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError> {
        let failure = self.freeze_failure.lock().unwrap().take();
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(self)
    }

    async fn count_input(
        &self,
        request: &LlmRequest,
    ) -> Result<Option<phoenix_llm::ProviderInputCount>, LlmError> {
        self.counted_requests.lock().unwrap().push(request.clone());
        Ok(self.input_counts.lock().unwrap().pop_front())
    }

    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        self.requests.lock().unwrap().push(request.clone());
        self.request_count_tx.send_modify(|count| *count += 1);
        let result = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(LlmError::network("No mock response queued")));
        if result.as_ref().is_ok_and(|response| {
            response.content.iter().all(|block| {
                !matches!(block, phoenix_llm::ContentBlock::Text { text } if !text.trim().is_empty())
            })
        }) {
            if let Some(telemetry) = request.telemetry.as_ref() {
                telemetry.attempt_capture.begin(
                    telemetry,
                    "mock",
                    &self.model_id,
                    phoenix_llm::LlmTransport::InProcess,
                );
                let _ = telemetry.attempt_capture.finalize(
                    phoenix_llm::LlmAttemptFinalization {
                        stream: None,
                        outcome: phoenix_llm::LlmAttemptOutcome::Success,
                    },
                );
            }
        }
        if matches!(
            result.as_ref().err().map(|error| error.kind),
            Some(phoenix_llm::LlmErrorKind::TimedOut)
        ) {
            if let Some(telemetry) = request.telemetry.as_ref() {
                telemetry.attempt_capture.begin(
                    telemetry,
                    "mock",
                    &self.model_id,
                    phoenix_llm::LlmTransport::InProcess,
                );
                let _ = telemetry
                    .attempt_capture
                    .finalize_timed_out(std::time::Duration::from_secs(600));
            }
        }
        result
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

// ============================================================================
// Streaming Mock LLM Client
// ============================================================================

/// Mock streaming LLM client used by the task 24683 regression test.
///
/// Emits a burst of `TokenChunk::Text` events on `complete_streaming` and
/// then returns a single text `LlmResponse`. Combined with the executor's
/// `forwarder_handle.await` barrier, every `SseEvent::Token` should arrive
/// on the outer broadcast channel *before* the resulting `SseEvent::Message`.
#[allow(dead_code)]
pub struct StreamingMockLlmClient {
    model_id: String,
    token_count: usize,
    final_text: String,
}

#[allow(dead_code)]
impl StreamingMockLlmClient {
    pub fn new(token_count: usize, final_text: impl Into<String>) -> Self {
        Self {
            model_id: "streaming-mock".to_string(),
            token_count,
            final_text: final_text.into(),
        }
    }
}

#[async_trait]
impl LlmClient for StreamingMockLlmClient {
    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError> {
        Ok(self)
    }

    async fn complete(&self, _request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        // Not used — complete_streaming is the intended path.
        Err(LlmError::network(
            "StreamingMockLlmClient only supports complete_streaming",
        ))
    }

    async fn complete_streaming(
        &self,
        _request: &LlmRequest,
        chunk_tx: &tokio::sync::mpsc::Sender<phoenix_llm::TokenChunk>,
    ) -> Result<LlmResponse, LlmError> {
        // Emit the burst. Each send is a fire-and-forget into the broadcast
        // channel; the forwarder task reads and re-broadcasts as
        // `SseEvent::Token`. The count is deliberately large so the forwarder
        // provably has pending work when `complete_streaming` returns.
        for i in 0..self.token_count {
            let _ = chunk_tx
                .send(phoenix_llm::TokenChunk::Text(format!("chunk{i} ")))
                .await;
        }
        Ok(LlmResponse {
            provider_replay: None,
            content: vec![phoenix_llm::ContentBlock::text(self.final_text.clone())],
            end_turn: true,
            usage: phoenix_llm::Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        })
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }
}

// ============================================================================
// Mock Tool Executor
// ============================================================================

type PreparationReadGate = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<Result<(), String>>,
);

#[derive(Default)]
struct PreparationReadBarrier(Mutex<Option<(usize, PreparationReadGate)>>);

impl PreparationReadBarrier {
    fn hold(
        &self,
        after: usize,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        let (started, entered) = tokio::sync::oneshot::channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        *self.0.lock().unwrap() = Some((after, (started, wait)));
        (entered, release)
    }

    async fn wait(&self) -> Result<(), String> {
        let gate = {
            let mut slot = self.0.lock().unwrap();
            match slot.as_mut() {
                Some((after, _)) if *after > 0 => {
                    *after -= 1;
                    None
                }
                _ => slot.take(),
            }
        };
        if let Some((_, (started, release))) = gate {
            let _ = started.send(());
            release
                .await
                .map_err(|_| "preparation read gate disappeared")??;
        }
        Ok(())
    }
}

/// Mock tool executor with predefined outputs
#[allow(dead_code)]
pub struct MockToolExecutor {
    outputs: HashMap<String, ToolOutput>,
    definitions_gate: PreparationReadBarrier,
    definitions: Vec<ToolDefinition>,
    clearable: std::collections::HashSet<String>,
    /// Record of tool executions
    pub executions: Mutex<Vec<(String, Value)>>,
    work_definitions: Vec<ToolDefinition>,
    /// Number of Work tool-set upgrades requested
    pub work_upgrades: std::sync::atomic::AtomicUsize,
}

#[allow(dead_code)]
impl MockToolExecutor {
    pub fn new() -> Self {
        Self {
            outputs: HashMap::new(),
            definitions_gate: PreparationReadBarrier::default(),
            definitions: Vec::new(),
            clearable: std::collections::HashSet::new(),
            executions: Mutex::new(Vec::new()),
            work_definitions: Vec::new(),
            work_upgrades: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Add a clearable tool that exists only after the Work upgrade.
    pub fn with_work_tool(mut self, name: &str) -> Self {
        self.work_definitions.push(ToolDefinition {
            name: name.to_string(),
            description: String::new(),
            input_schema: serde_json::json!({}),
            defer_loading: false,
        });
        self
    }

    fn upgraded_definitions(&self) -> &[ToolDefinition] {
        if self.work_upgrades.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            &self.work_definitions
        } else {
            &[]
        }
    }

    pub fn hold_next_definitions(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        self.definitions_gate.hold(0)
    }

    /// Add a tool with a predefined output
    pub fn with_tool(mut self, name: impl Into<String>, output: ToolOutput) -> Self {
        let name = name.into();
        self.definitions.push(ToolDefinition {
            name: name.clone(),
            description: format!("Mock {name}"),
            input_schema: serde_json::json!({ "type": "object", "properties": {} }),
            defer_loading: false,
        });
        self.outputs.insert(name, output);
        self
    }

    /// Mark `name` as a clearable tool (its stale results may be cleared).
    pub fn with_clearable_tool(mut self, name: impl Into<String>) -> Self {
        self.clearable.insert(name.into());
        self
    }

    /// Get recorded executions
    pub fn recorded_executions(&self) -> Vec<(String, Value)> {
        self.executions.lock().unwrap().clone()
    }
}

impl Default for MockToolExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolExecutor for MockToolExecutor {
    fn upgrade_to_work_mode(&self) {
        self.work_upgrades
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    async fn execute(
        &self,
        call: crate::runtime::deny_gate::CheckedToolCall,
        _ctx: ToolContext,
    ) -> Option<ToolOutput> {
        let (name, input) = call.into_parts();
        self.executions.lock().unwrap().push((name.clone(), input));
        self.outputs.get(&name).cloned()
    }

    async fn definitions(&self) -> Vec<ToolDefinition> {
        self.definitions_gate
            .wait()
            .await
            .expect("definitions barrier released");
        let mut definitions = self.definitions.clone();
        definitions.extend_from_slice(self.upgraded_definitions());
        definitions
    }

    fn clearable_tool_names(&self) -> std::collections::HashSet<String> {
        let mut names = self.clearable.clone();
        names.extend(self.upgraded_definitions().iter().map(|d| d.name.clone()));
        names
    }
}

pub struct GatedDefinitionsToolExecutor {
    definitions_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    definitions_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

impl GatedDefinitionsToolExecutor {
    pub fn new() -> (
        Arc<Self>,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        (
            Arc::new(Self {
                definitions_started: Mutex::new(Some(started_tx)),
                definitions_release: Mutex::new(Some(release_rx)),
            }),
            started_rx,
            release_tx,
        )
    }
}

#[async_trait]
impl ToolExecutor for GatedDefinitionsToolExecutor {
    async fn execute(
        &self,
        _call: crate::runtime::deny_gate::CheckedToolCall,
        _ctx: ToolContext,
    ) -> Option<ToolOutput> {
        None
    }

    async fn definitions(&self) -> Vec<ToolDefinition> {
        if let Some(started) = self.definitions_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.definitions_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        Vec::new()
    }
}

// ============================================================================
// Delayed Mock LLM Client (for cancellation testing)
// ============================================================================

use std::time::Duration;
use tokio::sync::Notify;

/// Mock LLM client with configurable delay (for testing cancellation)
pub struct DelayedMockLlmClient {
    inner: MockLlmClient,
    delay: Duration,
    /// Notified when request starts (for test synchronization)
    pub request_started: Arc<Notify>,
}

impl DelayedMockLlmClient {
    pub fn new(model_id: impl Into<String>, delay: Duration) -> Self {
        Self {
            inner: MockLlmClient::new(model_id),
            delay,
            request_started: Arc::new(Notify::new()),
        }
    }

    pub fn queue_response(&self, response: LlmResponse) {
        self.inner.queue_response(response);
    }
}

#[async_trait]
impl LlmClient for DelayedMockLlmClient {
    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError> {
        Ok(self)
    }

    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        self.inner.requests.lock().unwrap().push(request.clone());
        self.request_started.notify_waiters();
        // test-timing-allow: configurable LLM latency is the behavior exercised by cancellation tests
        phoenix_time::timer::sleep(self.delay).await;
        self.inner
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(LlmError::network("No mock response queued")))
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }
}

// ============================================================================
// Delayed Mock Tool Executor (for cancellation testing)
// ============================================================================

/// Mock tool executor with configurable delay
pub struct DelayedMockToolExecutor {
    inner: MockToolExecutor,
    delay: Duration,
    /// Notified when execution starts
    pub execution_started: Arc<Notify>,
}

impl DelayedMockToolExecutor {
    pub fn new(delay: Duration) -> Self {
        Self {
            inner: MockToolExecutor::new(),
            delay,
            execution_started: Arc::new(Notify::new()),
        }
    }

    pub fn with_tool(mut self, name: impl Into<String>, output: ToolOutput) -> Self {
        self.inner = self.inner.with_tool(name, output);
        self
    }
}

#[async_trait]
impl ToolExecutor for DelayedMockToolExecutor {
    async fn execute(
        &self,
        call: crate::runtime::deny_gate::CheckedToolCall,
        ctx: ToolContext,
    ) -> Option<ToolOutput> {
        let (name, input) = call.into_parts();
        self.inner
            .executions
            .lock()
            .unwrap()
            .push((name.clone(), input));
        self.execution_started.notify_waiters();

        // Race between delay and cancellation
        tokio::select! {
            () = phoenix_time::timer::sleep(self.delay) => {
                self.inner.outputs.get(&name).cloned()
            }
            () = ctx.cancel.cancelled() => {
                Some(ToolOutput::error("[command cancelled]"))
            }
        }
    }

    async fn definitions(&self) -> Vec<ToolDefinition> {
        self.inner.definitions().await
    }
}

// ============================================================================
// Uncooperative Mock Tool Executor (for liveness testing)
// ============================================================================

/// Mock tool executor that DELIBERATELY ignores its cancellation token,
/// modelling a tool stuck in a blocking child process or syscall whose
/// `execute()` never returns until externally released.
///
/// Unlike [`DelayedMockToolExecutor`] — which cooperatively races
/// `ctx.cancel.cancelled()` — this executor never selects on the cancel
/// token. It notifies `execution_started` then awaits `release` (or, if
/// `release` is never fired, sleeps a long fixed duration). This pins the
/// liveness invariant: cancelling such a tool must still drive the
/// conversation back to `Idle`.
#[allow(dead_code)]
pub struct UncooperativeMockToolExecutor {
    inner: MockToolExecutor,
    /// Notified when execution starts (mirrors `DelayedMockToolExecutor`).
    pub execution_started: Arc<Notify>,
    /// When notified, lets a stuck `execute()` return. Tests may leave this
    /// un-fired to model a permanently blocked tool.
    pub release: Arc<Notify>,
}

#[allow(dead_code)]
impl UncooperativeMockToolExecutor {
    pub fn new() -> Self {
        Self {
            inner: MockToolExecutor::new(),
            execution_started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }
    }

    pub fn with_tool(mut self, name: impl Into<String>, output: ToolOutput) -> Self {
        self.inner = self.inner.with_tool(name, output);
        self
    }
}

impl Default for UncooperativeMockToolExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolExecutor for UncooperativeMockToolExecutor {
    async fn execute(
        &self,
        call: crate::runtime::deny_gate::CheckedToolCall,
        ctx: ToolContext,
    ) -> Option<ToolOutput> {
        let (name, input) = call.into_parts();
        self.inner
            .executions
            .lock()
            .unwrap()
            .push((name.clone(), input));
        self.execution_started.notify_waiters();

        // Deliberately do NOT select on `ctx.cancel.cancelled()`. Hold a
        // reference so clippy doesn't flag the unused field, but never observe
        // it — that is the whole point of "uncooperative".
        let _ignored_cancel = &ctx.cancel;

        // Block until explicitly released, with a long backstop so a forgotten
        // release can't hang the suite indefinitely.
        let _ =
            phoenix_time::timer::timeout(Duration::from_secs(3600), self.release.notified()).await;
        self.inner.outputs.get(&name).cloned()
    }

    async fn definitions(&self) -> Vec<ToolDefinition> {
        self.inner.definitions().await
    }
}

// ============================================================================
// First-Call-Uncooperative Tool Executor (for stale-handle QA)
// ============================================================================

/// Tool executor that is uncooperative on its FIRST `execute()` (blocks forever,
/// ignoring its cancel token — modelling a wedged tool) and cooperative on every
/// subsequent call (returns the configured output immediately).
///
/// Used to pin the `tool_task_handle` lifecycle (task 08692, vector 3): after the
/// `CancellingTool` backstop aborts the wedged first task and forces Idle, a new
/// turn's new tool task must NOT be aborted by any stale handle/deadline.
#[allow(dead_code)]
pub struct FirstCallUncooperativeToolExecutor {
    inner: MockToolExecutor,
    call_count: std::sync::atomic::AtomicUsize,
    /// Notified each time `execute()` starts.
    pub execution_started: Arc<Notify>,
    /// Notified each time a cooperative (call >= 2) `execute()` returns.
    pub cooperative_completed: Arc<Notify>,
}

#[allow(dead_code)]
impl FirstCallUncooperativeToolExecutor {
    pub fn new() -> Self {
        Self {
            inner: MockToolExecutor::new(),
            call_count: std::sync::atomic::AtomicUsize::new(0),
            execution_started: Arc::new(Notify::new()),
            cooperative_completed: Arc::new(Notify::new()),
        }
    }

    pub fn with_tool(mut self, name: impl Into<String>, output: ToolOutput) -> Self {
        self.inner = self.inner.with_tool(name, output);
        self
    }
}

impl Default for FirstCallUncooperativeToolExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolExecutor for FirstCallUncooperativeToolExecutor {
    async fn execute(
        &self,
        call: crate::runtime::deny_gate::CheckedToolCall,
        ctx: ToolContext,
    ) -> Option<ToolOutput> {
        use std::sync::atomic::Ordering;
        let (name, input) = call.into_parts();
        self.inner
            .executions
            .lock()
            .unwrap()
            .push((name.clone(), input));
        let n = self.call_count.fetch_add(1, Ordering::SeqCst);
        self.execution_started.notify_waiters();

        if n == 0 {
            // First call: uncooperative — never observe the token, block on a
            // long backstop so a forgotten test can't hang the suite.
            let _ignored_cancel = &ctx.cancel;
            // test-timing-allow: first-call latency models a wedged tool task that must be aborted
            phoenix_time::timer::sleep(Duration::from_secs(3600)).await;
            self.inner.outputs.get(&name).cloned()
        } else {
            // Subsequent calls: cooperative and immediate.
            let out = self.inner.outputs.get(&name).cloned();
            self.cooperative_completed.notify_waiters();
            out
        }
    }

    async fn definitions(&self) -> Vec<ToolDefinition> {
        self.inner.definitions().await
    }
}

// ============================================================================
// In-Memory Storage
// ============================================================================

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct PreflightAuthoritativeUserMessageCall {
    pub authority: DirectTurnAttemptAuthority,
    pub payload: PreparedDirectTurnPayload,
    pub now: Timestamp,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct MaterializeAuthoritativeUserMessageCall {
    pub authority: DirectTurnAttemptAuthority,
    pub payload: PreparedDirectTurnPayload,
    pub sequence_id: i64,
    pub created_at: Timestamp,
    pub accepted_state: ConvState,
    pub state_updated_at: chrono::DateTime<chrono::Utc>,
    pub now: Timestamp,
}

type StoredSvgArtifacts = HashMap<
    (String, crate::tools::present_svg::SvgInvocationId),
    (crate::tools::present_svg::SvgArtifactReference, Vec<u8>),
>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolRoundPersistenceFault {
    Write,
    Replay,
    Commit,
    CommitAcknowledgement,
}

/// In-memory storage for testing
#[allow(dead_code)]
pub struct InMemoryStorage {
    tool_preparation_admission: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    tracking_observation_gate: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<i64>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    coordinator_authority:
        Mutex<Result<phoenix_core::domain::coordinator_authority::CoordinatorAuthority, String>>,
    coordinator_home: Mutex<Option<crate::work_scope::WorkScopeEnvironmentRecord>>,
    delegated_authority:
        Mutex<Option<phoenix_core::domain::coordinator_authority::CoordinatorAuthority>>,
    pub handoff_candidates: Mutex<Vec<crate::db::ContinuationHandoffCandidate>>,

    svg_artifacts: Mutex<StoredSvgArtifacts>,
    tool_admission_policies:
        Mutex<HashMap<String, phoenix_core::domain::tool_availability::ToolAvailability>>,
    tool_policy_read_gate: PreparationReadBarrier,
    tool_scope_read_gate: PreparationReadBarrier,
    self_goal_read_gate: PreparationReadBarrier,
    messages: Mutex<HashMap<String, Vec<Message>>>,
    pub question_settlements: Mutex<Vec<crate::runtime::traits::QuestionSettlementWrite>>,
    /// Outcomes returned, without writing, before settlements succeed.
    pub settle_question_outcomes: Mutex<
        std::collections::VecDeque<
            phoenix_db::workflow::LocalAuthorityResult<phoenix_db::QuestionSettlementOutcome>,
        >,
    >,
    states: Mutex<HashMap<String, ConvState>>,
    state_updated_ats: Mutex<HashMap<String, chrono::DateTime<chrono::Utc>>>,
    sub_agent_terminals: Mutex<
        HashMap<
            String,
            (
                phoenix_db::SubAgentTerminalCause,
                chrono::DateTime<chrono::Utc>,
            ),
        >,
    >,
    sub_agent_acceptances: Mutex<HashMap<String, (String, chrono::DateTime<chrono::Utc>)>>,
    modes: Mutex<HashMap<String, crate::db::ConvMode>>,
    cwds: Mutex<HashMap<String, String>>,
    approved_task_authorities:
        Mutex<HashMap<String, phoenix_core::task_handoff::ApprovedTaskSnapshot>>,
    approval_authority_unclassified: Mutex<bool>,
    approval_continuation:
        Mutex<Option<(String, phoenix_core::task_handoff::ApprovedTaskSnapshot)>>,
    fail_approval_authority_persistence: Mutex<bool>,
    next_msg_id: Mutex<u64>,
    accepted_continuation_handoff_message_ids: Mutex<HashMap<String, String>>,
    fail_continuation_handoff_provenance: Mutex<bool>,
    continuation_opening_reads: Mutex<HashMap<String, crate::db::ContinuationOpeningRead>>,
    complete_creation_job_results: Mutex<VecDeque<Result<crate::db::CreationCasOutcome, String>>>,
    complete_creation_job_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    complete_creation_job_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    steering_queues: Mutex<HashMap<String, Vec<crate::state_machine::event::SteerEntry>>>,
    clear_watermarks: Mutex<HashMap<String, i64>>,
    last_prompt_tokens: Mutex<HashMap<String, i64>>,
    transcript_generations: Mutex<HashMap<String, i64>>,
    prompt_snapshot_loads: AtomicUsize,
    prompt_tail_loads: AtomicUsize,
    fail_prompt_projection_load: AtomicBool,
    prompt_projection_load_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    prompt_projection_load_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    preflight_authoritative_user_message_results:
        Mutex<VecDeque<DirectTurnMaterializationEligibility>>,
    materialize_authoritative_user_message_results:
        Mutex<VecDeque<AuthoritativeUserMessageMaterialization>>,
    preflight_authoritative_user_message_calls: Mutex<Vec<PreflightAuthoritativeUserMessageCall>>,
    materialize_authoritative_user_message_calls:
        Mutex<Vec<MaterializeAuthoritativeUserMessageCall>>,
    materialize_authoritative_user_message_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    materialize_authoritative_user_message_release:
        Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    panic_authoritative_user_message_materialization: AtomicBool,
    active_direct_turn: Mutex<Option<crate::runtime::traits::LoadedActiveDirectTurn>>,
    settle_active_direct_turn_calls: Mutex<Vec<crate::runtime::traits::ActiveDirectTurnSettlement>>,
    settle_active_direct_turn_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    settle_active_direct_turn_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    settle_active_direct_turn_commit_error_once: Mutex<bool>,
    settle_active_direct_turn_failures: Mutex<usize>,
    terminal_obligation_calls: Mutex<Vec<phoenix_db::workflow::DirectTurnTerminalObligationInput>>,
    terminal_obligation_establishment_failures: Mutex<usize>,
    terminal_obligation_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    terminal_obligation_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    terminal_mutation_retired: Mutex<bool>,
    fail_state_snapshot: Mutex<bool>,
    fail_load_active_direct_turn: Mutex<bool>,
    settle_continuation_direct_turn_calls:
        Mutex<Vec<crate::runtime::traits::ContinuationDirectTurnSettlement>>,
    fail_continuation_commit: Mutex<bool>,
    fail_state_update: Mutex<bool>,
    fail_gated_state_update_once: AtomicBool,
    state_update_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    state_update_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    fail_tool_round_persist: Mutex<bool>,
    tool_round_persistence_fault: Mutex<Option<ToolRoundPersistenceFault>>,
    fail_steering_load: AtomicBool,
    tool_round_persist_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    tool_round_persist_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    fail_sub_agent_acceptance_once: Mutex<bool>,
    fail_sub_agent_terminal_after_allocation: Mutex<Option<String>>,
    fail_sub_agent_backstop: AtomicBool,
    unclassified_sub_agent_summary: AtomicBool,
    fail_message_add: Mutex<bool>,
    message_add_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    message_add_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    metrics_write_started: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    metrics_write_release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    llm_request_metrics: Mutex<Vec<phoenix_llm::LlmAttemptMetrics>>,
    turn_usages: Mutex<Vec<(String, phoenix_llm::Usage)>>,
    pub capacity_plans: Mutex<Vec<phoenix_core::domain::request_capacity::RequestCapacityPlan>>,
    provider_replay_updates:
        Mutex<Vec<phoenix_core::domain::provider_replay::ProviderReplayUpdate>>,
    metrics_written: tokio::sync::Notify,
    steering_drain_failures: Mutex<usize>,
    continuation_start_recovery_outcome: Mutex<Option<crate::db::ContinuationCommitOutcome>>,
    continuation_start_recovery_error: Mutex<bool>,
    continuation_commit_error_once: Mutex<bool>,
    // Fault injection for the clearing-assembly failure paths (REQ-STR-007).
    fail_watermark_read: Mutex<bool>,
    fail_watermark_write: Mutex<bool>,
}

#[allow(dead_code)]
impl InMemoryStorage {
    pub fn set_coordinator_home(&self, home: crate::work_scope::WorkScopeEnvironmentRecord) {
        *self.coordinator_home.lock().unwrap() = Some(home);
    }

    pub fn set_delegated_authority(
        &self,
        authority: phoenix_core::domain::coordinator_authority::CoordinatorAuthority,
    ) {
        *self.delegated_authority.lock().unwrap() = Some(authority);
    }

    pub fn set_coordinator_authority(
        &self,
        authority: Result<
            phoenix_core::domain::coordinator_authority::CoordinatorAuthority,
            String,
        >,
    ) {
        *self.coordinator_authority.lock().unwrap() = authority;
    }

    pub fn seed_tool_admission_policy(
        &self,
        conversation_id: &str,
        policy: phoenix_core::domain::tool_availability::ToolAvailability,
    ) {
        self.tool_admission_policies
            .lock()
            .unwrap()
            .insert(conversation_id.to_owned(), policy);
    }

    pub fn set_tool_preparation_admission(&self, admission: Arc<tokio::sync::Semaphore>) {
        *self.tool_preparation_admission.lock().unwrap() = Some(admission);
    }

    pub fn hold_next_tool_policy_read(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        self.tool_policy_read_gate.hold(0)
    }

    /// Hold the second read from now: the sibling after the first.
    pub fn hold_second_tool_policy_read(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        self.tool_policy_read_gate.hold(1)
    }

    pub fn hold_next_tool_scope_read(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        self.tool_scope_read_gate.hold(0)
    }

    /// Hold the second read from now: the sibling after the first.
    pub fn hold_second_tool_scope_read(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        self.tool_scope_read_gate.hold(1)
    }

    pub fn hold_next_self_goal_read(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<Result<(), String>>,
    ) {
        self.self_goal_read_gate.hold(0)
    }

    pub fn gate_tracking_observation(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<i64>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started, observed) = tokio::sync::oneshot::channel();
        let (release, wait) = tokio::sync::oneshot::channel();
        *self.tracking_observation_gate.lock().unwrap() = Some((started, wait));
        (observed, release)
    }

    pub fn new() -> Self {
        Self {
            tracking_observation_gate: Mutex::new(None),
            coordinator_authority: Mutex::new(Ok(
                phoenix_core::domain::coordinator_authority::CoordinatorAuthority::default(),
            )),
            coordinator_home: Mutex::new(None),
            delegated_authority: Mutex::new(None),
            handoff_candidates: Mutex::new(Vec::new()),
            svg_artifacts: Mutex::new(HashMap::new()),
            tool_admission_policies: Mutex::new(HashMap::new()),
            tool_preparation_admission: Mutex::default(),
            tool_policy_read_gate: PreparationReadBarrier::default(),
            tool_scope_read_gate: PreparationReadBarrier::default(),
            self_goal_read_gate: PreparationReadBarrier::default(),
            messages: Mutex::new(HashMap::new()),
            question_settlements: Mutex::new(Vec::new()),
            settle_question_outcomes: Mutex::default(),
            states: Mutex::new(HashMap::new()),
            state_updated_ats: Mutex::new(HashMap::new()),
            sub_agent_terminals: Mutex::new(HashMap::new()),
            sub_agent_acceptances: Mutex::new(HashMap::new()),
            modes: Mutex::new(HashMap::new()),
            cwds: Mutex::new(HashMap::new()),
            approved_task_authorities: Mutex::new(HashMap::new()),
            approval_authority_unclassified: Mutex::new(false),
            approval_continuation: Mutex::new(None),
            fail_approval_authority_persistence: Mutex::new(false),
            next_msg_id: Mutex::new(1),
            accepted_continuation_handoff_message_ids: Mutex::new(HashMap::new()),
            fail_continuation_handoff_provenance: Mutex::new(false),
            continuation_opening_reads: Mutex::new(HashMap::new()),
            complete_creation_job_results: Mutex::new(VecDeque::new()),
            complete_creation_job_started: Mutex::new(None),
            complete_creation_job_release: Mutex::new(None),
            steering_queues: Mutex::new(HashMap::new()),
            clear_watermarks: Mutex::new(HashMap::new()),
            last_prompt_tokens: Mutex::new(HashMap::new()),
            transcript_generations: Mutex::new(HashMap::new()),
            prompt_snapshot_loads: AtomicUsize::new(0),
            prompt_tail_loads: AtomicUsize::new(0),
            fail_prompt_projection_load: AtomicBool::new(false),
            prompt_projection_load_started: Mutex::new(None),
            prompt_projection_load_release: Mutex::new(None),
            preflight_authoritative_user_message_results: Mutex::new(VecDeque::new()),
            materialize_authoritative_user_message_results: Mutex::new(VecDeque::new()),
            preflight_authoritative_user_message_calls: Mutex::new(Vec::new()),
            materialize_authoritative_user_message_calls: Mutex::new(Vec::new()),
            materialize_authoritative_user_message_started: Mutex::new(None),
            materialize_authoritative_user_message_release: Mutex::new(None),
            panic_authoritative_user_message_materialization: AtomicBool::new(false),
            active_direct_turn: Mutex::new(None),
            settle_active_direct_turn_calls: Mutex::new(Vec::new()),
            settle_active_direct_turn_started: Mutex::new(None),
            settle_active_direct_turn_release: Mutex::new(None),
            settle_active_direct_turn_commit_error_once: Mutex::new(false),
            settle_active_direct_turn_failures: Mutex::new(0),
            terminal_obligation_calls: Mutex::new(Vec::new()),
            terminal_obligation_establishment_failures: Mutex::new(0),
            terminal_obligation_started: Mutex::new(None),
            terminal_obligation_release: Mutex::new(None),
            terminal_mutation_retired: Mutex::new(false),
            fail_state_snapshot: Mutex::new(false),
            fail_load_active_direct_turn: Mutex::new(false),
            settle_continuation_direct_turn_calls: Mutex::new(Vec::new()),
            fail_continuation_commit: Mutex::new(false),
            fail_state_update: Mutex::new(false),
            fail_gated_state_update_once: AtomicBool::new(false),
            state_update_started: Mutex::new(None),
            state_update_release: Mutex::new(None),
            fail_tool_round_persist: Mutex::new(false),
            tool_round_persistence_fault: Mutex::new(None),
            fail_steering_load: AtomicBool::new(false),
            tool_round_persist_started: Mutex::new(None),
            tool_round_persist_release: Mutex::new(None),
            fail_sub_agent_acceptance_once: Mutex::new(false),
            fail_sub_agent_terminal_after_allocation: Mutex::new(None),
            fail_sub_agent_backstop: AtomicBool::new(false),
            unclassified_sub_agent_summary: AtomicBool::new(false),
            fail_message_add: Mutex::new(false),
            message_add_started: Mutex::new(None),
            message_add_release: Mutex::new(None),
            metrics_write_started: Mutex::new(None),
            metrics_write_release: Mutex::new(None),
            llm_request_metrics: Mutex::new(Vec::new()),
            turn_usages: Mutex::new(Vec::new()),
            capacity_plans: Mutex::new(Vec::new()),
            provider_replay_updates: Mutex::new(Vec::new()),
            metrics_written: tokio::sync::Notify::new(),
            steering_drain_failures: Mutex::new(0),
            continuation_start_recovery_outcome: Mutex::new(None),
            continuation_start_recovery_error: Mutex::new(false),
            continuation_commit_error_once: Mutex::new(false),
            fail_watermark_read: Mutex::new(false),
            fail_watermark_write: Mutex::new(false),
        }
    }

    pub fn set_fail_continuation_commit(&self, fail: bool) {
        *self.fail_continuation_commit.lock().unwrap() = fail;
    }

    pub fn set_approval_continuation(
        &self,
        operation_id: &str,
        task: phoenix_core::task_handoff::ApprovedTaskSnapshot,
    ) {
        *self.approval_continuation.lock().unwrap() = Some((operation_id.to_string(), task));
    }

    pub fn set_approval_authority_unclassified(&self, unclassified: bool) {
        *self.approval_authority_unclassified.lock().unwrap() = unclassified;
    }

    pub fn set_fail_approval_authority_persistence(&self, fail: bool) {
        *self.fail_approval_authority_persistence.lock().unwrap() = fail;
    }

    pub fn set_accepted_continuation_handoff_message_id(&self, conv_id: &str, message_id: &str) {
        self.accepted_continuation_handoff_message_ids
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), message_id.to_string());
    }

    pub fn set_continuation_opening_read(
        &self,
        message_id: &str,
        opening: crate::db::ContinuationOpeningRead,
    ) {
        self.continuation_opening_reads
            .lock()
            .unwrap()
            .insert(message_id.to_string(), opening);
    }

    pub fn set_fail_continuation_handoff_provenance(&self, fail: bool) {
        *self.fail_continuation_handoff_provenance.lock().unwrap() = fail;
    }

    pub fn set_continuation_start_recovery_error(&self, error: bool) {
        *self.continuation_start_recovery_error.lock().unwrap() = error;
    }

    pub fn set_fail_state_update(&self, fail: bool) {
        *self.fail_state_update.lock().unwrap() = fail;
    }

    pub fn set_unclassified_sub_agent_summary(&self, unclassified: bool) {
        self.unclassified_sub_agent_summary
            .store(unclassified, Ordering::Relaxed);
    }

    pub fn set_fail_sub_agent_backstop(&self, fail: bool) {
        self.fail_sub_agent_backstop.store(fail, Ordering::Relaxed);
    }

    pub fn fail_gated_state_update_once(&self) {
        self.fail_gated_state_update_once
            .store(true, Ordering::Relaxed);
    }

    pub fn set_fail_tool_round_persist(&self, fail: bool) {
        *self.fail_tool_round_persist.lock().unwrap() = fail;
    }

    pub fn set_tool_round_persistence_fault(&self, fault: ToolRoundPersistenceFault) {
        *self.tool_round_persistence_fault.lock().unwrap() = Some(fault);
    }

    pub fn set_fail_steering_load(&self, fail: bool) {
        self.fail_steering_load.store(fail, Ordering::SeqCst);
    }

    /// The next terminal allocates its receipt's sequence, then fails with `error`.
    pub fn fail_sub_agent_terminal_after_allocation(&self, error: &str) {
        *self
            .fail_sub_agent_terminal_after_allocation
            .lock()
            .unwrap() = Some(error.to_string());
    }

    pub fn fail_sub_agent_acceptance_once(&self) {
        *self.fail_sub_agent_acceptance_once.lock().unwrap() = true;
    }

    pub fn sub_agent_acceptance_count(&self) -> usize {
        self.sub_agent_acceptances.lock().unwrap().len()
    }

    pub fn set_fail_message_add(&self, fail: bool) {
        *self.fail_message_add.lock().unwrap() = fail;
    }

    pub fn set_fail_prompt_projection_load(&self, fail: bool) {
        self.fail_prompt_projection_load
            .store(fail, Ordering::SeqCst);
    }

    pub fn replace_message_content(
        &self,
        conv_id: &str,
        message_id: &str,
        content: MessageContent,
    ) {
        let mut messages = self.messages.lock().unwrap();
        let message = messages
            .get_mut(conv_id)
            .and_then(|messages| {
                messages
                    .iter_mut()
                    .find(|message| message.message_id == message_id)
            })
            .expect("message must exist");
        message.message_type = content.message_type();
        message.content = content;
    }

    pub fn gate_prompt_projection_load(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.prompt_projection_load_started.lock().unwrap() = Some(started_tx);
        *self.prompt_projection_load_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn gate_state_update(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.state_update_started.lock().unwrap() = Some(started_tx);
        *self.state_update_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn gate_tool_round_persist(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.tool_round_persist_started.lock().unwrap() = Some(started_tx);
        *self.tool_round_persist_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn gate_message_add(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.message_add_started.lock().unwrap() = Some(started_tx);
        *self.message_add_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn gate_metrics_write(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.metrics_write_started.lock().unwrap() = Some(started_tx);
        *self.metrics_write_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn recorded_llm_request_metrics(&self) -> Vec<phoenix_llm::LlmAttemptMetrics> {
        self.llm_request_metrics.lock().unwrap().clone()
    }

    pub async fn wait_for_metrics_write(&self) {
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(5),
            self.metrics_written.notified(),
        )
        .await
        .expect("metrics write completes before the liveness guard");
    }

    pub fn set_steering_drain_failures(&self, failures: usize) {
        *self.steering_drain_failures.lock().unwrap() = failures;
    }

    pub fn set_continuation_start_recovery_outcome(
        &self,
        outcome: crate::db::ContinuationCommitOutcome,
    ) {
        *self.continuation_start_recovery_outcome.lock().unwrap() = Some(outcome);
    }

    pub fn set_continuation_commit_error_once(&self) {
        *self.continuation_commit_error_once.lock().unwrap() = true;
    }

    pub fn set_settle_active_direct_turn_commit_error_once(&self) {
        *self
            .settle_active_direct_turn_commit_error_once
            .lock()
            .unwrap() = true;
    }

    pub fn set_settle_active_direct_turn_failures(&self, failures: usize) {
        *self.settle_active_direct_turn_failures.lock().unwrap() = failures;
    }

    pub fn gate_terminal_obligation(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.terminal_obligation_started.lock().unwrap() = Some(started_tx);
        *self.terminal_obligation_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn recorded_terminal_obligations(
        &self,
    ) -> Vec<phoenix_db::workflow::DirectTurnTerminalObligationInput> {
        self.terminal_obligation_calls.lock().unwrap().clone()
    }

    pub fn set_terminal_obligation_establishment_failures(&self, failures: usize) {
        *self
            .terminal_obligation_establishment_failures
            .lock()
            .unwrap() = failures;
    }

    pub fn set_terminal_mutation_retired(&self, retired: bool) {
        *self.terminal_mutation_retired.lock().unwrap() = retired;
    }

    pub fn set_fail_state_snapshot(&self, fail: bool) {
        *self.fail_state_snapshot.lock().unwrap() = fail;
    }

    pub fn set_fail_load_active_direct_turn(&self, fail: bool) {
        *self.fail_load_active_direct_turn.lock().unwrap() = fail;
    }

    /// Seed the most-recent-turn prompt size (the clearing pressure signal).
    pub fn set_last_prompt_tokens(&self, conv_id: &str, tokens: i64) {
        self.last_prompt_tokens
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), tokens);
    }

    pub fn set_transcript_generation(&self, conv_id: &str, generation: i64) {
        self.transcript_generations
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), generation);
    }

    pub fn prompt_projection_load_counts(&self) -> (usize, usize) {
        (
            self.prompt_snapshot_loads.load(Ordering::SeqCst),
            self.prompt_tail_loads.load(Ordering::SeqCst),
        )
    }

    /// Make `get_clear_watermark` return an error (test the read-failure path).
    pub fn set_fail_watermark_read(&self, fail: bool) {
        *self.fail_watermark_read.lock().unwrap() = fail;
    }

    /// Make `set_clear_watermark` return an error (test the write-failure path).
    pub fn set_fail_watermark_write(&self, fail: bool) {
        *self.fail_watermark_write.lock().unwrap() = fail;
    }

    /// Read back the persisted steering queue for a conversation (test-only).
    pub fn get_steering_queue(
        &self,
        conv_id: &str,
    ) -> Vec<crate::state_machine::event::SteerEntry> {
        self.steering_queues
            .lock()
            .unwrap()
            .get(conv_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Seed the persisted steering queue for a conversation (test-only).
    pub fn set_steering_queue(
        &self,
        conv_id: &str,
        queue: Vec<crate::state_machine::event::SteerEntry>,
    ) {
        self.steering_queues
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), queue);
    }

    /// Seed the `conv_mode` for a conversation (used by tests that need to
    /// exercise mode-aware effect handlers like `NotifyContextExhausted`).
    pub fn set_mode(&self, conv_id: &str, mode: crate::db::ConvMode) {
        self.modes.lock().unwrap().insert(conv_id.to_string(), mode);
    }

    /// Read back the stored `conv_mode` (test-only).
    pub fn get_mode(&self, conv_id: &str) -> Option<crate::db::ConvMode> {
        self.modes.lock().unwrap().get(conv_id).cloned()
    }

    /// Read back the stored cwd (test-only).
    pub fn get_cwd(&self, conv_id: &str) -> Option<String> {
        self.cwds.lock().unwrap().get(conv_id).cloned()
    }

    /// Get all messages for a conversation
    pub fn get_all_messages(&self, conv_id: &str) -> Vec<Message> {
        self.messages
            .lock()
            .unwrap()
            .get(conv_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Get current state for a conversation
    pub fn get_current_state(&self, conv_id: &str) -> Option<ConvState> {
        self.states.lock().unwrap().get(conv_id).cloned()
    }

    pub fn recorded_messages(&self) -> Vec<Message> {
        self.messages
            .lock()
            .unwrap()
            .values()
            .flatten()
            .cloned()
            .collect()
    }

    pub fn approved_task_authority(
        &self,
        conv_id: &str,
    ) -> Option<phoenix_core::task_handoff::ApprovedTaskSnapshot> {
        self.approved_task_authorities
            .lock()
            .unwrap()
            .get(conv_id)
            .cloned()
    }

    pub fn queue_complete_creation_job_result(
        &self,
        result: Result<crate::db::CreationCasOutcome, String>,
    ) {
        self.complete_creation_job_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    pub fn gate_complete_creation_job(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.complete_creation_job_started.lock().unwrap() = Some(started_tx);
        *self.complete_creation_job_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn queue_preflight_authoritative_user_message(
        &self,
        result: DirectTurnMaterializationEligibility,
    ) {
        self.preflight_authoritative_user_message_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    pub fn queue_materialize_authoritative_user_message(
        &self,
        result: AuthoritativeUserMessageMaterialization,
    ) {
        self.materialize_authoritative_user_message_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    pub fn panic_authoritative_user_message_materialization(&self) {
        self.panic_authoritative_user_message_materialization
            .store(true, Ordering::SeqCst);
    }

    pub fn gate_authoritative_user_message_materialization(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self
            .materialize_authoritative_user_message_started
            .lock()
            .unwrap() = Some(started_tx);
        *self
            .materialize_authoritative_user_message_release
            .lock()
            .unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn recorded_preflight_authoritative_user_message_calls(
        &self,
    ) -> Vec<PreflightAuthoritativeUserMessageCall> {
        self.preflight_authoritative_user_message_calls
            .lock()
            .unwrap()
            .clone()
    }

    pub fn set_active_direct_turn(&self, active: Option<crate::runtime::traits::ActiveDirectTurn>) {
        *self.active_direct_turn.lock().unwrap() =
            active.map(
                |active| crate::runtime::traits::LoadedActiveDirectTurn::Materialized {
                    canonical_message_id: "test-canonical-message".to_string(),
                    active,
                },
            );
    }

    pub fn set_unmaterialized_active_direct_turn(
        &self,
        active: crate::runtime::traits::ActiveDirectTurn,
    ) {
        *self.active_direct_turn.lock().unwrap() =
            Some(crate::runtime::traits::LoadedActiveDirectTurn::Unmaterialized { active });
    }

    pub fn recorded_settle_active_direct_turn_calls(
        &self,
    ) -> Vec<crate::runtime::traits::ActiveDirectTurnSettlement> {
        self.settle_active_direct_turn_calls.lock().unwrap().clone()
    }

    pub fn recorded_settle_continuation_direct_turn_calls(
        &self,
    ) -> Vec<crate::runtime::traits::ContinuationDirectTurnSettlement> {
        self.settle_continuation_direct_turn_calls
            .lock()
            .unwrap()
            .clone()
    }

    pub fn gate_active_direct_turn_settlement(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        *self.settle_active_direct_turn_started.lock().unwrap() = Some(started_tx);
        *self.settle_active_direct_turn_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }

    pub fn recorded_materialize_authoritative_user_message_calls(
        &self,
    ) -> Vec<MaterializeAuthoritativeUserMessageCall> {
        self.materialize_authoritative_user_message_calls
            .lock()
            .unwrap()
            .clone()
    }
}

impl InMemoryStorage {
    async fn persist_tool_round(
        &self,
        conv_id: &str,
        assistant: &Message,
        tool_results: &[FinalizedToolResult],
    ) -> Result<(), String> {
        if *self.fail_tool_round_persist.lock().unwrap() {
            return Err("injected tool round persist failure".to_string());
        }
        if let Some(started) = self.tool_round_persist_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.tool_round_persist_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        let mut messages = self.messages.lock().unwrap();
        let fault = *self.tool_round_persistence_fault.lock().unwrap();
        let mut bucket = messages.get(conv_id).cloned().unwrap_or_default();
        bucket.push(assistant.clone());
        if fault == Some(ToolRoundPersistenceFault::Write) {
            return Err("injected tool round row write failure".to_string());
        }
        for result in tool_results {
            bucket.push(result.row().clone());
        }
        if fault == Some(ToolRoundPersistenceFault::Commit) {
            return Err("injected tool round commit failure".to_string());
        }
        messages.insert(conv_id.to_string(), bucket);
        if fault == Some(ToolRoundPersistenceFault::CommitAcknowledgement) {
            return Err("injected lost tool round commit acknowledgement".to_string());
        }
        Ok(())
    }
}

impl Default for InMemoryStorage {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl MessageStore for InMemoryStorage {
    async fn append_coordinator_tracking_observation(
        &self,
        source: &str,
        sequence_id: i64,
        _now_us: i64,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<Option<Message>, String>> {
        let gate = self.tracking_observation_gate.lock().unwrap().take();
        if let Some((started, release)) = gate {
            let _ = started.send(sequence_id);
            let _ = release.await;
            let result = self
                .add_message_with_seq(
                    "gated-tracking-observation",
                    source,
                    sequence_id,
                    &MessageContent::User(crate::db::UserContent::meta(
                        "Tracking test observation",
                    )),
                    None,
                    None,
                )
                .await
                .map(Some);
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(result)
        } else {
            phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(None))
        }
    }

    async fn terminalize_sub_agent_cancellation_backstop(
        &self,
        _child_conversation_id: &str,
        cause: phoenix_db::SubAgentTerminalCause,
        _terminal_at: chrono::DateTime<chrono::Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<SubAgentOutcome, String>> {
        use phoenix_db::workflow::LocalAuthorityResult;
        if self.fail_sub_agent_backstop.load(Ordering::Relaxed) {
            LocalAuthorityResult::DurableFactUnclassified
        } else {
            let outcome = if cause == phoenix_db::SubAgentTerminalCause::TimedOut {
                SubAgentOutcome::TimedOut
            } else {
                SubAgentOutcome::Failure {
                    error: "Sub-agent did not report within the cancellation deadline".into(),
                    error_kind: crate::db::ErrorKind::Cancelled,
                }
            };
            LocalAuthorityResult::DurableFactEstablished(Ok(outcome))
        }
    }

    async fn persist_sub_agent_summary_and_accept(
        &self,
        message: &Message,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
        child_id: &str,
        accepted_at: chrono::DateTime<chrono::Utc>,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<(), String>> {
        use phoenix_db::workflow::LocalAuthorityResult;
        if self.unclassified_sub_agent_summary.load(Ordering::Relaxed) {
            return LocalAuthorityResult::DurableFactUnclassified;
        }
        if *self.fail_message_add.lock().unwrap() {
            return LocalAuthorityResult::DurableFactEstablished(Err(
                "injected summary write failure".into(),
            ));
        }
        match self
            .update_state_and_accept_sub_agent(
                &message.conversation_id,
                state,
                state_updated_at,
                child_id,
                accepted_at,
            )
            .await
        {
            Ok(()) => {
                self.messages
                    .lock()
                    .unwrap()
                    .entry(message.conversation_id.clone())
                    .or_default()
                    .push(message.clone());
                LocalAuthorityResult::DurableFactEstablished(Ok(()))
            }
            Err(error) => LocalAuthorityResult::DurableFactEstablished(Err(error)),
        }
    }

    async fn coordinator_authority(
        &self,
    ) -> Result<phoenix_core::domain::coordinator_authority::CoordinatorAuthority, String> {
        self.coordinator_authority.lock().unwrap().clone()
    }

    async fn coordinator_home_scope(
        &self,
    ) -> Result<Option<crate::work_scope::WorkScopeEnvironmentRecord>, String> {
        Ok(self.coordinator_home.lock().unwrap().clone())
    }

    async fn delegated_coordinator_authority(
        &self,
        _conversation_id: &str,
    ) -> Result<Option<phoenix_core::domain::coordinator_authority::CoordinatorAuthority>, String>
    {
        Ok(self.delegated_authority.lock().unwrap().clone())
    }

    async fn save_continuation_handoff_candidate(
        &self,
        candidate: &crate::db::ContinuationHandoffCandidate,
    ) -> Result<(), String> {
        self.handoff_candidates
            .lock()
            .unwrap()
            .push(candidate.clone());
        Ok(())
    }

    async fn read_message_continuation_opening(
        &self,
        message_id: &str,
    ) -> Result<Option<crate::db::ContinuationOpeningRead>, String> {
        if *self.fail_continuation_handoff_provenance.lock().unwrap() {
            return Err("injected continuation handoff provenance failure".into());
        }
        Ok(self
            .continuation_opening_reads
            .lock()
            .unwrap()
            .get(message_id)
            .cloned())
    }

    async fn has_pending_continuation_opening(&self, _conv_id: &str) -> Result<bool, String> {
        Ok(false)
    }

    async fn accepted_continuation_handoff_message_id(
        &self,
        conv_id: &str,
    ) -> Result<Option<String>, String> {
        if *self.fail_continuation_handoff_provenance.lock().unwrap() {
            return Err("injected continuation handoff provenance failure".to_string());
        }
        Ok(self
            .accepted_continuation_handoff_message_ids
            .lock()
            .unwrap()
            .get(conv_id)
            .cloned())
    }

    async fn add_message(
        &self,
        message_id: &str,
        conv_id: &str,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
    ) -> Result<Message, String> {
        let mut id_guard = self.next_msg_id.lock().unwrap();
        #[allow(clippy::cast_possible_wrap)]
        let seq_id = *id_guard as i64;
        *id_guard += 1;
        drop(id_guard);

        let msg = Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            message_id: message_id.to_string(),
            conversation_id: conv_id.to_string(),
            sequence_id: seq_id,
            message_type: content.message_type(),
            content: content.clone(),
            display_data: display_data.cloned(),
            usage_data: usage_data.cloned(),
            created_at: phoenix_time::utc_now(),
        };

        self.messages
            .lock()
            .unwrap()
            .entry(conv_id.to_string())
            .or_default()
            .push(msg.clone());

        Ok(msg)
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
        self.add_message_with_seq_and_origin(
            message_id,
            conv_id,
            sequence_id,
            content,
            display_data,
            usage_data,
            &phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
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
        if *self.fail_message_add.lock().unwrap() {
            return Err("injected message persistence failure".to_string());
        }
        if let Some(started) = self.message_add_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.message_add_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        // Keep the monotonic id counter at least as high as the provided
        // seq so any subsequent `add_message` call produces a strictly
        // greater id. Mirrors DB.add_message_with_seq semantics.
        {
            let mut id_guard = self.next_msg_id.lock().unwrap();
            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            let floor = (sequence_id as u64).saturating_add(1);
            if *id_guard < floor {
                *id_guard = floor;
            }
        }

        let msg = Message {
            origin: origin.clone(),
            message_id: message_id.to_string(),
            conversation_id: conv_id.to_string(),
            sequence_id,
            message_type: content.message_type(),
            content: content.clone(),
            display_data: display_data.cloned(),
            usage_data: usage_data.cloned(),
            created_at: phoenix_time::utc_now(),
        };

        self.messages
            .lock()
            .unwrap()
            .entry(conv_id.to_string())
            .or_default()
            .push(msg.clone());

        Ok(msg)
    }

    async fn add_message_with_seq_and_terminal_obligation(
        &self,
        message_id: &str,
        conv_id: &str,
        sequence_id: i64,
        content: &MessageContent,
        display_data: Option<&Value>,
        usage_data: Option<&UsageData>,
        _settlement: &crate::runtime::traits::ActiveDirectTurnSettlement,
        _hosted_discovered_tools: &[String],
    ) -> crate::runtime::traits::TerminalEvidenceEstablishment {
        if let Some(started) = self.terminal_obligation_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.terminal_obligation_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        {
            let mut failures = self
                .terminal_obligation_establishment_failures
                .lock()
                .unwrap();
            if *failures > 0 {
                *failures -= 1;
                return crate::runtime::traits::TerminalEvidenceEstablishment::KnownNotCommitted(
                    "terminal obligation establishment failed before commit".to_string(),
                );
            }
        }
        match self
            .add_message_with_seq(
                message_id,
                conv_id,
                sequence_id,
                content,
                display_data,
                usage_data,
            )
            .await
        {
            Ok(message) => crate::runtime::traits::TerminalEvidenceEstablishment::Established(
                Box::new(message),
            ),
            Err(error) => {
                crate::runtime::traits::TerminalEvidenceEstablishment::KnownNotCommitted(error)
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
        // Mirror add_message_with_seq's seq-floor bump.
        {
            let mut id_guard = self.next_msg_id.lock().unwrap();
            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            let floor = (sequence_id as u64).saturating_add(1);
            if *id_guard < floor {
                *id_guard = floor;
            }
        }

        let msg = Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            message_id: message_id.to_string(),
            conversation_id: conv_id.to_string(),
            sequence_id,
            message_type: content.message_type(),
            content: content.clone(),
            display_data: display_data.cloned(),
            usage_data: usage_data.cloned(),
            created_at,
        };

        self.messages
            .lock()
            .unwrap()
            .entry(conv_id.to_string())
            .or_default()
            .push(msg.clone());

        Ok(msg)
    }

    async fn get_messages(&self, conv_id: &str) -> Result<Vec<Message>, String> {
        Ok(self.get_all_messages(conv_id))
    }

    async fn load_hydrated_prompt_snapshot(
        &self,
        conv_id: &str,
    ) -> Result<crate::db::HydratedPromptSnapshot, String> {
        self.prompt_snapshot_loads.fetch_add(1, Ordering::SeqCst);
        if self.fail_prompt_projection_load.load(Ordering::SeqCst) {
            return Err("injected prompt projection load failure".to_string());
        }
        let messages = self.get_all_messages(conv_id);
        if let Some(started) = self.prompt_projection_load_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.prompt_projection_load_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        let generation = *self
            .transcript_generations
            .lock()
            .unwrap()
            .get(conv_id)
            .unwrap_or(&1);
        crate::db::HydratedPromptSnapshot::try_new(
            conv_id,
            crate::db::PromptTranscriptGeneration::from_persisted(generation)
                .map_err(|error| error.to_string())?,
            messages,
        )
        .map_err(|error| error.to_string())
    }

    async fn load_hydrated_prompt_tail(
        &self,
        conv_id: &str,
        after: crate::db::GenerationFencedPromptPosition,
    ) -> Result<crate::db::HydratedPromptTail, String> {
        self.prompt_tail_loads.fetch_add(1, Ordering::SeqCst);
        if self.fail_prompt_projection_load.load(Ordering::SeqCst) {
            return Err("injected prompt projection load failure".to_string());
        }
        let generation = *self
            .transcript_generations
            .lock()
            .unwrap()
            .get(conv_id)
            .unwrap_or(&1);
        let generation = crate::db::PromptTranscriptGeneration::from_persisted(generation)
            .map_err(|error| error.to_string())?;
        if generation != after.generation() {
            return Ok(crate::db::HydratedPromptTail::invalidated(generation));
        }
        let messages = self.messages.lock().unwrap();
        let tail = messages
            .get(conv_id)
            .into_iter()
            .flatten()
            .filter(|message| match after.position() {
                crate::db::PromptProjectionPosition::Empty => true,
                crate::db::PromptProjectionPosition::At(cursor) => {
                    message.sequence_id > cursor.value()
                }
            })
            .cloned()
            .collect::<Vec<_>>();
        crate::db::HydratedPromptTail::try_current(conv_id, after.position(), tail)
            .map_err(|error| error.to_string())
    }

    async fn message_exists(&self, message_id: &str) -> Result<bool, String> {
        let messages = self.messages.lock().unwrap();
        Ok(messages
            .values()
            .any(|msgs| msgs.iter().any(|m| m.message_id == message_id)))
    }

    async fn get_message_by_id(&self, message_id: &str) -> Result<Message, String> {
        let messages = self.messages.lock().unwrap();
        for msgs in messages.values() {
            for msg in msgs {
                if msg.message_id == message_id {
                    return Ok(msg.clone());
                }
            }
        }
        Err(format!("Message not found: {message_id}"))
    }

    async fn materialize_creation_runtime(
        &self,
        _job_id: &str,
        _claim: &phoenix_core::domain::creation_protocol::CreationClaim,
        conversation_id: &str,
        allocate_sequence: &mut (dyn FnMut(i64) -> i64 + Send),
        content: &MessageContent,
        display_data: Option<&serde_json::Value>,
        usage_data: Option<&crate::db::UsageData>,
        message_id: &str,
        state: &ConvState,
        _state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::CreationRuntimeMaterialization, String> {
        if let Some(started) = self.complete_creation_job_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.complete_creation_job_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        let outcome = self
            .complete_creation_job_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(crate::db::CreationCasOutcome::ClaimLost))?;
        if matches!(outcome, crate::db::CreationCasOutcome::ClaimLost) {
            return Ok(crate::db::CreationRuntimeMaterialization::ClaimLost);
        }
        let persisted_sequence_max = self
            .messages
            .lock()
            .unwrap()
            .get(conversation_id)
            .map_or(0, |messages| {
                i64::try_from(messages.len()).expect("test message count fits i64")
            });
        let sequence_id = allocate_sequence(persisted_sequence_max);
        let message = Message {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            message_id: message_id.to_string(),
            conversation_id: conversation_id.to_string(),
            sequence_id,
            message_type: content.message_type(),
            content: content.clone(),
            display_data: display_data.cloned(),
            usage_data: usage_data.cloned(),
            created_at: phoenix_time::utc_now(),
        };
        self.messages
            .lock()
            .unwrap()
            .entry(conversation_id.to_string())
            .or_default()
            .push(message.clone());
        self.states
            .lock()
            .unwrap()
            .insert(conversation_id.to_string(), state.clone());
        Ok(crate::db::CreationRuntimeMaterialization::Materialized(
            Box::new(message),
        ))
    }

    async fn settle_creation_runtime(
        &self,
        _job_id: &str,
        _claim: &phoenix_core::domain::creation_protocol::CreationClaim,
        conversation_id: &str,
        state: &ConvState,
        _state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::CreationCasOutcome, String> {
        if let Some(started) = self.complete_creation_job_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.complete_creation_job_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        let outcome = self
            .complete_creation_job_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(crate::db::CreationCasOutcome::ClaimLost));
        if matches!(outcome, Ok(crate::db::CreationCasOutcome::Applied)) {
            self.states
                .lock()
                .unwrap()
                .insert(conversation_id.to_string(), state.clone());
        }
        outcome
    }

    async fn preflight_authoritative_user_message(
        &self,
        authority: &DirectTurnAttemptAuthority,
        payload: &PreparedDirectTurnPayload,
        now: Timestamp,
    ) -> Result<DirectTurnMaterializationEligibility, String> {
        self.preflight_authoritative_user_message_calls
            .lock()
            .unwrap()
            .push(PreflightAuthoritativeUserMessageCall {
                authority: authority.clone(),
                payload: payload.clone(),
                now,
            });
        Ok(self
            .preflight_authoritative_user_message_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(DirectTurnMaterializationEligibility::StaleAuthority))
    }

    async fn materialize_authoritative_user_message(
        &self,
        input: &crate::runtime::traits::AuthoritativeUserMessageAdoptionInput,
    ) -> Result<AuthoritativeUserMessageMaterialization, String> {
        self.materialize_authoritative_user_message_calls
            .lock()
            .unwrap()
            .push(MaterializeAuthoritativeUserMessageCall {
                authority: input.authority.clone(),
                payload: input.payload.clone(),
                sequence_id: input.sequence_id,
                created_at: input.created_at,
                accepted_state: input.accepted_state.clone(),
                state_updated_at: input.state_updated_at,
                now: input.now,
            });
        if self
            .panic_authoritative_user_message_materialization
            .swap(false, Ordering::SeqCst)
        {
            panic!("injected direct-turn authority-boundary panic");
        }
        if let Some(started) = self
            .materialize_authoritative_user_message_started
            .lock()
            .unwrap()
            .take()
        {
            let _ = started.send(());
        }
        let release = self
            .materialize_authoritative_user_message_release
            .lock()
            .unwrap()
            .take();
        if let Some(release) = release {
            let _ = release.await;
        }
        Ok(self
            .materialize_authoritative_user_message_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(AuthoritativeUserMessageMaterialization::StaleAuthority))
    }

    async fn load_active_direct_turn(
        &self,
        _conversation_id: &str,
    ) -> Result<Option<crate::runtime::traits::LoadedActiveDirectTurn>, String> {
        if *self.fail_load_active_direct_turn.lock().unwrap() {
            return Err("injected active direct-turn read failure".to_string());
        }
        Ok(self.active_direct_turn.lock().unwrap().clone())
    }

    async fn settle_question(
        &self,
        write: &crate::runtime::traits::QuestionSettlementWrite,
    ) -> phoenix_db::workflow::LocalAuthorityResult<phoenix_db::QuestionSettlementOutcome> {
        use phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished;
        if let Some(outcome) = self.settle_question_outcomes.lock().unwrap().pop_front() {
            return outcome;
        }
        let message = &write.message;
        self.messages
            .lock()
            .unwrap()
            .entry(message.conversation_id.clone())
            .or_default()
            .push(message.clone());
        self.states
            .lock()
            .unwrap()
            .insert(message.conversation_id.clone(), write.state.clone());
        self.state_updated_ats
            .lock()
            .unwrap()
            .insert(message.conversation_id.clone(), write.state_updated_at);
        if write.terminal.is_some() {
            *self.active_direct_turn.lock().unwrap() = None;
        }
        self.question_settlements
            .lock()
            .unwrap()
            .push(write.clone());
        DurableFactEstablished(phoenix_db::QuestionSettlementOutcome::Committed)
    }

    async fn persist_active_direct_turn_terminal_obligation(
        &self,
        settlement: &crate::runtime::traits::ActiveDirectTurnSettlement,
        response_message_id: Option<&str>,
    ) -> crate::runtime::traits::TerminalMutationEstablishment {
        if let Some(started) = self.terminal_obligation_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.terminal_obligation_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        {
            let mut failures = self
                .terminal_obligation_establishment_failures
                .lock()
                .unwrap();
            if *failures > 0 {
                *failures -= 1;
                return crate::runtime::traits::TerminalMutationEstablishment::KnownNotCommitted(
                    "terminal obligation establishment failed before commit".to_string(),
                );
            }
        }
        self.terminal_obligation_calls
            .lock()
            .unwrap()
            .push(super::traits::terminal_obligation(
                settlement,
                response_message_id.map(str::to_owned),
            ));
        crate::runtime::traits::TerminalMutationEstablishment::Established {
            transcript_generation: None,
        }
    }

    async fn settle_active_direct_turn(
        &self,
        settlement: &crate::runtime::traits::ActiveDirectTurnSettlement,
    ) -> Result<(), String> {
        self.settle_active_direct_turn_calls
            .lock()
            .unwrap()
            .push(settlement.clone());
        if let Some(started) = self
            .settle_active_direct_turn_started
            .lock()
            .unwrap()
            .take()
        {
            let _ = started.send(());
        }
        let release = self
            .settle_active_direct_turn_release
            .lock()
            .unwrap()
            .take();
        if let Some(release) = release {
            let _ = release.await;
        }
        {
            let mut failures = self.settle_active_direct_turn_failures.lock().unwrap();
            if *failures > 0 {
                *failures -= 1;
                return Err("active direct turn settlement failed before commit".to_string());
            }
        }
        if std::mem::take(
            &mut *self
                .settle_active_direct_turn_commit_error_once
                .lock()
                .unwrap(),
        ) {
            let conversation_id = self
                .states
                .lock()
                .unwrap()
                .keys()
                .next()
                .cloned()
                .expect("test settlement requires seeded conversation state");
            self.states
                .lock()
                .unwrap()
                .insert(conversation_id, settlement.state.clone());
            *self.active_direct_turn.lock().unwrap() = None;
            return Err("ambiguous active direct turn settlement".to_string());
        }
        *self.active_direct_turn.lock().unwrap() = None;
        Ok(())
    }

    async fn settle_continuation_direct_turn(
        &self,
        settlement: &crate::runtime::traits::ContinuationDirectTurnSettlement,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        if std::mem::take(&mut *self.continuation_commit_error_once.lock().unwrap()) {
            let mut states = self.states.lock().unwrap();
            self.messages
                .lock()
                .unwrap()
                .entry(settlement.message.conversation_id.clone())
                .or_default()
                .push(settlement.message.clone());
            states.insert(
                settlement.message.conversation_id.clone(),
                settlement.state.clone(),
            );
            *self.active_direct_turn.lock().unwrap() = None;
            return Err("ambiguous continuation commit failure".to_string());
        }
        if *self.fail_continuation_commit.lock().unwrap() {
            return Err("injected continuation commit failure".to_string());
        }
        self.settle_continuation_direct_turn_calls
            .lock()
            .unwrap()
            .push(settlement.clone());
        let mut states = self.states.lock().unwrap();
        let persisted = states
            .get(&settlement.message.conversation_id)
            .cloned()
            .unwrap_or_default();
        if matches!(
            &persisted,
            ConvState::ContextExhausted { summary }
                if matches!(&settlement.state, ConvState::ContextExhausted { summary: completed } if summary == completed)
        ) {
            let duplicate = self
                .messages
                .lock()
                .unwrap()
                .get(&settlement.message.conversation_id)
                .is_some_and(|messages| {
                    messages
                        .iter()
                        .any(|item| item.message_id == settlement.message.message_id)
                });
            return Ok(if duplicate {
                crate::db::ContinuationCommitOutcome::Duplicate
            } else {
                crate::db::ContinuationCommitOutcome::Stale
            });
        }
        if !matches!(
            &persisted,
            ConvState::AwaitingContinuation { request }
                if request.operation_id == settlement.operation_id
        ) {
            return Ok(crate::db::ContinuationCommitOutcome::Stale);
        }
        self.messages
            .lock()
            .unwrap()
            .entry(settlement.message.conversation_id.clone())
            .or_default()
            .push(settlement.message.clone());
        states.insert(
            settlement.message.conversation_id.clone(),
            settlement.state.clone(),
        );
        *self.active_direct_turn.lock().unwrap() = None;
        Ok(crate::db::ContinuationCommitOutcome::Applied)
    }

    async fn update_message_display_data(
        &self,
        message_id: &str,
        display_data: &Value,
    ) -> Result<i64, String> {
        let mut messages = self.messages.lock().unwrap();
        for msgs in messages.values_mut() {
            for msg in msgs.iter_mut() {
                if msg.message_id == message_id {
                    msg.display_data = Some(display_data.clone());
                    let mut generations = self.transcript_generations.lock().unwrap();
                    let generation = generations.entry(msg.conversation_id.clone()).or_insert(1);
                    *generation += 1;
                    return Ok(*generation);
                }
            }
        }
        Err(format!("Message not found: {message_id}"))
    }

    async fn update_tool_message_content(
        &self,
        message_id: &str,
        content: &str,
    ) -> Result<i64, String> {
        let mut messages = self.messages.lock().unwrap();
        for msgs in messages.values_mut() {
            for msg in msgs.iter_mut() {
                if msg.message_id == message_id {
                    if let crate::db::MessageContent::Tool(ref mut tool) = msg.content {
                        tool.replace_content(content.to_string());
                        let mut generations = self.transcript_generations.lock().unwrap();
                        let generation =
                            generations.entry(msg.conversation_id.clone()).or_insert(1);
                        *generation += 1;
                        return Ok(*generation);
                    }
                    return Err(format!("Message {message_id} is not a tool message"));
                }
            }
        }
        Err(format!("Message not found: {message_id}"))
    }

    async fn get_work_scope_legacy_conversation_id(
        &self,
        _scope: &phoenix_core::work_scope::WorkScopeId,
    ) -> Result<Option<String>, String> {
        self.tool_scope_read_gate.wait().await?;
        Ok(None)
    }

    async fn prepare_self_goal_tool(
        &self,
        _transcript: &str,
        _turn: &crate::runtime::traits::ActiveDirectTurn,
        _message_id: &str,
        _tool_use_id: &str,
        _operation: phoenix_core::domain::conversation_goal::SelfGoalOperation,
    ) -> Result<phoenix_core::domain::conversation_goal::PendingSelfGoal, String> {
        self.self_goal_read_gate.wait().await?;
        Err("self-goal tools require durable runtime storage".into())
    }

    async fn persist_tool_round_and_state(
        &self,
        conv_id: &str,
        assistant: &Message,
        tool_results: &[FinalizedToolResult],
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        if *self.fail_state_update.lock().unwrap() {
            return Err("injected state update failure".to_string());
        }
        let persisted = self
            .persist_tool_round(conv_id, assistant, tool_results)
            .await;
        if persisted.is_err()
            && *self.tool_round_persistence_fault.lock().unwrap()
                != Some(ToolRoundPersistenceFault::CommitAcknowledgement)
        {
            return persisted;
        }
        self.update_state(conv_id, state, state_updated_at).await?;
        persisted
    }

    async fn persist_tool_round_with_terminal_obligation(
        &self,
        conv_id: &str,
        assistant: &Message,
        tool_results: &[FinalizedToolResult],
        settlement: &crate::runtime::traits::ActiveDirectTurnSettlement,
    ) -> crate::runtime::traits::TerminalMutationEstablishment {
        if *self.terminal_mutation_retired.lock().unwrap() {
            return crate::runtime::traits::TerminalMutationEstablishment::Retired;
        }
        match self
            .persist_active_direct_turn_terminal_obligation(settlement, None)
            .await
        {
            crate::runtime::traits::TerminalMutationEstablishment::Established { .. } => {}
            establishment => return establishment,
        }
        if let Err(error) = self
            .persist_tool_round(conv_id, assistant, tool_results)
            .await
        {
            return crate::runtime::traits::TerminalMutationEstablishment::Unclassifiable(error);
        }
        crate::runtime::traits::TerminalMutationEstablishment::Established {
            transcript_generation: None,
        }
    }

    async fn persist_sub_agent_results_with_terminal_obligation(
        &self,
        evidence: &crate::runtime::traits::TerminalSubAgentEvidence,
        settlement: &crate::runtime::traits::ActiveDirectTurnSettlement,
    ) -> crate::runtime::traits::TerminalMutationEstablishment {
        match self
            .persist_active_direct_turn_terminal_obligation(settlement, None)
            .await
        {
            crate::runtime::traits::TerminalMutationEstablishment::Established { .. } => {}
            establishment => return establishment,
        }
        match evidence {
            crate::runtime::traits::TerminalSubAgentEvidence::Insert(message) => {
                self.messages
                    .lock()
                    .unwrap()
                    .entry(message.conversation_id.clone())
                    .or_default()
                    .push(message.clone());
                crate::runtime::traits::TerminalMutationEstablishment::Established {
                    transcript_generation: None,
                }
            }
            crate::runtime::traits::TerminalSubAgentEvidence::Update {
                message_id,
                content,
                display_data,
                ..
            } => {
                let mut messages = self.messages.lock().unwrap();
                let Some(message) = messages
                    .values_mut()
                    .flatten()
                    .find(|message| message.message_id == *message_id)
                else {
                    return crate::runtime::traits::TerminalMutationEstablishment::KnownNotCommitted(
                        format!("Message not found: {message_id}"),
                    );
                };
                message.content = content.clone();
                message.display_data = Some(display_data.clone());
                crate::runtime::traits::TerminalMutationEstablishment::Established {
                    transcript_generation: Some(1),
                }
            }
        }
    }
}

#[async_trait]
impl StateStore for InMemoryStorage {
    async fn update_state(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        if *self.fail_state_update.lock().unwrap() {
            return Err("injected state update failure".to_string());
        }
        if let Some(started) = self.state_update_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.state_update_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
            if self
                .fail_gated_state_update_once
                .swap(false, Ordering::Relaxed)
            {
                return Err("injected gated state update failure".to_string());
            }
        }
        self.state_updated_ats
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), state_updated_at);
        self.states
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), state.clone());
        Ok(())
    }

    async fn update_state_and_record_sub_agent_terminal(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
        cause: phoenix_db::SubAgentTerminalCause,
        terminal_at: chrono::DateTime<chrono::Utc>,
        allocate_sequence: phoenix_db::ReceiptSequence<'_>,
    ) -> Result<Option<crate::db::Message>, String> {
        let failure = self
            .fail_sub_agent_terminal_after_allocation
            .lock()
            .unwrap()
            .take();
        if let Some(error) = failure {
            allocate_sequence();
            return Err(error);
        }
        self.update_state(conv_id, state, state_updated_at).await?;
        self.sub_agent_terminals
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), (cause, terminal_at));
        Ok(None)
    }

    async fn update_state_and_accept_sub_agent(
        &self,
        conv_id: &str,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
        child_conversation_id: &str,
        accepted_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        if std::mem::take(&mut *self.fail_sub_agent_acceptance_once.lock().unwrap()) {
            return Err("injected sub-agent acceptance failure".to_string());
        }
        self.update_state(conv_id, state, state_updated_at).await?;
        self.sub_agent_acceptances.lock().unwrap().insert(
            child_conversation_id.to_string(),
            (conv_id.to_string(), accepted_at),
        );
        Ok(())
    }

    async fn get_state(&self, conv_id: &str) -> Result<ConvState, String> {
        Ok(self
            .states
            .lock()
            .unwrap()
            .get(conv_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn get_state_snapshot(
        &self,
        conv_id: &str,
    ) -> Result<crate::runtime::traits::PersistedStateSnapshot, String> {
        if *self.fail_state_snapshot.lock().unwrap() {
            return Err("injected state snapshot failure".to_string());
        }
        Ok(crate::runtime::traits::PersistedStateSnapshot {
            state: self
                .states
                .lock()
                .unwrap()
                .get(conv_id)
                .cloned()
                .unwrap_or_default(),
            state_updated_at: self
                .state_updated_ats
                .lock()
                .unwrap()
                .get(conv_id)
                .copied()
                .unwrap_or_else(phoenix_time::utc_now),
        })
    }

    async fn begin_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
        message: &Message,
        awaiting_state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        if *self.fail_continuation_commit.lock().unwrap() {
            return Err("injected continuation start failure".to_string());
        }
        let mut states = self.states.lock().unwrap();
        if matches!(
            states.get(conv_id),
            Some(ConvState::AwaitingContinuation { request }) if request.operation_id == operation_id
        ) || matches!(
            states.get(conv_id),
            Some(ConvState::ServerOverloadRetrying { retry })
                if matches!(
                    &retry.target,
                    phoenix_core::domain::sm_state::ServerOverloadTarget::Continuation {
                        operation_id: persisted_operation_id,
                        ..
                    } if persisted_operation_id == operation_id
                )
        ) {
            return Ok(crate::db::ContinuationCommitOutcome::Duplicate);
        }
        self.messages
            .lock()
            .unwrap()
            .entry(conv_id.to_string())
            .or_default()
            .push(message.clone());
        states.insert(conv_id.to_string(), awaiting_state.clone());
        self.state_updated_ats
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), state_updated_at);
        Ok(crate::db::ContinuationCommitOutcome::Applied)
    }

    async fn recover_continuation_start(
        &self,
        settlement: &crate::runtime::traits::ContinuationStartRecoverySettlement,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        if *self.continuation_start_recovery_error.lock().unwrap() {
            return Err("injected continuation start recovery failure".to_string());
        }
        if let Some(outcome) = *self.continuation_start_recovery_outcome.lock().unwrap() {
            return Ok(outcome);
        }
        self.messages
            .lock()
            .unwrap()
            .entry(settlement.message.conversation_id.clone())
            .or_default()
            .push(settlement.message.clone());
        self.states.lock().unwrap().insert(
            settlement.message.conversation_id.clone(),
            settlement.state.clone(),
        );
        self.state_updated_ats.lock().unwrap().insert(
            settlement.message.conversation_id.clone(),
            settlement.state_updated_at,
        );
        if settlement.turn.is_some() {
            *self.active_direct_turn.lock().unwrap() = None;
        }
        Ok(crate::db::ContinuationCommitOutcome::Applied)
    }

    async fn commit_continuation(
        &self,
        conv_id: &str,
        operation_id: &str,
        message: &Message,
        completed_state: &ConvState,
        _state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::ContinuationCommitOutcome, String> {
        if std::mem::take(&mut *self.continuation_commit_error_once.lock().unwrap()) {
            return Err("ambiguous continuation commit failure".to_string());
        }
        if *self.fail_continuation_commit.lock().unwrap() {
            return Err("injected continuation commit failure".to_string());
        }
        let mut states = self.states.lock().unwrap();
        let persisted = states.get(conv_id).cloned().unwrap_or_default();
        if matches!(
            &persisted,
            ConvState::ContextExhausted { summary }
                if matches!(completed_state, ConvState::ContextExhausted { summary: completed } if summary == completed)
        ) {
            let duplicate = self
                .messages
                .lock()
                .unwrap()
                .get(conv_id)
                .is_some_and(|messages| {
                    messages
                        .iter()
                        .any(|item| item.message_id == message.message_id)
                });
            return Ok(if duplicate {
                crate::db::ContinuationCommitOutcome::Duplicate
            } else {
                crate::db::ContinuationCommitOutcome::Stale
            });
        }
        if !(matches!(
            &persisted,
            ConvState::AwaitingContinuation { request } if request.operation_id == operation_id
        ) || matches!(
            &persisted,
            ConvState::ServerOverloadRetrying { retry }
                if matches!(retry.phase, phoenix_core::domain::sm_state::ServerOverloadPhase::InFlight)
                    && matches!(
                        &retry.target,
                        phoenix_core::domain::sm_state::ServerOverloadTarget::Continuation {
                            operation_id: persisted_operation_id,
                            ..
                        } if persisted_operation_id == operation_id
                    )
        )) {
            return Ok(crate::db::ContinuationCommitOutcome::Stale);
        }
        self.messages
            .lock()
            .unwrap()
            .entry(conv_id.to_string())
            .or_default()
            .push(message.clone());
        states.insert(conv_id.to_string(), completed_state.clone());
        Ok(crate::db::ContinuationCommitOutcome::Applied)
    }

    async fn persist_approved_task_authority(
        &self,
        conv_id: &str,
        approval: &phoenix_core::task_handoff::TaskApprovalHandoffData,
    ) -> Result<(), String> {
        let snapshot = phoenix_core::task_handoff::ApprovedTaskSnapshot::from(approval);
        self.approved_task_authorities
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), snapshot);
        Ok(())
    }

    async fn persist_approved_task_authority_and_state(
        &self,
        conv_id: &str,
        approval: &phoenix_core::task_handoff::TaskApprovalHandoffData,
        approval_message: &Message,
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::db::LocalAuthorityResult<()>, String> {
        if *self.fail_approval_authority_persistence.lock().unwrap() {
            return Err("injected approval authority persistence failure".to_string());
        }
        self.persist_approved_task_authority(conv_id, approval)
            .await?;
        self.messages
            .lock()
            .unwrap()
            .entry(conv_id.to_string())
            .or_default()
            .push(approval_message.clone());
        self.update_state(conv_id, state, state_updated_at).await?;
        if *self.approval_authority_unclassified.lock().unwrap() {
            Ok(crate::db::LocalAuthorityResult::DurableFactUnclassified)
        } else {
            Ok(crate::db::LocalAuthorityResult::DurableFactEstablished(()))
        }
    }

    async fn approved_task_for_continuation(
        &self,
        _conv_id: &str,
        operation_id: &str,
    ) -> Result<Option<phoenix_core::task_handoff::ApprovedTaskSnapshot>, String> {
        Ok(self
            .approval_continuation
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(approved, _)| approved == operation_id)
            .map(|(_, task)| task.clone()))
    }

    async fn get_approved_task_objective(
        &self,
        conv_id: &str,
    ) -> Result<Option<phoenix_core::task_handoff::ApprovedTaskSnapshot>, String> {
        Ok(self.approved_task_authority(conv_id))
    }

    async fn get_conversation_mode(&self, conv_id: &str) -> Result<crate::db::ConvMode, String> {
        Ok(self
            .modes
            .lock()
            .unwrap()
            .get(conv_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn update_conversation_cwd_recovery_only(
        &self,
        _conv_id: &str,
        _cwd: &str,
    ) -> Result<(), String> {
        // In-memory storage doesn't track cwd separately
        Ok(())
    }

    async fn get_clear_watermark(&self, conv_id: &str) -> Result<i64, String> {
        if *self.fail_watermark_read.lock().unwrap() {
            return Err("injected watermark read failure".to_string());
        }
        Ok(self
            .clear_watermarks
            .lock()
            .unwrap()
            .get(conv_id)
            .copied()
            .unwrap_or(0))
    }

    async fn set_clear_watermark(&self, conv_id: &str, watermark: i64) -> Result<(), String> {
        if *self.fail_watermark_write.lock().unwrap() {
            return Err("injected watermark write failure".to_string());
        }
        // Structurally monotonic, mirroring the production `MAX(...)` write: a
        // value below the stored watermark never regresses it (REQ-STR-007).
        let mut map = self.clear_watermarks.lock().unwrap();
        let entry = map.entry(conv_id.to_string()).or_insert(0);
        *entry = (*entry).max(watermark);
        Ok(())
    }

    async fn get_last_turn_prompt_tokens(&self, conv_id: &str) -> Result<Option<i64>, String> {
        Ok(self
            .last_prompt_tokens
            .lock()
            .unwrap()
            .get(conv_id)
            .copied())
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_tool_availability(
        &self,
        conversation_id: &str,
        _route_key: &str,
        _anchor_message_id: Option<&str>,
        live_definitions: &[phoenix_llm::ToolDefinition],
        callable_names: &std::collections::BTreeSet<String>,
        _visible_messages: &[phoenix_core::domain::tool_availability::ToolPolicyMessage],
        _historical_tool_references: &[(String, String)],
        discovery_mode: phoenix_core::domain::tool_discovery::ToolDiscoveryMode,
    ) -> Result<phoenix_core::domain::tool_availability::ToolAvailability, String> {
        if discovery_mode.uses_local_search() {
            return Err("local tool discovery requires the durable SQLite test store".into());
        }
        let policy = phoenix_core::domain::tool_availability::ToolAvailability::new(
            live_definitions.to_vec(),
            callable_names.clone(),
        )?
        .with_discovery(discovery_mode, vec![])?;
        self.seed_tool_admission_policy(conversation_id, policy.clone());
        Ok(policy)
    }
    async fn load_tool_search_catalog(
        &self,
        _conversation_id: &str,
    ) -> Result<Vec<phoenix_llm::ToolDefinition>, String> {
        Err("local tool discovery requires the durable SQLite test store".into())
    }
    fn tool_preparation_admission(&self) -> Option<Arc<tokio::sync::Semaphore>> {
        self.tool_preparation_admission.lock().unwrap().clone()
    }

    async fn load_tool_admission_policy(
        &self,
        conversation_id: &str,
    ) -> Result<phoenix_core::domain::tool_availability::ToolAvailability, String> {
        self.tool_policy_read_gate.wait().await?;
        Ok(self
            .tool_admission_policies
            .lock()
            .unwrap()
            .get(conversation_id)
            .cloned()
            .unwrap_or_else(|| {
                phoenix_core::domain::tool_availability::ToolAvailability::all(vec![])
            }))
    }
    async fn load_output_replay_state(
        &self,
        _conversation_id: &str,
    ) -> Result<Vec<phoenix_core::domain::responses_replay::ProviderResponseSet>, String> {
        Ok(Vec::new())
    }
    async fn load_provider_replay_state(
        &self,
        _conversation_id: &str,
    ) -> Result<Option<phoenix_core::domain::provider_replay::AnthropicReplayPayload>, String> {
        Ok(None)
    }
    async fn update_state_and_provider_replay(
        &self,
        conversation_id: &str,
        state: &phoenix_core::domain::sm_state::ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
        update: &phoenix_core::domain::provider_replay::ProviderReplayUpdate,
    ) -> Result<(), String> {
        self.provider_replay_updates
            .lock()
            .unwrap()
            .push(update.clone());
        self.update_state(conversation_id, state, state_updated_at)
            .await
    }
    #[allow(clippy::too_many_arguments)]
    async fn persist_tool_round_state_and_provider_replay(
        &self,
        conversation_id: &str,
        assistant: &crate::db::Message,
        tool_results: &[FinalizedToolResult],
        state: &phoenix_core::domain::sm_state::ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
        _update: &phoenix_core::domain::provider_replay::ProviderReplayUpdate,
    ) -> Result<(), String> {
        if *self.tool_round_persistence_fault.lock().unwrap()
            == Some(ToolRoundPersistenceFault::Replay)
        {
            return Err("injected tool round provider replay failure".to_string());
        }
        self.persist_tool_round_and_state(
            conversation_id,
            assistant,
            tool_results,
            state,
            state_updated_at,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn add_message_and_clear_provider_replay_with_origin(
        &self,
        message_id: &str,
        conversation_id: &str,
        sequence_id: i64,
        content: &crate::db::MessageContent,
        display_data: Option<&serde_json::Value>,
        usage_data: Option<&crate::db::UsageData>,
        origin: &phoenix_core::domain::db_schema::InputOrigin,
        _state: &phoenix_core::domain::sm_state::ConvState,
        _state_updated_at: chrono::DateTime<chrono::Utc>,
        _hosted_discovered_tools: &[String],
    ) -> Result<crate::db::Message, String> {
        self.add_message_with_seq_and_origin(
            message_id,
            conversation_id,
            sequence_id,
            content,
            display_data,
            usage_data,
            origin,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_turn_usage(
        &self,
        _conversation_id: &str,
        _root_conversation_id: &str,
        model: &str,
        _effective_effort: phoenix_core::domain::llm_types::EffectiveEffort,
        _service_tier: phoenix_core::domain::llm_types::ServiceTier,
        usage: &phoenix_llm::Usage,
        _first_byte_at: Option<chrono::DateTime<chrono::Utc>>,
        _attempt: Option<&phoenix_core::domain::llm_types::UsageAttempt>,
        _access_plan: Option<&str>,
    ) -> Result<(), String> {
        self.turn_usages
            .lock()
            .unwrap()
            .push((model.to_string(), usage.clone()));
        Ok(())
    }

    async fn insert_request_capacity_plan(
        &self,
        plan: &phoenix_core::domain::request_capacity::RequestCapacityPlan,
    ) -> Result<(), String> {
        self.capacity_plans.lock().unwrap().push(plan.clone());
        Ok(())
    }

    async fn upsert_llm_request_metrics(
        &self,
        metrics: &phoenix_llm::LlmAttemptMetrics,
        _access_plan: Option<&str>,
    ) -> Result<(), String> {
        if let Some(started) = self.metrics_write_started.lock().unwrap().take() {
            let _ = started.send(());
        }
        let release = self.metrics_write_release.lock().unwrap().take();
        if let Some(release) = release {
            let _ = release.await;
        }
        self.llm_request_metrics
            .lock()
            .unwrap()
            .push(metrics.clone());
        self.metrics_written.notify_one();
        Ok(())
    }

    async fn load_steering_entries(
        &self,
        conv_id: &str,
    ) -> Result<Vec<crate::state_machine::event::SteerEntry>, String> {
        if self.fail_steering_load.load(Ordering::SeqCst) {
            return Err("injected steering authority read failure".to_string());
        }
        Ok(self
            .steering_queues
            .lock()
            .unwrap()
            .get(conv_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn commit_steering_drain(
        &self,
        conv_id: &str,
        messages: &[Message],
        state: &ConvState,
        state_updated_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<crate::db::SteeringDrainMessageStatus>, String> {
        let mut failures = self.steering_drain_failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return Err("injected steering drain failure".to_string());
        }
        drop(failures);

        let mut guard = self.steering_queues.lock().unwrap();
        let queue = guard.entry(conv_id.to_string()).or_default();
        if messages.iter().any(|message| {
            !queue
                .iter()
                .any(|entry| entry.message_id == message.message_id)
        }) {
            return Err("steering drain batch changed".to_string());
        }
        let mut stored = self.messages.lock().unwrap();
        let transcript = stored.entry(conv_id.to_string()).or_default();
        let statuses = messages
            .iter()
            .map(|message| {
                if transcript
                    .iter()
                    .any(|existing| existing.message_id == message.message_id)
                {
                    crate::db::SteeringDrainMessageStatus::LegacyAlreadyMaterialized
                } else {
                    transcript.push(message.clone());
                    crate::db::SteeringDrainMessageStatus::Inserted
                }
            })
            .collect();
        self.states
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), state.clone());
        self.state_updated_ats
            .lock()
            .unwrap()
            .insert(conv_id.to_string(), state_updated_at);
        let ids: std::collections::HashSet<&str> = messages
            .iter()
            .map(|message| message.message_id.as_str())
            .collect();
        queue.retain(|entry| !ids.contains(entry.message_id.as_str()));
        Ok(statuses)
    }
}

// ============================================================================
// Test Runtime Builder
// ============================================================================

use crate::runtime::{ConversationRuntime, SseEvent};
use crate::state_machine::{ConvContext, Event};
use std::path::PathBuf;
use tokio::sync::{broadcast, mpsc};

/// Helper for building test runtimes with minimal boilerplate
pub struct TestRuntime<L: LlmClient + 'static, T: ToolExecutor + 'static> {
    pub storage: Arc<InMemoryStorage>,
    pub event_tx: mpsc::Sender<Event>,
    pub broadcast_rx: broadcast::Receiver<SseEvent>,
    #[allow(dead_code)]
    pub llm: Arc<L>,
    #[allow(dead_code)]
    pub tools: Arc<T>,
    _runtime_handle: tokio::task::JoinHandle<()>,
}

impl TestRuntime<MockLlmClient, MockToolExecutor> {
    /// Create a simple test runtime with instant mocks
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> TestRuntimeBuilder<MockLlmClient, MockToolExecutor> {
        TestRuntimeBuilder::new()
    }
}

pub struct TestRuntimeBuilder<L, T> {
    conv_id: String,
    working_dir: PathBuf,
    llm: Option<L>,
    tools: Option<T>,
}

impl<L: LlmClient + 'static, T: ToolExecutor + 'static> TestRuntimeBuilder<L, T> {
    pub fn llm(mut self, llm: L) -> Self {
        self.llm = Some(llm);
        self
    }

    pub fn tools(mut self, tools: T) -> Self {
        self.tools = Some(tools);
        self
    }

    #[allow(dead_code)]
    pub fn conv_id(mut self, id: impl Into<String>) -> Self {
        self.conv_id = id.into();
        self
    }
}

impl TestRuntimeBuilder<MockLlmClient, MockToolExecutor> {
    pub fn new() -> Self {
        Self {
            conv_id: "test-conv".to_string(),
            working_dir: PathBuf::from("/tmp"),
            llm: None,
            tools: None,
        }
    }

    pub fn build(self) -> TestRuntime<MockLlmClient, MockToolExecutor> {
        let storage = Arc::new(InMemoryStorage::new());
        let llm = Arc::new(self.llm.unwrap_or_else(|| MockLlmClient::new("test-model")));
        let tools = Arc::new(self.tools.unwrap_or_default());

        let model_id = llm.model_id().to_string();
        let context = ConvContext::new(
            &self.conv_id,
            self.working_dir,
            model_id,
            200_000,
            16_384,
            Some("anthropic".into()),
        );

        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcaster = crate::runtime::SseBroadcaster::new(128, 0);
        let broadcast_rx = broadcaster.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm.clone(),
            tools.clone(),
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcaster,
        );

        let handle = tokio::spawn(async move {
            runtime.run().await;
        });

        TestRuntime {
            storage,
            event_tx,
            broadcast_rx,
            llm,
            tools,
            _runtime_handle: handle,
        }
    }
}

impl Default for TestRuntimeBuilder<MockLlmClient, MockToolExecutor> {
    fn default() -> Self {
        Self::new()
    }
}

impl<L: LlmClient + 'static, T: ToolExecutor + 'static> TestRuntime<L, T> {
    /// Send user message to the runtime
    pub async fn send_message(&self, text: &str) {
        self.event_tx
            .send(Event::UserMessage {
                text: text.to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .expect("Failed to send message");
    }

    /// Send cancel event
    #[allow(dead_code)]
    pub async fn send_cancel(&self) {
        self.event_tx
            .send(Event::UserCancel {
                reason: None,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            })
            .await
            .expect("Failed to send cancel");
    }

    /// Wait for `AgentDone` event with timeout
    pub async fn wait_for_done(&mut self, timeout: Duration) -> bool {
        let deadline = phoenix_time::timer::Instant::now() + timeout;
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), self.broadcast_rx.recv())
                    .await
            {
                return true;
            }
        }
        false
    }

    /// Wait for a specific state type with timeout
    pub async fn wait_for_state(&mut self, expected_type: &str, timeout: Duration) -> bool {
        let deadline = phoenix_time::timer::Instant::now() + timeout;
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::StateChange { state, .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), self.broadcast_rx.recv())
                    .await
            {
                if let Ok(val) = serde_json::to_value(&state) {
                    if let Some(state_type) = val.get("type").and_then(|v| v.as_str()) {
                        if state_type == expected_type {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    /// Get all messages from storage
    pub fn messages(&self) -> Vec<Message> {
        self.storage.get_all_messages("test-conv")
    }

    pub fn turn_usages(&self) -> Vec<(String, phoenix_llm::Usage)> {
        self.storage.turn_usages.lock().unwrap().clone()
    }

    pub fn provider_replay_updates(
        &self,
    ) -> Vec<phoenix_core::domain::provider_replay::ProviderReplayUpdate> {
        self.storage.provider_replay_updates.lock().unwrap().clone()
    }
}

// ============================================================================
// Tests
// ============================================================================

#[async_trait]
impl crate::runtime::traits::SvgArtifactRepository for InMemoryStorage {
    async fn lookup(
        &self,
        conversation_id: &str,
        invocation: &crate::tools::present_svg::SvgInvocationId,
    ) -> Result<Option<crate::tools::present_svg::SvgArtifactReference>, String> {
        Ok(self
            .svg_artifacts
            .lock()
            .unwrap()
            .get(&(conversation_id.to_string(), invocation.clone()))
            .map(|(reference, _)| reference.clone()))
    }
    async fn publish(
        &self,
        conversation_id: &str,
        invocation: &crate::tools::present_svg::SvgInvocationId,
        draft: crate::tools::present_svg::SvgArtifactDraft,
    ) -> phoenix_db::workflow::LocalAuthorityResult<Result<phoenix_svg::SvgArtifactReference, String>>
    {
        use crate::tools::present_svg::{SvgArtifactReference, SvgValidationOutcome};
        let mut artifacts = self.svg_artifacts.lock().unwrap();
        let (reference, _) = artifacts
            .entry((conversation_id.to_string(), invocation.clone()))
            .or_insert_with(|| {
                (
                    SvgArtifactReference {
                        artifact_id: uuid::Uuid::new_v4().to_string(),
                        conversation_id: conversation_id.to_string(),
                        title: draft.metadata.title().into(),
                        description: draft.metadata.description().into(),
                        width: draft.svg.width(),
                        height: draft.svg.height(),
                        validation: SvgValidationOutcome::AcceptedStaticSvg,
                    },
                    draft.svg.into_bytes(),
                )
            });
        phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(reference.clone()))
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use phoenix_llm::{ContentBlock, Usage};
    use std::path::PathBuf;
    use tokio_util::sync::CancellationToken;

    fn test_context() -> ToolContext {
        ToolContext::new(
            CancellationToken::new(),
            "test-conv".to_string(),
            PathBuf::from("/tmp"),
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            Arc::new(crate::tools::TmuxRegistry::new()),
            None,
            crate::work_scope::WorkScopeId::parse("test-work").unwrap(),
        )
    }

    #[tokio::test]
    async fn test_mock_llm_client() {
        let mock = MockLlmClient::new("test-model");
        mock.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("Hello")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let request = LlmRequest {
            provider_replay: None,
            output_replay: Vec::new(),
            system: vec![],
            messages: vec![],
            tool_availability: phoenix_core::domain::tool_availability::ToolAvailability::all(
                vec![],
            ),
            max_tokens: 100,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),

            service_tier: phoenix_core::domain::llm_types::EffectiveServiceTier::Standard,
            telemetry: None,
            cache_key: PromptCacheKey::ephemeral(),
        };

        let response = mock.complete(&request).await.unwrap();
        assert_eq!(response.content.len(), 1);
        assert!(response.end_turn);

        // Second call should fail (no more responses)
        let result = mock.complete(&request).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_mock_tool_executor() {
        use crate::runtime::deny_gate::CheckedToolCall;
        let executor = MockToolExecutor::new().with_tool("bash", ToolOutput::success("output"));

        let result = executor
            .execute(
                CheckedToolCall::cleared_for_test("bash", serde_json::json!({ "cmd": "ls" })),
                test_context(),
            )
            .await;
        assert!(result.is_some());
        assert!(result.unwrap().is_success());

        let result = executor
            .execute(
                CheckedToolCall::cleared_for_test("unknown", serde_json::json!({})),
                test_context(),
            )
            .await;
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn test_in_memory_storage() {
        let storage = InMemoryStorage::new();

        let msg = storage
            .add_message(
                "test-message-id",
                "conv-1",
                &MessageContent::user("hello"),
                None,
                None,
            )
            .await
            .unwrap();

        assert_eq!(msg.message_id, "test-message-id");
        assert_eq!(msg.message_type, MessageType::User);

        let messages = storage.get_messages("conv-1").await.unwrap();
        assert_eq!(messages.len(), 1);

        // Verify typed content
        match &messages[0].content {
            MessageContent::User(u) => assert_eq!(u.text, "hello"),
            _ => panic!("Expected User content"),
        }
    }

    /// Integration test: simple text response using builder
    #[tokio::test]
    async fn test_simple_text_response() {
        let llm = MockLlmClient::new("test-model");
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("Hello!")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let mut rt = TestRuntime::new().llm(llm).build();
        rt.send_message("Hi").await;

        assert!(rt.wait_for_done(Duration::from_secs(2)).await);

        let msgs = rt.messages();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].message_type, MessageType::User);
        assert_eq!(msgs[1].message_type, MessageType::Agent);
    }

    #[tokio::test]
    async fn quiet_reasoning_end_turn_settles_and_allows_next_same_model_turn() {
        let llm = MockLlmClient::new("gpt-6.2-astra");
        llm.queue_response(LlmResponse {
            provider_replay: Some(
                phoenix_core::domain::provider_replay::ProviderReplayUpdate::Clear,
            ),
            content: vec![],
            end_turn: true,
            usage: Usage {
                input_tokens: 1000,
                output_tokens: 18,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                reasoning_tokens: Some(18),
            },
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("next turn succeeded")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let mut runtime = TestRuntime::new().llm(llm).build();
        runtime.send_message("finish privately").await;
        assert!(runtime.wait_for_done(Duration::from_secs(2)).await);

        let first_turn_messages = runtime.messages();
        assert_eq!(first_turn_messages.len(), 1);
        assert_eq!(first_turn_messages[0].message_type, MessageType::User);
        assert!(matches!(
            runtime.storage.get_current_state("test-conv"),
            Some(ConvState::Idle)
        ));
        assert_eq!(runtime.llm.recorded_requests().len(), 1);
        phoenix_time::timer::timeout(Duration::from_secs(1), async {
            while runtime.turn_usages().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("quiet-turn usage should be persisted");
        let first_usage = runtime.turn_usages();
        assert_eq!(first_usage[0].0, "gpt-6.2-astra");
        assert_eq!(first_usage[0].1.output_tokens, 18);
        assert_eq!(first_usage[0].1.reasoning_tokens, Some(18));
        assert_eq!(
            runtime.provider_replay_updates(),
            vec![phoenix_core::domain::provider_replay::ProviderReplayUpdate::Clear]
        );

        runtime.send_message("continue on the same model").await;
        assert!(runtime.wait_for_done(Duration::from_secs(2)).await);

        let messages = runtime.messages();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].message_type, MessageType::User);
        assert_eq!(messages[2].message_type, MessageType::Agent);
        assert_eq!(runtime.llm.recorded_requests().len(), 2);
        assert_eq!(runtime.turn_usages()[0].0, "gpt-6.2-astra");
    }

    #[tokio::test]
    async fn unavailable_call_reaches_next_request_with_error_without_execution() {
        let llm = MockLlmClient::new("test-model");
        llm.queue_response(LlmResponse::non_streaming(
            vec![ContentBlock::ToolUse {
                id: "unavailable-call".into(),
                name: "bash".into(),
                input: serde_json::json!({"command":"must not execute"}),
            }],
            false,
            Usage::default(),
        ));
        llm.queue_response(LlmResponse::non_streaming(
            vec![ContentBlock::text("done")],
            true,
            Usage::default(),
        ));
        let mut runtime = TestRuntime::new().llm(llm).build();
        runtime.send_message("continue").await;
        assert!(runtime.wait_for_done(Duration::from_secs(5)).await);
        assert!(runtime.tools.recorded_executions().is_empty());
        let requests = runtime.llm.recorded_requests();
        assert_eq!(requests.len(), 2);
        let next = &requests[1];
        assert!(next
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .any(|block| matches!(block,
            ContentBlock::ToolUse {id,name,..} if id == "unavailable-call" && name == "bash")));
        let errors: Vec<_> = next.messages.iter().flat_map(|message| &message.content).filter(|block| matches!(block,
            ContentBlock::ToolResult {tool_use_id,is_error:true,content,..} if tool_use_id == "unavailable-call" && content.contains("EUNAVAIL"))).collect();
        assert_eq!(errors.len(), 1);
    }

    /// Integration test: tool execution cycle
    #[tokio::test]
    async fn test_tool_execution_cycle() {
        use phoenix_llm::ContentBlock;

        let llm = MockLlmClient::new("test-model");
        // First response: tool call
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "bash",
                serde_json::json!({"op": "run", "cmd": "ls"}),
            )],
            end_turn: false,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });
        // Second response: text after tool
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("Done!")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let tools = MockToolExecutor::new().with_tool("bash", ToolOutput::success("file1\nfile2"));

        let mut rt = TestRuntime::new().llm(llm).tools(tools).build();
        rt.send_message("List files").await;

        assert!(rt.wait_for_done(Duration::from_secs(2)).await);

        let msgs = rt.messages();
        // User + Agent(tool_use) + Tool(result) + Agent(text)
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].message_type, MessageType::User);
        assert_eq!(msgs[1].message_type, MessageType::Agent);
        assert_eq!(msgs[2].message_type, MessageType::Tool);
        assert_eq!(msgs[3].message_type, MessageType::Agent);
    }

    /// Integration test: LLM error triggers error state
    #[tokio::test]
    async fn test_llm_error_handling() {
        let llm = MockLlmClient::new("test-model");
        llm.queue_error(LlmError::auth("Invalid API key"));

        let mut rt = TestRuntime::new().llm(llm).build();
        rt.send_message("Hi").await;

        // Should transition to error state
        assert!(rt.wait_for_state("error", Duration::from_secs(2)).await);
    }

    /// Integration test: cancel during LLM request (REQ-BED-005)
    ///
    /// LLM requests are spawned as background tasks and can be cancelled
    /// immediately via `CancellationToken`.
    #[tokio::test]
    async fn test_cancel_during_llm_request() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        // Use a longer delay - we'll cancel before it completes
        let llm = Arc::new(DelayedMockLlmClient::new(
            "test-model",
            Duration::from_secs(5),
        ));
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("Response that should be discarded")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let storage = Arc::new(InMemoryStorage::new());
        let tools = Arc::new(MockToolExecutor::new());
        let request_started = llm.request_started.clone();

        let context = ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(128, 0);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcast_tx,
        );

        tokio::spawn(async move { runtime.run().await });

        let start = phoenix_time::timer::Instant::now();

        // Send user message
        event_tx
            .send(Event::UserMessage {
                text: "Hello".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        // Wait for LLM request to start
        phoenix_time::timer::timeout(Duration::from_secs(1), request_started.notified())
            .await
            .expect("LLM request should start");

        // Cancel immediately after request starts
        event_tx
            .send(Event::UserCancel {
                reason: None,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            })
            .await
            .unwrap();

        // Wait for idle state (cancellation complete)
        let mut done = false;
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(2);
        while phoenix_time::timer::Instant::now() < deadline {
            match phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                Ok(Ok(SseEvent::AgentDone { .. })) => {
                    done = true;
                    break;
                }
                Ok(Ok(SseEvent::StateChange { state, .. })) => {
                    if matches!(state, crate::state_machine::ConvState::Idle) {
                        done = true;
                        break;
                    }
                }
                _ => {}
            }
        }

        let elapsed = start.elapsed();

        assert!(done, "Should complete");
        // Should complete in < 1 second, not wait for the 5 second LLM delay
        assert!(
            elapsed < Duration::from_secs(2),
            "Cancellation should be fast, took {elapsed:?}"
        );

        // Should only have user message - LLM response was discarded
        let msgs = storage.get_all_messages("test-conv");
        assert_eq!(msgs.len(), 1, "Should only have user message, got {msgs:?}");
        assert_eq!(msgs[0].message_type, MessageType::User);
    }

    /// Integration test: cancel during tool execution (REQ-BED-005)
    ///
    /// Tools are spawned as background tasks and can be cancelled immediately.
    #[tokio::test]
    async fn test_cancel_during_tool_execution() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        // Fast LLM, long tool delay that we'll cancel
        let llm = Arc::new(MockLlmClient::new("test-model"));
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "bash",
                serde_json::json!({"op": "run", "cmd": "echo hi"}),
            )],
            end_turn: false,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });
        // This response won't be used since tool is cancelled
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("Done")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let tools = Arc::new(
            DelayedMockToolExecutor::new(Duration::from_secs(5))
                .with_tool("bash", ToolOutput::success("hi")),
        );
        let execution_started = tools.execution_started.clone();

        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(128, 0);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcast_tx,
        );

        tokio::spawn(async move { runtime.run().await });

        let start = phoenix_time::timer::Instant::now();

        // Send user message
        event_tx
            .send(Event::UserMessage {
                text: "Run command".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        // Wait for tool execution to start
        phoenix_time::timer::timeout(Duration::from_secs(2), execution_started.notified())
            .await
            .expect("Tool execution should start");

        // Cancel immediately
        event_tx
            .send(Event::UserCancel {
                reason: None,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            })
            .await
            .unwrap();

        // Wait for AgentDone
        let mut done = false;
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(2);
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                done = true;
                break;
            }
        }

        let elapsed = start.elapsed();

        assert!(done, "Should complete");
        // Should complete in < 1 second, not wait for the 5 second tool delay
        assert!(
            elapsed < Duration::from_secs(2),
            "Cancellation should be fast, took {elapsed:?}"
        );
    }

    /// Integration test: Tool cancellation timing (Task 016)
    ///
    /// Verifies that tool cancellation happens quickly (< 200ms) as required
    /// by REQ-BED-005.
    #[tokio::test]
    async fn test_tool_cancellation_timing() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        // 5 second tool delay - we should NOT wait for this
        let llm = Arc::new(MockLlmClient::new("test-model"));
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "bash",
                serde_json::json!({"op": "run", "cmd": "sleep 100"}),
            )],
            end_turn: false,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let tools = Arc::new(
            DelayedMockToolExecutor::new(Duration::from_secs(5))
                .with_tool("bash", ToolOutput::success("done")),
        );
        let execution_started = tools.execution_started.clone();

        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(128, 0);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcast_tx,
        );

        tokio::spawn(async move { runtime.run().await });

        // Send user message to trigger tool execution
        event_tx
            .send(Event::UserMessage {
                text: "Run slow command".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        // Wait for tool execution to start
        phoenix_time::timer::timeout(Duration::from_secs(2), execution_started.notified())
            .await
            .expect("Tool execution should start");

        // Record time before cancel
        let cancel_start = phoenix_time::timer::Instant::now();

        // Send cancel
        event_tx
            .send(Event::UserCancel {
                reason: None,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            })
            .await
            .unwrap();

        // Wait for AgentDone event
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_millis(500);
        let mut agent_done = false;
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(10), broadcast_rx.recv()).await
            {
                agent_done = true;
                break;
            }
        }

        let cancel_elapsed = cancel_start.elapsed();

        assert!(agent_done, "Should receive AgentDone event");
        assert!(
            cancel_elapsed < Duration::from_millis(200),
            "Cancellation should complete in < 200ms, took {cancel_elapsed:?}"
        );
    }

    /// Liveness invariant (task 08692, P0): cancelling a conversation whose
    /// running tool ignores its cancellation token MUST still drive the
    /// conversation back to `Idle` (and emit `AgentDone`).
    ///
    /// `UncooperativeMockToolExecutor::execute()` never returns until released,
    /// modelling a tool blocked in a child process/syscall. Against current
    /// code this wedges in `CancellingTool` forever: `Effect::AbortTool` only
    /// flips the cooperative token and the spawned tool task checks
    /// `is_cancelled()` *after* `execute().await` returns — which it never does.
    ///
    /// Timing approach: a REAL bounded `phoenix_time::timer::timeout(3s)`, not a paused
    /// clock. The runtime runs on a spawned background task and the mock parks
    /// on a 3600s backstop sleep; a paused clock would require the test to
    /// drive `advance` deterministically across that spawned task, which does
    /// not compose cleanly here. The real timeout fails fast (≤3s) against
    /// current code and never hangs the suite.
    #[tokio::test]
    async fn cancel_with_uncooperative_tool_still_reaches_idle() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        let llm = Arc::new(MockLlmClient::new("test-model"));
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "bash",
                serde_json::json!({"op": "run", "cmd": "sleep 100"}),
            )],
            end_turn: false,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let tools = Arc::new(
            UncooperativeMockToolExecutor::new().with_tool("bash", ToolOutput::success("done")),
        );
        let execution_started = tools.execution_started.clone();

        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(128, 0);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcast_tx,
        );

        tokio::spawn(async move { runtime.run().await });

        event_tx
            .send(Event::UserMessage {
                text: "Run blocking command".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        // Wait for the uncooperative tool to start executing.
        phoenix_time::timer::timeout(Duration::from_secs(2), execution_started.notified())
            .await
            .expect("Tool execution should start");

        // Cancel while the tool is wedged.
        event_tx
            .send(Event::UserCancel {
                reason: None,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            })
            .await
            .unwrap();

        // Liveness assertion: AgentDone within a bounded deadline. The executor's
        // cancellation backstop (CANCELLATION_DEADLINE) is 3s; this assertion
        // window is deliberately longer so the backstop fires strictly before the
        // test gives up — the backstop deadline is the spec'd 3s, not this wait.
        let mut agent_done = false;
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(5);
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                agent_done = true;
                break;
            }
        }

        assert!(
            agent_done,
            "Cancelling an uncooperative tool must still reach Idle / emit AgentDone, \
             but the conversation stayed wedged in CancellingTool"
        );

        // And the persisted state must be Idle, not stuck mid-cancel.
        let final_state = storage.get_current_state("test-conv");
        assert!(
            matches!(final_state, Some(ConvState::Idle)),
            "Conversation should return to Idle after cancel, got {final_state:?}"
        );
    }

    async fn storage_with_spawn_round(conv_id: &str, tool_use_id: &str) -> Arc<InMemoryStorage> {
        let storage = Arc::new(InMemoryStorage::new());
        let assistant_id = format!("{conv_id}-spawn-assistant");
        storage
            .add_message(
                &assistant_id,
                conv_id,
                &MessageContent::agent(vec![ContentBlock::tool_use(
                    tool_use_id,
                    "spawn_agents",
                    serde_json::json!({"tasks": [{"task": "do thing", "mode": "work"}]}),
                )]),
                None,
                None,
            )
            .await
            .unwrap();
        storage
            .add_message(
                &phoenix_core::domain::tool_result_identity::tool_result_message_id(
                    &assistant_id,
                    tool_use_id,
                ),
                conv_id,
                &MessageContent::tool(tool_use_id, "Spawning sub-agents", false),
                None,
                None,
            )
            .await
            .unwrap();
        storage
    }

    /// REQ-BED-005a `CancellingSubAgentsDeadlineFires`: a parent wedged in
    /// `CancellingSubAgents` because a cancelled sub-agent never reported back
    /// must still reach `Idle` within the bounded cancellation deadline.
    ///
    /// This mirrors the incident: the parent enters `CancellingSubAgents` with a
    /// pending sub-agent, but no `SubAgentResult` ever arrives. The runtime is
    /// constructed directly in `CancellingSubAgents` (no event drives a result),
    /// so the only path to Idle is the liveness backstop. The assertion window is
    /// deliberately longer than the 3s `CANCELLATION_DEADLINE` so the backstop
    /// fires strictly before the test gives up.
    #[tokio::test]
    async fn cancelling_sub_agents_with_silent_sub_agent_still_reaches_idle() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::state::{PendingSubAgent, SubAgentMode};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        let storage = storage_with_spawn_round("test-conv", "spawn-1").await;
        let context = ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (_event_tx, event_rx) = mpsc::channel(32);
        let event_tx = mpsc::channel::<Event>(32).0;
        let broadcast_tx = crate::runtime::SseBroadcaster::new(128, 2);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let initial_state = ConvState::CancellingSubAgents {
            pending: vec![PendingSubAgent {
                child_id: None,
                agent_id: "sub-1".to_string(),
                task: "do thing".to_string(),
                mode: SubAgentMode::Work,
            }],
            completed_results: vec![],
            cause: crate::state_machine::event::CancelCause::UserRequested,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };

        let runtime = ConversationRuntime::new(
            context,
            initial_state,
            storage.clone(),
            Arc::new(MockLlmClient::new("test-model")),
            Arc::new(MockToolExecutor::new()),
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx,
            broadcast_tx,
        );

        let runtime_task = tokio::spawn(async move { runtime.run().await });

        // Liveness assertion: AgentDone within a bounded deadline. The backstop
        // is CANCELLING_SUBAGENTS_DEADLINE (6s); this window is longer so it
        // fires first.
        let mut agent_done = false;
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(8);
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                agent_done = true;
                break;
            }
        }

        runtime_task.abort();
        let _ = runtime_task.await;

        assert!(
            agent_done,
            "A parent wedged in CancellingSubAgents with a silent sub-agent must still \
             reach Idle / emit AgentDone via the liveness backstop"
        );

        let final_state = storage.get_current_state("test-conv");
        assert!(
            matches!(final_state, Some(ConvState::Idle)),
            "Conversation should return to Idle after the backstop fires, got {final_state:?}"
        );
        let messages = storage.get_all_messages("test-conv");
        let result = messages
            .iter()
            .find(|message| matches!(&message.content, MessageContent::Tool(tool) if tool.tool_use_id == "spawn-1"))
            .expect("durable spawn result");
        assert!(
            matches!(&result.content, MessageContent::Tool(tool) if tool.content().starts_with("Sub-agent results"))
        );
        assert_eq!(
            result
                .display_data
                .as_ref()
                .and_then(|data| data.get("type"))
                .and_then(serde_json::Value::as_str),
            Some("subagent_summary")
        );
    }

    /// Test that state machine cancel logic produces synthetic results
    /// (tests the state machine directly, not through runtime)
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn test_state_machine_cancel_produces_synthetic_results() {
        use crate::state_machine::state::{AssistantMessage, ToolCall, ToolInput};
        use crate::state_machine::{transition, CheckpointData, Effect};
        use phoenix_llm::ContentBlock;
        use std::path::PathBuf;

        let context = ConvContext::new(
            "test",
            PathBuf::from("/tmp"),
            "model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );

        // Build AssistantMessage with tool_use blocks for all 3 tools
        let assistant_message = AssistantMessage::new(
            uuid::Uuid::new_v4().to_string(),
            ["t1", "t2", "t3"]
                .into_iter()
                .map(|id| ContentBlock::tool_use(id, "bash", serde_json::json!({})))
                .collect(),
            None,
            None,
        );

        // State: executing tool with 2 more remaining
        let state = ConvState::ToolExecuting {
            current_tool: ToolCall::new(
                "t1",
                ToolInput::from(crate::tools::BashToolInput::run("cmd1")),
            ),
            remaining_tools: vec![
                ToolCall::new(
                    "t2",
                    ToolInput::from(crate::tools::BashToolInput::run("cmd2")),
                ),
                ToolCall::new(
                    "t3",
                    ToolInput::from(crate::tools::BashToolInput::run("cmd3")),
                ),
            ],
            completed_results: vec![],
            pending_sub_agents: vec![],
            assistant_message,
        };

        // Phase 1: UserCancel -> CancellingTool with AbortTool
        let result = transition(
            &state,
            &context,
            Event::UserCancel {
                reason: None,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            },
        )
        .unwrap();

        assert!(
            matches!(result.new_state, ConvState::CancellingTool { .. }),
            "Should go to CancellingTool"
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::AbortTool { .. })),
            "Should have AbortTool effect"
        );

        // Phase 2: ToolAborted -> Idle with PersistCheckpoint (atomic)
        let mut result2 = transition(
            &result.new_state,
            &context,
            Event::ToolAborted {
                tool_use_id: "t1".to_string(),
            },
        )
        .unwrap();

        assert!(matches!(
            result2.new_state,
            ConvState::CancellingTool { .. }
        ));
        for id in ["t2", "t3"] {
            result2 = transition(
                &result2.new_state,
                &context,
                Event::ToolComplete {
                    tool_use_id: id.into(),
                    result: crate::db::ToolResult::cancelled(
                        id.into(),
                        "Skipped due to cancellation",
                    ),
                },
            )
            .unwrap();
        }

        assert!(matches!(result2.new_state, ConvState::Idle));

        // Should have PersistCheckpoint effect with 3 synthetic results
        let persist = result2
            .effects
            .iter()
            .find(|e| matches!(e, Effect::PersistCheckpoint { .. }));
        assert!(persist.is_some(), "Should have PersistCheckpoint effect");

        if let Some(Effect::PersistCheckpoint { data }) = persist {
            let CheckpointData::ToolRound(round) = data;
            let tool_results = round.results();
            assert_eq!(tool_results.len(), 3, "Should have results for all 3 tools");
            assert!(
                tool_results.iter().all(|r| {
                    !r.finalized()
                        .expect("cancelled round result is finalized")
                        .is_success()
                }),
                "All should be marked as failed/cancelled"
            );
        }
    }

    // ========================================================================
    // Sub-Agent Integration Tests
    // ========================================================================

    /// Test sub-agent terminal tool: `submit_result` transitions to Completed
    #[tokio::test]
    async fn test_subagent_submit_result_transitions_to_completed() {
        use crate::state_machine::state::{SubmitResultInput, ToolCall, ToolInput};
        use crate::state_machine::{transition, ConvContext, Effect, Event};
        use std::path::PathBuf;

        // Create sub-agent context
        let context = ConvContext::sub_agent(
            "sub-agent-1",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            "test-root",
            Some("anthropic".into()),
        );

        // Start from LlmRequesting
        let state = ConvState::LlmRequesting { attempt: 1 };

        // LLM returns submit_result
        let submit_result_call = ToolCall::new(
            "tool-1",
            ToolInput::SubmitResult(SubmitResultInput {
                result: "Found 3 bugs".to_string(),
            }),
        );

        let event = Event::LlmResponse {
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "submit_result",
                serde_json::json!({ "result": "Found 3 bugs" }),
            )],
            tool_calls: vec![submit_result_call],
            end_turn: true,
            usage: Usage::default(),
            request_id: "test-req-id".to_string(),
        };

        let result = transition(&state, &context, event).unwrap();

        // Should transition to Completed
        match &result.new_state {
            ConvState::Completed { result } => {
                assert_eq!(result, "Found 3 bugs");
            }
            other => panic!("Expected Completed, got {other:?}"),
        }

        // Should have NotifyParent effect
        let notify = result
            .effects
            .iter()
            .any(|e| matches!(e, Effect::NotifyParent { .. }));
        assert!(notify, "Should have NotifyParent effect");
    }

    /// Test sub-agent terminal tool: `submit_error` transitions to Failed
    #[tokio::test]
    async fn test_subagent_submit_error_transitions_to_failed() {
        use crate::state_machine::state::{SubmitErrorInput, ToolCall, ToolInput};
        use crate::state_machine::{transition, ConvContext, Effect, Event};
        use std::path::PathBuf;

        let context = ConvContext::sub_agent(
            "sub-agent-1",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            "test-root",
            Some("anthropic".into()),
        );

        let state = ConvState::LlmRequesting { attempt: 1 };

        let submit_error_call = ToolCall::new(
            "tool-1",
            ToolInput::SubmitError(SubmitErrorInput {
                error: "File not found".to_string(),
            }),
        );

        let event = Event::LlmResponse {
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "submit_error",
                serde_json::json!({ "error": "File not found" }),
            )],
            tool_calls: vec![submit_error_call],
            end_turn: true,
            usage: Usage::default(),
            request_id: "test-req-id".to_string(),
        };

        let result = transition(&state, &context, event).unwrap();

        // Should transition to Failed
        match &result.new_state {
            ConvState::Failed { error, error_kind } => {
                assert_eq!(error, "File not found");
                assert!(matches!(error_kind, crate::db::ErrorKind::SubAgentError));
            }
            other => panic!("Expected Failed, got {other:?}"),
        }

        // Should have NotifyParent effect
        let notify = result
            .effects
            .iter()
            .any(|e| matches!(e, Effect::NotifyParent { .. }));
        assert!(notify, "Should have NotifyParent effect");
    }

    /// Test sub-agent cancellation: `UserCancel` transitions to Failed
    #[tokio::test]
    async fn test_subagent_cancel_transitions_to_failed() {
        use crate::state_machine::{transition, ConvContext, Effect, Event};
        use std::path::PathBuf;

        let context = ConvContext::sub_agent(
            "sub-agent-1",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            "test-root",
            Some("anthropic".into()),
        );

        // Can be in various states when cancelled
        let states = [ConvState::Idle, ConvState::LlmRequesting { attempt: 1 }];

        for state in states {
            let result = transition(
                &state,
                &context,
                Event::UserCancel {
                    reason: None,
                    cause: crate::state_machine::event::CancelCause::UserRequested,
                },
            )
            .unwrap();

            match &result.new_state {
                ConvState::Failed { error, error_kind } => {
                    assert!(error.contains("Cancelled"));
                    assert!(matches!(error_kind, crate::db::ErrorKind::Cancelled));
                }
                other => panic!("Expected Failed from {state:?}, got {other:?}"),
            }

            // Should have NotifyParent effect
            let notify = result
                .effects
                .iter()
                .any(|e| matches!(e, Effect::NotifyParent { .. }));
            assert!(
                notify,
                "Should have NotifyParent effect for cancel from {state:?}"
            );
        }
    }

    /// Test terminal tool validation: must be sole tool in response
    #[tokio::test]
    async fn test_subagent_terminal_tool_must_be_alone() {
        use crate::state_machine::state::{SubmitResultInput, ToolCall, ToolInput};
        use crate::state_machine::{transition, ConvContext, Event};
        use std::path::PathBuf;

        let context = ConvContext::sub_agent(
            "sub-agent-1",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            "test-root",
            Some("anthropic".into()),
        );

        let state = ConvState::LlmRequesting { attempt: 1 };

        // Two tools, one of which is terminal
        let bash_call = ToolCall::new(
            "tool-1",
            ToolInput::from(crate::tools::BashToolInput::run("ls")),
        );
        let submit_call = ToolCall::new(
            "tool-2",
            ToolInput::SubmitResult(SubmitResultInput {
                result: "done".to_string(),
            }),
        );

        let event = Event::LlmResponse {
            content: vec![
                ContentBlock::tool_use(
                    "tool-1",
                    "bash",
                    serde_json::json!({ "op": "run", "cmd": "ls" }),
                ),
                ContentBlock::tool_use(
                    "tool-2",
                    "submit_result",
                    serde_json::json!({ "result": "done" }),
                ),
            ],
            tool_calls: vec![bash_call, submit_call],
            end_turn: true,
            usage: Usage::default(),
            request_id: "test-req-id".to_string(),
        };

        let result = transition(&state, &context, event);

        // Should feed error results back to LLM (not transition to Failed)
        let result = result.expect("Should produce Ok transition");
        assert!(
            matches!(result.new_state, ConvState::LlmRequesting { .. }),
            "Should transition back to LlmRequesting to feed errors to LLM, got {:?}",
            result.new_state
        );
        assert!(
            result.effects.iter().any(|e| matches!(
                e,
                crate::state_machine::effect::Effect::PersistCheckpoint { .. }
            )),
            "Should have PersistCheckpoint with error results"
        );
        assert!(
            result
                .effects
                .iter()
                .any(|e| matches!(e, crate::state_machine::effect::Effect::RequestLlm)),
            "Should have RequestLlm effect"
        );
    }

    /// Test that parent conversations don't handle terminal tools specially
    #[tokio::test]
    async fn test_parent_ignores_terminal_tools() {
        use crate::state_machine::state::{SubmitResultInput, ToolCall, ToolInput};
        use crate::state_machine::{transition, ConvContext, Event};
        use std::path::PathBuf;

        // Parent context (not sub-agent)
        let context = ConvContext::new(
            "parent-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );

        let state = ConvState::LlmRequesting { attempt: 1 };

        // Same terminal tool, but for parent
        let submit_call = ToolCall::new(
            "tool-1",
            ToolInput::SubmitResult(SubmitResultInput {
                result: "done".to_string(),
            }),
        );

        let event = Event::LlmResponse {
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "submit_result",
                serde_json::json!({ "result": "done" }),
            )],
            tool_calls: vec![submit_call],
            end_turn: true,
            usage: Usage::default(),
            request_id: "test-req-id".to_string(),
        };

        let result = transition(&state, &context, event).unwrap();

        // Parent should go to ToolExecuting, not Completed
        assert!(
            matches!(result.new_state, ConvState::ToolExecuting { .. }),
            "Parent should go to ToolExecuting, got {:?}",
            result.new_state
        );
    }

    /// `spawn_agents` rejects a batch that exceeds the per-call sub-agent cap
    /// (`MAX_SUB_AGENTS_PER_SPAWN`), realising the bedrock `SpawnLimit`
    /// invariant. The whole call is rejected with a tool error — no truncation —
    /// before any spawn request is sent.
    #[tokio::test]
    async fn test_spawn_agents_rejects_over_cap() {
        use crate::runtime::ConversationRuntime;
        use crate::state_machine::state::{SpawnAgentsInput, SubAgentTask, ToolCall, ToolInput};
        use crate::state_machine::{ConvContext, Event};
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        let llm = Arc::new(MockLlmClient::new("test-model"));
        let tools = Arc::new(MockToolExecutor::new());
        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::new(
            "parent-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(128, 0);
        let _broadcast_rx = broadcast_tx.subscribe();

        let mut runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage,
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx,
            broadcast_tx,
        );

        // 11 tasks: one over the cap of 10.
        let tasks: Vec<SubAgentTask> = (0..11)
            .map(|i| SubAgentTask {
                task: format!("task {i}"),
                cwd: None,
                mode: None,
                execution: None,
                max_turns: None,
                agent_type: None,
            })
            .collect();
        let call = ToolCall::new(
            "spawn-1",
            ToolInput::SpawnAgents(SpawnAgentsInput { tasks }),
        );

        let event = runtime
            .start_spawn_agents_tool(&call)
            .expect("handler must not error out");

        match event {
            Some(Event::ToolComplete { result, .. }) => {
                assert!(
                    result.is_error(),
                    "over-cap spawn must produce an error result"
                );
                assert!(
                    result.output().contains("at most 10"),
                    "error should name the cap, got: {}",
                    result.output()
                );
            }
            other => panic!("expected ToolComplete error, got {other:?}"),
        }
    }

    /// Test that tool output containing "[command cancelled]" does NOT trigger `ToolAborted`
    /// when the cancellation token was NOT signaled.
    ///
    /// This is a regression test for a bug where the executor checked the output string
    /// instead of the cancellation token state, causing spurious `ToolAborted` events that
    /// violated the state machine contract (`ToolAborted` is only valid from `CancellingTool`).
    #[tokio::test]
    async fn test_cancelled_output_without_token_sends_tool_complete() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        // LLM returns a single tool call
        let llm = Arc::new(MockLlmClient::new("test-model"));
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "bash",
                serde_json::json!({"op": "run", "cmd": "echo test"}),
            )],
            end_turn: false,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });
        // After tool completes, LLM returns text
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("Done")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        // Tool executor returns output containing "[command cancelled]" string
        // BUT the cancellation token is NOT signaled (this is the key)
        let tools = Arc::new(MockToolExecutor::new().with_tool(
            "bash",
            ToolOutput::error("[command cancelled]"), // The problematic string!
        ));

        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(128, 0);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcast_tx,
        );

        tokio::spawn(async move { runtime.run().await });

        // Send user message
        event_tx
            .send(Event::UserMessage {
                text: "Run command".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        // Wait for completion with timeout
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(2);
        let mut agent_done = false;
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                agent_done = true;
                break;
            }
        }

        // Should complete successfully (not get stuck)
        assert!(
            agent_done,
            "Should receive AgentDone - tool output containing '[command cancelled]' \
             without token signal should produce ToolComplete, not ToolAborted"
        );

        // Verify conversation completed normally - check final state via storage
        let messages = storage.get_messages("test-conv").await.unwrap();
        assert!(
            messages.len() >= 3,
            "Should have user message, tool result, and agent response"
        );
    }

    /// Regression test for task 24680: a parent conversation whose LLM
    /// keeps issuing tool calls without ever producing a final answer must
    /// be capped, not loop forever.
    ///
    /// Simulates a stuck provider: every LLM response calls the valid
    /// `bash` tool, the mock tool executor reports success, and the next
    /// LLM turn repeats the same call instead of emitting `end_turn`. The
    /// "valid tool + success" shape is a strictly stronger test than an
    /// "unknown tool" loop — it proves the cap halts *correct* tool usage
    /// that simply never terminates, not just pathological error cases.
    ///
    /// With no cap this would fill the DB; with `parent_tool_cycle_cap = 3`
    /// the runtime halts after 3 completed LLM calls (the 4th attempt trips
    /// the guard), persists a system message, and returns to Idle so the
    /// user can send a follow-up.
    #[tokio::test]
    async fn test_parent_tool_cycle_cap_halts_runaway_loop() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        let llm = Arc::new(MockLlmClient::new("test-model"));
        // Queue enough responses to outrun the cap. The cap is 3, so the
        // 4th RequestLlm should trip it. Queue 10 for headroom.
        for _ in 0..10 {
            llm.queue_response(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::tool_use(
                    "tool-x",
                    "bash",
                    serde_json::json!({ "op": "run", "cmd": "echo loop" }),
                )],
                end_turn: false,
                usage: Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            });
        }

        // Every call reports success — this models the shape of the 24684 bug
        // (tool exists and runs cleanly, LLM just never stops calling it).
        // Note: 24684 was originally 24679 in git history; renumbered during
        // rebase to avoid collision with main's shell-integration task.
        let tools = Arc::new(MockToolExecutor::new().with_tool("bash", ToolOutput::success("ok")));
        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::new(
            "cap-test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(256, 0);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm.clone(),
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcast_tx,
        )
        .with_parent_tool_cycle_cap(3);

        tokio::spawn(async move { runtime.run().await });

        // Send an initial user message. The LLM then tool-loops forever
        // against the cap.
        event_tx
            .send(Event::UserMessage {
                text: "Start looping".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        // Wait for AgentDone, which fires when the runtime halts back to Idle.
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(5);
        let mut agent_done = false;
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                agent_done = true;
                break;
            }
        }
        assert!(
            agent_done,
            "Runtime should have emitted AgentDone after hitting the cap"
        );

        // The DB should contain the user message + system cap message +
        // a bounded number of agent/tool rows — NOT an unbounded loop.
        // Exact row count depends on how many cycles squeezed in before the
        // cancel lands; the cap is 3, so the upper bound is ~3 agent + 3 tool
        // messages plus bookkeeping. We assert "small" rather than an exact
        // number to stay robust against scheduling.
        let messages = storage.get_messages("cap-test-conv").await.unwrap();
        assert!(
            messages.len() < 20,
            "DB should contain a bounded set of messages, got {}",
            messages.len()
        );

        // The system cap message must be present and mention the cap.
        let has_cap_message = messages.iter().any(|m| {
            matches!(m.message_type, MessageType::System)
                && match &m.content {
                    MessageContent::System(s) => s.text.contains("Tool-use iteration limit"),
                    _ => false,
                }
        });
        assert!(
            has_cap_message,
            "Expected a system message explaining the cap, got: {:#?}",
            messages.iter().map(|m| &m.content).collect::<Vec<_>>()
        );
    }

    async fn run_loop_breaker_turn(
        conv_id: &str,
        prompt: &str,
        llm: Arc<MockLlmClient>,
        tools: Arc<MockToolExecutor>,
        cap: u32,
    ) -> Arc<InMemoryStorage> {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::new(
            conv_id,
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(256, 0);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcast_tx,
        )
        .with_parent_tool_cycle_cap(cap);

        tokio::spawn(async move { runtime.run().await });

        event_tx
            .send(Event::UserMessage {
                text: prompt.to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(5);
        let mut agent_done = false;
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                agent_done = true;
                break;
            }
        }
        assert!(agent_done, "Runtime should reach Idle for {conv_id}");
        storage
    }

    fn tool_call_response(id: String, name: &str, input: serde_json::Value) -> LlmResponse {
        LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::tool_use(id, name, input)],
            end_turn: false,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        }
    }

    #[tokio::test]
    async fn test_identical_tool_call_loop_blocks_on_third_and_halts_on_fourth() {
        let llm = Arc::new(MockLlmClient::new("test-model"));
        for idx in 1..=6 {
            llm.queue_response(tool_call_response(
                format!("call-{idx}"),
                "query_database",
                serde_json::json!({ "sql": "SELECT 1" }),
            ));
        }

        let tools =
            Arc::new(MockToolExecutor::new().with_tool("query_database", ToolOutput::success("1")));
        let storage = run_loop_breaker_turn(
            "loop-breaker-conv",
            "Start identical loop",
            llm,
            tools.clone(),
            100,
        )
        .await;

        assert_eq!(
            tools.recorded_executions().len(),
            2,
            "Only attempts 1 and 2 should execute; attempts 3 and 4 must be blocked before execution"
        );

        let messages = storage.get_messages("loop-breaker-conv").await.unwrap();
        let blocked_errors: Vec<_> = messages
            .iter()
            .filter_map(|m| match &m.content {
                MessageContent::Tool(result) if result.is_error => Some(result.content()),
                _ => None,
            })
            .collect();
        assert_eq!(
            blocked_errors.len(),
            2,
            "Expected block errors on attempts 3 and 4"
        );
        assert!(blocked_errors[0].contains("Repeated identical tool call blocked"));
        assert!(blocked_errors[1].contains("halting turn"));

        let has_halt_system_message = messages.iter().any(|m| {
            matches!(m.message_type, MessageType::System)
                && match &m.content {
                    MessageContent::System(s) => {
                        s.text.contains("Repeated identical tool call loop halted")
                    }
                    _ => false,
                }
        });
        assert!(
            has_halt_system_message,
            "Expected a system message explaining the identical tool call loop halt"
        );
    }

    #[tokio::test]
    async fn test_identical_tool_call_loop_exempts_bash_peek_polling() {
        let llm = Arc::new(MockLlmClient::new("test-model"));
        for idx in 1..=5 {
            llm.queue_response(tool_call_response(
                format!("peek-{idx}"),
                "bash",
                serde_json::json!({ "op": "peek", "handle": "b-1" }),
            ));
        }
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("Finished polling.")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let tools =
            Arc::new(MockToolExecutor::new().with_tool("bash", ToolOutput::success("running")));
        run_loop_breaker_turn("peek-exempt-conv", "Poll handle", llm, tools.clone(), 100).await;

        assert_eq!(
            tools.recorded_executions().len(),
            5,
            "All 5 bash peek calls should execute"
        );
    }

    #[tokio::test]
    async fn test_identical_tool_call_loop_allows_recovery_after_block() {
        let llm = Arc::new(MockLlmClient::new("test-model"));
        for idx in 1..=3 {
            llm.queue_response(tool_call_response(
                format!("call-{idx}"),
                "query_database",
                serde_json::json!({ "sql": "SELECT 1" }),
            ));
        }
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("Recovered after block.")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let tools =
            Arc::new(MockToolExecutor::new().with_tool("query_database", ToolOutput::success("1")));
        let storage = run_loop_breaker_turn(
            "loop-recovery-conv",
            "Recover from block",
            llm,
            tools.clone(),
            100,
        )
        .await;
        assert_eq!(tools.recorded_executions().len(), 2);

        let messages = storage.get_messages("loop-recovery-conv").await.unwrap();
        let has_halt_system_message = messages.iter().any(|m| {
            matches!(m.message_type, MessageType::System)
                && match &m.content {
                    MessageContent::System(s) => {
                        s.text.contains("Repeated identical tool call loop halted")
                    }
                    _ => false,
                }
        });
        assert!(
            !has_halt_system_message,
            "Recovery after block must not emit a halt system message"
        );
    }

    /// Regression test for task 24683: every `SseEvent::Token` for a given
    /// LLM turn must land on the broadcast channel before the corresponding
    /// `SseEvent::Message`.
    ///
    /// Before the fix: the executor's main task sent the LLM outcome as soon
    /// as `complete_streaming` returned, but the token-forwarder ran in its
    /// own `tokio::spawn`. With enough tokens buffered in the inner broadcast
    /// channel, the forwarder could still be draining when the outer
    /// broadcast channel had already seen `SseEvent::Message` — producing
    /// phantom streaming content in the client ("same message stuck
    /// repeatedly delivering itself").
    ///
    /// After the fix: the LLM task `drop`s the chunk sender and `awaits` the
    /// forwarder's `JoinHandle` before sending the outcome, guaranteeing the
    /// order we assert below.
    ///
    /// Uses the multi-thread runtime because on `current_thread` the race is
    /// not reachable: tasks spawned on the same thread are polled FIFO and
    /// the forwarder always drains before the main loop runs. Multi-thread
    /// allows genuine parallel scheduling between the forwarder and the
    /// outcome-routing / main-loop tasks, which is what real production
    /// looks like.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    // A single ordering scenario: streaming token deltas must arrive before the
    // finalized message; splitting the linear assert sequence would obscure it.
    #[allow(clippy::too_many_lines)]
    async fn test_streaming_tokens_ordered_before_message() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        // The race is inherently scheduler-dependent. Without the fix, a
        // single iteration catches the bug ~1 in 5 runs on a 4-worker
        // runtime — not reliable enough for CI. We run many independent
        // iterations back-to-back; with the fix all succeed, without it at
        // least one fails with overwhelming probability.
        const ITERATIONS: usize = 30;

        for iteration in 0..ITERATIONS {
            // 500 tokens is overkill but makes it vanishingly unlikely that
            // the forwarder finishes synchronously inside its spawn before
            // the LLM task progresses.
            let llm = Arc::new(StreamingMockLlmClient::new(500, "final text"));
            let tools = Arc::new(MockToolExecutor::new());
            let storage = Arc::new(InMemoryStorage::new());
            let context = ConvContext::new(
                format!("ordering-test-{iteration}"),
                PathBuf::from("/tmp"),
                "streaming-mock",
                200_000,
                16_384,
                Some("anthropic".into()),
            );
            let (event_tx, event_rx) = mpsc::channel(32);
            let broadcast_tx = crate::runtime::SseBroadcaster::new(4096, 0);
            let mut broadcast_rx = broadcast_tx.subscribe();

            let runtime = ConversationRuntime::new(
                context,
                ConvState::Idle,
                storage.clone(),
                llm,
                tools,
                Arc::new(BrowserSessionManager::default()),
                Arc::new(crate::tools::BashHandleRegistry::new()),
                Arc::new(crate::tools::TmuxRegistry::new()),
                Arc::new(ModelRegistry::new_empty()),
                crate::terminal::ActiveTerminals::new(),
                event_rx,
                event_tx.clone(),
                broadcast_tx,
            );

            // Runtime runs until its outcome_rx/event_rx both become empty
            // or it hits a terminal state. We don't join it — the runtime
            // holds its own internal event_tx clone, so dropping our test
            // clone isn't enough to make it exit, and waiting here would
            // hang the test. Letting it leak is fine at test scope because
            // `#[tokio::test]` gives each test function its own tokio
            // runtime and aborts all spawned tasks when that runtime drops
            // at the end of the test — the leaked runtimes never survive
            // into other tests.
            //
            // The design gap (runtime has no graceful-shutdown path) is
            // tracked as task 24685. Once that lands, this test can join
            // the handle instead of fire-and-forgetting it.
            tokio::spawn(async move { runtime.run().await });

            event_tx
                .send(Event::UserMessage {
                    text: "stream please".to_string(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: uuid::Uuid::new_v4().to_string(),
                    user_agent: None,
                    skill_invocation: None,
                })
                .await
                .unwrap();

            // Collect events until AgentDone or timeout.
            let mut last_token_idx: Option<usize> = None;
            let mut first_agent_msg_idx: Option<usize> = None;
            let mut seen_agent_done = false;

            let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(5);
            let mut idx = 0usize;
            while phoenix_time::timer::Instant::now() < deadline && !seen_agent_done {
                if let Ok(Ok(evt)) =
                    phoenix_time::timer::timeout(Duration::from_millis(100), broadcast_rx.recv())
                        .await
                {
                    match &evt {
                        SseEvent::Token { .. } => {
                            last_token_idx = Some(idx);
                        }
                        SseEvent::Message { message, .. } => {
                            if matches!(message.message_type, MessageType::Agent)
                                && first_agent_msg_idx.is_none()
                            {
                                first_agent_msg_idx = Some(idx);
                            }
                        }
                        SseEvent::AgentDone { .. } => {
                            seen_agent_done = true;
                        }
                        _ => {}
                    }
                    idx += 1;
                } else { /* keep polling until deadline */
                }
            }

            drop(event_tx);

            assert!(
                seen_agent_done,
                "iteration {iteration}: runtime should emit AgentDone"
            );
            let last_token = last_token_idx.unwrap_or_else(|| {
                panic!(
                    "iteration {iteration}: streaming mock emitted 500 tokens; at least one \
                     SseEvent::Token expected"
                )
            });
            let first_agent_msg = first_agent_msg_idx.unwrap_or_else(|| {
                panic!(
                    "iteration {iteration}: streaming mock should produce an Agent \
                     SseEvent::Message"
                )
            });

            assert!(
                last_token < first_agent_msg,
                "task 24683 regression (iteration {iteration}): last Token event (index \
                 {last_token}) arrived AT OR AFTER the Agent Message event (index \
                 {first_agent_msg}). The token forwarder's JoinHandle is no longer being \
                 awaited before the LLM outcome is sent, so trailing tokens can race past \
                 the Message — producing phantom streaming buffers in the client."
            );
        }
    }

    // ========================================================================
    // Adversarial cancellation-liveness QA (task 08692, P0)
    //
    // These pin the subtle state-machine-level invariants the cancellation
    // backstops rely on. They are pure-transition tests (no timing) so they are
    // deterministic and fast.
    // ========================================================================

    /// Vector 2: synthetic-vs-real result race in `CancellingSubAgents`.
    ///
    /// A real `SubAgentResult` for agent X drains X out of `pending` (last one →
    /// Idle). The backstop then injects a *duplicate* synthetic `TimedOut` for X.
    /// That duplicate must be rejected as `InvalidTransition` — no panic, no
    /// double-drain, and (separately verified) no negative pending count.
    #[tokio::test]
    async fn cancelling_sub_agents_duplicate_result_for_drained_agent_is_rejected() {
        use crate::state_machine::state::{PendingSubAgent, SubAgentMode, SubAgentOutcome};
        use crate::state_machine::{transition, ConvContext, Event};
        use std::path::PathBuf;

        let context = ConvContext::new(
            "test",
            PathBuf::from("/tmp"),
            "model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );

        // Single pending agent: the real result drives the last-one → Idle arm.
        let state = ConvState::CancellingSubAgents {
            pending: vec![PendingSubAgent {
                child_id: None,
                agent_id: "X".to_string(),
                task: "t".to_string(),
                mode: SubAgentMode::Work,
            }],
            completed_results: vec![],
            cause: crate::state_machine::event::CancelCause::UserRequested,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };

        // Real result for X → Idle.
        let result = transition(
            &state,
            &context,
            Event::SubAgentResult {
                agent_id: "X".to_string(),
                outcome: SubAgentOutcome::Success {
                    result: "real".to_string(),
                },
            },
        )
        .unwrap();
        assert!(
            matches!(result.new_state, ConvState::Idle),
            "Real last result should drain CancellingSubAgents → Idle, got {:?}",
            result.new_state
        );

        // Now Idle. The backstop's duplicate synthetic TimedOut for the
        // already-drained X must be rejected, not mis-applied. (Idle absorbs a
        // sub-agent-only event via the terminal-absorb path, so assert it does
        // NOT leave Idle and produces no effects.)
        let dup = transition(
            &result.new_state,
            &context,
            Event::SubAgentResult {
                agent_id: "X".to_string(),
                outcome: SubAgentOutcome::TimedOut,
            },
        );
        // Ok(absorb-in-Idle with no effects) or Err(hard rejection) both acceptable.
        if let Ok(r) = dup {
            assert!(
                matches!(r.new_state, ConvState::Idle),
                "Duplicate result in Idle must not leave Idle, got {:?}",
                r.new_state
            );
            assert!(
                r.effects.is_empty(),
                "Duplicate result in Idle must produce no effects, got {:?}",
                r.effects
            );
        }
    }

    /// Vector 2 (mid-drain variant): with two pending, a duplicate result for an
    /// agent that was already drained (no longer in `pending`) is an
    /// `InvalidTransition` — it must not underflow the pending set nor double-add
    /// to `completed_results`.
    #[tokio::test]
    async fn cancelling_sub_agents_duplicate_mid_drain_is_invalid_transition() {
        use crate::state_machine::state::{PendingSubAgent, SubAgentMode, SubAgentOutcome};
        use crate::state_machine::{transition, ConvContext, Event};
        use std::path::PathBuf;

        let context = ConvContext::new(
            "test",
            PathBuf::from("/tmp"),
            "model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );

        // Two pending: X already drained, only Y remains.
        let state = ConvState::CancellingSubAgents {
            pending: vec![PendingSubAgent {
                child_id: None,
                agent_id: "Y".to_string(),
                task: "ty".to_string(),
                mode: SubAgentMode::Work,
            }],
            completed_results: vec![],
            cause: crate::state_machine::event::CancelCause::UserRequested,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };

        // Duplicate TimedOut for X (not in pending) → InvalidTransition.
        let dup = transition(
            &state,
            &context,
            Event::SubAgentResult {
                agent_id: "X".to_string(),
                outcome: SubAgentOutcome::TimedOut,
            },
        );
        assert!(
            dup.is_err(),
            "A result for an agent not in pending must be rejected, got {:?}",
            dup.map(|r| r.new_state)
        );
    }

    /// Vector 4: a late stale tool outcome carrying the OLD `tool_use_id` must
    /// NOT affect a NEW `ToolExecuting` round started with a DIFFERENT id after
    /// the backstop forced Idle.
    ///
    /// The forwarder captures the tool's id at spawn (`forwarder_tool_use_id`),
    /// so a stale `ToolComplete`/`ToolAborted` carries the old id. The SM guards
    /// every tool-completion arm on `tool_use_id == current_tool.id`, so the
    /// stale id falls through to `InvalidTransition`.
    #[tokio::test]
    async fn stale_tool_outcome_with_old_id_does_not_affect_new_round() {
        use crate::state_machine::state::{AssistantMessage, ToolCall, ToolInput};
        use crate::state_machine::{transition, ConvContext, Event};
        use phoenix_llm::ContentBlock;
        use std::path::PathBuf;

        let context = ConvContext::new(
            "test",
            PathBuf::from("/tmp"),
            "model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );

        // New round with a DIFFERENT tool_use_id ("new-id").
        let assistant_message = AssistantMessage::new(
            uuid::Uuid::new_v4().to_string(),
            vec![ContentBlock::ToolUse {
                id: "new-id".to_string(),
                name: "bash".to_string(),
                input: serde_json::json!({}),
            }],
            None,
            None,
        );
        let new_state = ConvState::ToolExecuting {
            current_tool: ToolCall::new(
                "new-id",
                ToolInput::from(crate::tools::BashToolInput::run("cmd")),
            ),
            remaining_tools: vec![],
            completed_results: vec![],
            pending_sub_agents: vec![],
            assistant_message,
        };

        // Stale ToolComplete for the OLD id arrives.
        let stale = transition(
            &new_state,
            &context,
            Event::ToolComplete {
                tool_use_id: "old-id".to_string(),
                result: crate::db::ToolResult::cancelled("old-id".to_string(), "stale"),
            },
        );
        assert!(
            stale.is_err(),
            "Stale ToolComplete for an old tool_use_id must be rejected in a new \
             ToolExecuting round, got {:?}",
            stale.map(|r| r.new_state)
        );

        // Stale ToolAborted for the OLD id also rejected.
        let stale_abort = transition(
            &new_state,
            &context,
            Event::ToolAborted {
                tool_use_id: "old-id".to_string(),
            },
        );
        assert!(
            stale_abort.is_err(),
            "Stale ToolAborted for an old tool_use_id must be rejected, got {:?}",
            stale_abort.map(|r| r.new_state)
        );
    }

    /// Vector 4 (Idle variant): after the `CancellingTool` backstop forces Idle,
    /// the orphaned task's forwarded late `ToolComplete` must be absorbed/rejected
    /// in Idle without mis-applying.
    #[tokio::test]
    async fn late_tool_outcome_in_idle_is_harmless() {
        use crate::state_machine::{transition, ConvContext, Event};
        use std::path::PathBuf;

        let context = ConvContext::new(
            "test",
            PathBuf::from("/tmp"),
            "model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );

        let res = transition(
            &ConvState::Idle,
            &context,
            Event::ToolComplete {
                tool_use_id: "orphan".to_string(),
                result: crate::db::ToolResult::cancelled("orphan".to_string(), "late"),
            },
        );
        // Either a hard rejection or an absorb that stays in Idle is acceptable;
        // a transition OUT of Idle would be a bug.
        if let Ok(r) = res {
            assert!(
                matches!(r.new_state, ConvState::Idle),
                "Late ToolComplete in Idle must not leave Idle, got {:?}",
                r.new_state
            );
        }
    }

    /// Vector 1: the unified deadline must NOT restart on an
    /// `AwaitingSubAgents → AwaitingSubAgents` self-transition (one sub-agent
    /// resolves while others remain). `manage_deadline` keys re-arming on a
    /// `std::mem::discriminant` change, so a self-transition is the *same*
    /// discriminant and the in-flight deadline is preserved. This pins that
    /// discriminant equality directly — a regression to field-wise comparison or
    /// unconditional re-arm would let a stuck sub-agent run ~40min instead of 20.
    #[test]
    fn awaiting_sub_agents_self_transition_preserves_deadline_discriminant() {
        use crate::state_machine::state::{PendingSubAgent, SubAgentMode};

        let two = ConvState::AwaitingSubAgents {
            pending: vec![
                PendingSubAgent {
                    child_id: None,
                    agent_id: "a".to_string(),
                    task: "ta".to_string(),
                    mode: SubAgentMode::Work,
                },
                PendingSubAgent {
                    child_id: None,
                    agent_id: "b".to_string(),
                    task: "tb".to_string(),
                    mode: SubAgentMode::Work,
                },
            ],
            completed_results: vec![],
            spawn_tool_id: None,
        };
        let one = ConvState::AwaitingSubAgents {
            pending: vec![PendingSubAgent {
                child_id: None,
                agent_id: "b".to_string(),
                task: "tb".to_string(),
                mode: SubAgentMode::Work,
            }],
            completed_results: vec![],
            spawn_tool_id: None,
        };

        // Same variant → discriminant equal → manage_deadline keeps the clock.
        assert_eq!(
            std::mem::discriminant(&two),
            std::mem::discriminant(&one),
            "AwaitingSubAgents self-transition must keep the same discriminant so \
             manage_deadline preserves the original 20-minute deadline"
        );

        // Cross-check: AwaitingSubAgents → CancellingSubAgents IS a variant
        // change, so the deadline re-arms (to the 3s cancellation window).
        let cancelling = ConvState::CancellingSubAgents {
            pending: vec![PendingSubAgent {
                child_id: None,
                agent_id: "b".to_string(),
                task: "tb".to_string(),
                mode: SubAgentMode::Work,
            }],
            completed_results: vec![],
            cause: crate::state_machine::event::CancelCause::UserRequested,
            spawn_tool_id: Some("spawn-1".to_string()),

            forced_tool_retirement:
                phoenix_core::domain::sm_state::ForcedToolRetirement::NotObserved,
        };
        assert_ne!(
            std::mem::discriminant(&one),
            std::mem::discriminant(&cancelling),
            "AwaitingSubAgents → CancellingSubAgents must change discriminant so the \
             cancellation backstop replaces the long completion deadline"
        );
    }

    /// Vector 3 (end-to-end): after the `CancellingTool` backstop aborts a wedged
    /// tool task and forces Idle, a NEW user turn whose NEW tool task is started
    /// must run to completion — proving no stale `tool_task_handle` aborts the
    /// new task and no stale deadline interferes.
    ///
    /// Turn 1: uncooperative tool wedges → `UserCancel` → backstop fires (≤3s) →
    /// Idle. Turn 2: same executor is now cooperative → its tool completes and
    /// the second turn ends with `AgentDone` from a clean text response.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn new_tool_round_after_backstop_is_not_aborted_by_stale_handle() {
        use crate::runtime::{ConversationRuntime, SseEvent};
        use crate::state_machine::ConvContext;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        let llm = Arc::new(MockLlmClient::new("test-model"));
        // Turn 1: a tool call (will wedge).
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::tool_use(
                "tool-1",
                "bash",
                serde_json::json!({"op": "run", "cmd": "sleep 100"}),
            )],
            end_turn: false,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });
        // Turn 2: a tool call (cooperative now), then...
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::tool_use(
                "tool-2",
                "bash",
                serde_json::json!({"op": "run", "cmd": "echo hi"}),
            )],
            end_turn: false,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });
        // ...the post-tool LLM round returns a plain text answer → AgentDone.
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("done with second tool")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });

        let tools = Arc::new(
            FirstCallUncooperativeToolExecutor::new().with_tool("bash", ToolOutput::success("ok")),
        );
        let execution_started = tools.execution_started.clone();
        let cooperative_completed = tools.cooperative_completed.clone();

        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::new(
            "test-conv",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        let (event_tx, event_rx) = mpsc::channel(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(256, 0);
        let mut broadcast_rx = broadcast_tx.subscribe();

        let runtime = ConversationRuntime::new(
            context,
            ConvState::Idle,
            storage.clone(),
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx.clone(),
            broadcast_tx,
        );

        tokio::spawn(async move { runtime.run().await });

        // Turn 1.
        event_tx
            .send(Event::UserMessage {
                text: "wedge".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        phoenix_time::timer::timeout(Duration::from_secs(2), execution_started.notified())
            .await
            .expect("first (wedging) tool should start");

        // Cancel; backstop must drive to Idle.
        event_tx
            .send(Event::UserCancel {
                reason: None,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            })
            .await
            .unwrap();

        let mut reached_idle = false;
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_secs(5);
        while phoenix_time::timer::Instant::now() < deadline {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                reached_idle = true;
                break;
            }
        }
        assert!(reached_idle, "cancel must reach Idle via backstop");
        assert!(
            matches!(
                storage.get_current_state("test-conv"),
                Some(ConvState::Idle)
            ),
            "state must be Idle after backstop before starting turn 2"
        );

        // Turn 2: the NEW tool task must run cooperatively to completion. If a
        // stale handle/deadline aborted it, cooperative_completed never fires and
        // no second AgentDone arrives.
        event_tx
            .send(Event::UserMessage {
                text: "second".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: uuid::Uuid::new_v4().to_string(),
                user_agent: None,
                skill_invocation: None,
            })
            .await
            .unwrap();

        // The new tool task completes cooperatively.
        phoenix_time::timer::timeout(Duration::from_secs(3), cooperative_completed.notified())
            .await
            .expect(
                "second (cooperative) tool task must complete — a stale handle must not \
                 abort the new round's tool task",
            );

        // And the second turn reaches AgentDone (clean Idle).
        let mut second_done = false;
        let deadline2 = phoenix_time::timer::Instant::now() + Duration::from_secs(5);
        while phoenix_time::timer::Instant::now() < deadline2 {
            if let Ok(Ok(SseEvent::AgentDone { .. })) =
                phoenix_time::timer::timeout(Duration::from_millis(50), broadcast_rx.recv()).await
            {
                second_done = true;
                break;
            }
        }
        assert!(
            second_done,
            "second turn must reach AgentDone after the cooperative tool completes"
        );
        assert!(
            matches!(
                storage.get_current_state("test-conv"),
                Some(ConvState::Idle)
            ),
            "second turn must end in Idle"
        );
    }

    /// Vector 8 (the production incident — sub-agent half): a SUB-AGENT wedged in
    /// `CancellingTool` (its tool never observes the token) must, via its own
    /// `CancellingTool` backstop, reach the terminal `Failed` state AND emit
    /// `NotifyParent` — delivering a real `SubAgentResult(Failure/Cancelled)` to
    /// the parent so the parent's `CancellingSubAgents` fan-in stays correct.
    ///
    /// Constructed directly in `CancellingTool` (no tool task handle — modelling
    /// a tool that is already wedged/gone). The only path out is the backstop,
    /// which injects a synthetic `ToolAborted` → the sub-agent's
    /// `CancellingTool + ToolAborted -> Failed + NotifyParent` arm.
    #[tokio::test]
    async fn wedged_sub_agent_in_cancelling_tool_notifies_parent_via_backstop() {
        use crate::runtime::ConversationRuntime;
        use crate::state_machine::state::{AssistantMessage, SubAgentOutcome};
        use crate::state_machine::ConvContext;
        use phoenix_llm::ContentBlock;
        use std::path::PathBuf;
        use tokio::sync::mpsc;

        let storage = Arc::new(InMemoryStorage::new());
        let context = ConvContext::sub_agent(
            "sub-1",
            PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            "parent-conv",
            Some("anthropic".into()),
        );

        // The sub-agent's own event loop channel.
        let (event_tx, event_rx) = mpsc::channel::<Event>(32);
        // The parent's inbound channel — NotifyParent sends a SubAgentResult here.
        let (parent_tx, mut parent_rx) = mpsc::channel::<Event>(32);
        let broadcast_tx = crate::runtime::SseBroadcaster::new(128, 0);

        let assistant_message = AssistantMessage::new(
            uuid::Uuid::new_v4().to_string(),
            vec![ContentBlock::ToolUse {
                id: "wedged-tool".to_string(),
                name: "bash".to_string(),
                input: serde_json::json!({}),
            }],
            None,
            None,
        );
        let initial_state = ConvState::CancellingTool {
            tool_use_id: "wedged-tool".to_string(),
            cause: crate::state_machine::event::CancelCause::UserRequested,
            skipped_tools: vec![],
            completed_results: vec![],
            assistant_message,
            pending_sub_agents: vec![],
        };
        let runtime = ConversationRuntime::new(
            context,
            initial_state,
            storage.clone(),
            Arc::new(MockLlmClient::new("test-model")),
            Arc::new(UncooperativeMockToolExecutor::new()),
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            event_rx,
            event_tx,
            broadcast_tx,
        )
        .with_parent_dispatch(
            "parent-conv".to_string(),
            Arc::new(crate::runtime::TestConversationEventDispatcher::new(
                parent_tx,
            )),
        );

        tokio::spawn(async move { runtime.run().await });

        // The sub-agent's CancellingTool backstop (3s) must drive it to Failed and
        // emit NotifyParent → a SubAgentResult on the parent channel. Window is
        // longer than the 3s deadline so the backstop fires first.
        let received = phoenix_time::timer::timeout(Duration::from_secs(6), parent_rx.recv())
            .await
            .expect("parent must receive a SubAgentResult within the backstop deadline");

        match received {
            Some(Event::SubAgentResult { agent_id, outcome }) => {
                assert_eq!(
                    agent_id, "sub-1",
                    "result must identify the wedged sub-agent"
                );
                assert!(
                    matches!(outcome, SubAgentOutcome::Failure { .. }),
                    "a cancelled/backstopped sub-agent must report Failure to the parent, \
                     got {outcome:?}"
                );
            }
            other => panic!("expected SubAgentResult to parent, got {other:?}"),
        }

        // The sub-agent's persisted state must be terminal Failed, not stuck.
        let final_state = storage.get_current_state("sub-1");
        assert!(
            matches!(final_state, Some(ConvState::Failed { .. })),
            "wedged sub-agent must reach terminal Failed, got {final_state:?}"
        );
    }
}
