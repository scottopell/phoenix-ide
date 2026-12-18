//! LLM provider abstraction
//!
//! Provides a common interface for interacting with various LLM providers.
//!
//! Phoenix supports direct provider APIs and provider-compatible endpoints via
//! `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL`. A configured base URL is used as-is;
//! Phoenix does not append provider paths.
//!
//! ## Backend contract
//!
//! Each model has a [`ModelBackend`] that couples the route/auth family with the
//! wire protocol. `ModelBackend::Anthropic` uses Anthropic Messages-compatible
//! requests. `ModelBackend::OpenAIResponses` uses `OpenAI` Responses-compatible
//! requests. `ModelBackend::OpenAIChatCompletions` uses OpenAI-compatible Chat
//! Completions requests. Externally configured models use the same backend values,
//! so config says what Phoenix should speak rather than who hosts the model.
//!
//! ## Authentication
//!
//! Direct Anthropic calls use `x-api-key`. Helper-issued credentials may choose
//! an alternate header style for provider-compatible endpoints. `OpenAI`
//! Responses and Chat Completions calls use bearer auth. The ChatGPT/Codex bridge
//! only applies to built-in `OpenAI` Responses models.
//!
//! ## Discovery
//!
//! With `LLM_API_KEY_HELPER` and base URL overrides, Phoenix derives `/v1/models`
//! URLs from those base URLs and filters the configured model set to discovered
//! IDs when possible. Discovery is opportunistic: if listing is unavailable,
//! Phoenix falls back to the configured model set.
//!
//! ## Streaming
//!
//! All streaming requests use `Transfer-Encoding: chunked` with
//! `Content-Type: text/event-stream`. Phoenix parses SSE events with
//! chunk-boundary splits, bare `\r` line endings, and multi-line `data:` fields.
//!

pub mod access;
mod anthropic;
#[cfg(feature = "test-support")]
pub use anthropic::render_anthropic_request_for_test;
pub mod codex_credential;
pub mod codex_login;
pub mod codex_reset_credits;
pub mod connectivity;
pub mod credential_helper;
mod discovery;
mod error;
mod headers;
mod mock;
mod model_config;
mod models;
mod openai;
#[cfg(feature = "test-support")]
pub use openai::render_responses_request_for_test;
mod process_group;
#[cfg(test)]
mod proptests;
pub mod rate_limit;
mod registry;
mod retry_guidance;
mod service;
pub(crate) mod sse;

pub use access::{AccessPlanName, ConnectivityProbe, DeclaredAccess, ProbeTarget};
pub use codex_credential::{
    CodexCredential, CODEX_BACKEND_URL, CODEX_BRIDGE_CONTEXT_WINDOW, CODEX_USAGE_URL,
};
pub use connectivity::{
    CheckFreshness, ConnectivityChecker, ProbeFailure, ProbeFailureReason, ProbeOutcome,
    TransportFailure,
};
pub use credential_helper::{CredentialHelper, CredentialStatus};
pub use discovery::discover_codex_models;
pub use error::{InputContextOverflow, LlmAttemptReason, LlmError, LlmErrorKind};
pub use retry_guidance::RetryAfter;
// AutoRetryPolicy / UserResumePolicy live in phoenix-core
// (phoenix_core::domain::retry_policy) and are not re-exported here: nothing
// imports them via a `phoenix_llm::` path. Their only consumer is the persisted
// error-kind schema, which references the domain crate directly.
// Re-exported types: QuotaDetails is consumed by `LlmOutcome::UsageLimitReached`
// and the executor mapper. CreditsSnapshot / RateLimitWindow live behind it,
// accessed via the `rate_limit` submodule.
pub use models::{
    all_models, merge_model_specs, parse_external_models, EffortCapabilities, ModelAccessRoute,
    ModelBackend, ModelInfo, ModelSource, ModelSpec, NativeDefault,
};
#[allow(unused_imports)]
pub use rate_limit::{CreditsSnapshot, QuotaDetails, RateLimitWindow};
#[allow(unused_imports)]
// CredentialSource + ResolvedAuth + AuthStyle: public API for downstream consumers
pub use registry::{
    legacy_model_replacement, resolve_plan_credentials, validate_user_config_file,
    AccessPlanAuthKind, AccessPlanStatus, AuthStyle, CredentialSource, ExecutionRoute,
    ListingState, ListingStatus, LlmAuth, LlmConfig, ModelRegistry, PlanCredential,
    RejectionRecovery, RejectionTerminal, ResolvedAuth, RouteId,
};
pub use service::{LlmAttemptDeadline, LlmServiceImpl};
// `types` (ContentBlock, Usage, ImageSource, …) live in phoenix-core. Alias
// the module back as `types` and glob-re-export so both `phoenix_llm::types::X`
// and `phoenix_llm::X` paths resolve for downstream consumers.
pub use phoenix_core::domain::llm_types::{self as types, *};

mod stream_telemetry;

use async_trait::async_trait;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::Instrument;

/// Chunks emitted during streaming. Only text deltas are forwarded to the UI;
/// tool input fragments are accumulated internally by the provider.
#[derive(Debug, Clone)]
pub enum TokenChunk {
    Text(String),
    /// Mid-stream quota snapshot from the codex backend's
    /// `codex.rate_limits` SSE event. Emitted on every turn (not only
    /// pre-429), so the UI can show usage trends before the user hits the
    /// terminal `UsageLimitReached` state.
    RateLimitSnapshot(Box<QuotaDetails>),
}

/// Provider request-shape limits that apply to continuation summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationRequestLimits {
    /// The route has no known request-shape limit beyond its token window.
    TokenWindowOnly,
    /// The route accepts at most `total` provider input items. `prefix_items`
    /// are provider-owned items inserted after history planning and are
    /// therefore subtracted structurally rather than by caller convention.
    MaxInputItems {
        total: std::num::NonZeroUsize,
        prefix_items: usize,
    },
}

impl ContinuationRequestLimits {
    /// Conservative Codex bridge bound. The backend's exact ceiling is not
    /// documented; this reserves one item beyond 900 history messages for the
    /// appended continuation prompt.
    #[must_use]
    pub const fn codex_bridge() -> Self {
        Self::MaxInputItems {
            total: std::num::NonZeroUsize::MIN.saturating_add(900),
            prefix_items: 0,
        }
    }

    /// GPT-5.6 Responses Lite prepends additional-tools and developer-
    /// instructions items after continuation history has been planned.
    #[must_use]
    pub const fn codex_responses_lite() -> Self {
        Self::MaxInputItems {
            total: std::num::NonZeroUsize::MIN.saturating_add(900),
            prefix_items: 2,
        }
    }

    #[must_use]
    pub const fn max_input_items(self) -> Option<usize> {
        match self {
            Self::TokenWindowOnly => None,
            Self::MaxInputItems { total, .. } => Some(total.get()),
        }
    }

    #[must_use]
    pub const fn max_history_messages(self, reserved_input_items: usize) -> Option<usize> {
        match self {
            Self::MaxInputItems {
                total,
                prefix_items,
            } => Some(
                total
                    .get()
                    .saturating_sub(prefix_items)
                    .saturating_sub(reserved_input_items),
            ),
            Self::TokenWindowOnly => None,
        }
    }
}

/// Provider counting evidence includes the endpoint's documented uncertainty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderInputCount {
    OpenAiCompleteInput {
        tokens: usize,
    },
    /// Anthropic describes this as an estimate and excludes prompt caching.
    AnthropicEstimate {
        tokens: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputCountFallback {
    LocalReady,
    BudgetSpent,
    Unavailable,
    Failed,
    TimedOut,
}

impl ProviderInputCount {
    #[must_use]
    pub const fn tokens(self) -> usize {
        match self {
            Self::OpenAiCompleteInput { tokens } | Self::AnthropicEstimate { tokens } => tokens,
        }
    }
}

/// Common interface for LLM providers
#[async_trait]
pub trait LlmService: Send + Sync {
    fn tool_discovery_mode(&self) -> phoenix_core::domain::tool_discovery::ToolDiscoveryMode {
        phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager
    }

    /// Verified input-token ceiling independent of the requested output budget.
    fn max_input_tokens(&self) -> Option<usize> {
        None
    }

    /// Complete provider-rendered input occupancy, without a generation attempt.
    async fn count_input(
        &self,
        _request: &LlmRequest,
    ) -> Result<Option<ProviderInputCount>, LlmError> {
        Ok(None)
    }

    /// Make a non-streaming completion request
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError>;

    /// Streaming completion: emits text chunks via `chunk_tx` as they arrive,
    /// then returns the fully assembled `LlmResponse` (identical to `complete()`).
    /// Default implementation calls `complete()` with no streaming.
    async fn complete_streaming(
        &self,
        request: &LlmRequest,
        chunk_tx: &mpsc::Sender<TokenChunk>,
    ) -> Result<LlmResponse, LlmError> {
        // Default: ignore chunk_tx, fall back to non-streaming
        let _ = chunk_tx;
        self.complete(request).await
    }

    /// Get the model ID
    fn model_id(&self) -> &str;

    /// Exact model spelling emitted by the provider request, when exposed.
    fn outbound_model_name(&self) -> Option<&str> {
        None
    }

    fn diagnostic_route_class(&self) -> phoenix_core::domain::request_capacity::SafeRouteClass {
        phoenix_core::domain::request_capacity::SafeRouteClass::Unknown
    }

    fn continuation_route_key(&self) -> String {
        self.model_id().to_owned()
    }

    /// Configured route fields, for registry tests.
    #[cfg(test)]
    fn route_debug(&self) -> Option<crate::service::RouteDebug> {
        None
    }

    /// True if this service routes through the ChatGPT-backend codex bridge.
    /// Consumed by [`crate::ModelSpec::context_window_for`] to apply the
    /// bridge's 272K cap regardless of the model's platform-API ceiling.
    /// Default `false` covers Anthropic, mock, and direct `OpenAI`.
    fn uses_codex_bridge(&self) -> bool {
        false
    }

    fn uses_official_openai_responses(&self) -> bool {
        false
    }

    /// True when this service reaches Anthropic through the official direct
    /// Claude API (no compatible/proxy base-URL override). Consumed by
    /// [`crate::ModelSpec::service_tier_capabilities_for`] so Anthropic Fast
    /// mode is advertised only on the route where it exists. Default `false`
    /// covers non-Anthropic and proxied routes.
    fn uses_official_anthropic(&self) -> bool {
        false
    }

    fn uses_gemini_developer_chat(&self) -> bool {
        false
    }

    /// Request-shape limits for tool-less continuation-summary requests.
    fn continuation_request_limits(&self) -> ContinuationRequestLimits {
        ContinuationRequestLimits::TokenWindowOnly
    }

    /// Outbound wire identity for the legacy golden route table.
    #[cfg(test)]
    fn route_wire_snapshot(&self) -> Option<RouteWireSnapshot> {
        None
    }
}

/// Endpoint, auth header style, headers and tags a service sends.
#[cfg(test)]
#[derive(Debug, Clone, serde::Serialize)]
pub struct RouteWireSnapshot {
    pub endpoint: Option<String>,
    pub auth_style: String,
    pub headers: Vec<(String, String)>,
    pub request_tags: std::collections::BTreeMap<String, String>,
}

/// Logging wrapper for LLM services
pub struct LoggingService {
    inner: Arc<dyn LlmService>,
    model_id: String,
    provider: &'static str,
    streaming_transport: LlmTransport,
}

impl LoggingService {
    pub fn new(
        inner: Arc<dyn LlmService>,
        provider: &'static str,
        streaming_transport: LlmTransport,
    ) -> Self {
        let model_id = inner.model_id().to_string();
        Self {
            inner,
            model_id,
            provider,
            streaming_transport,
        }
    }

    fn fallback_transport_for(&self, streaming: bool) -> LlmTransport {
        if self.streaming_transport == LlmTransport::InProcess {
            LlmTransport::InProcess
        } else if streaming {
            self.streaming_transport
        } else {
            LlmTransport::HttpJson
        }
    }
}

impl LoggingService {
    /// Span wrapping one provider call. `otel.name` overrides the exported
    /// span name so the Datadog resource is the model id (per-model latency
    /// and error aggregation); the tracing-side name stays `llm.request` for
    /// local log filtering. Usage/error fields are `Empty` until the call
    /// resolves.
    fn request_span(&self, request: &LlmRequest, streaming: bool) -> tracing::Span {
        let transport = self.fallback_transport_for(streaming);
        let telemetry = request.telemetry.as_ref();
        let generated_request_id = format!("llm-{}", rand::random::<u64>());
        let request_id = telemetry.map_or(generated_request_id.as_str(), |value| {
            value.request_id.as_str()
        });
        tracing::info_span!(
            target: "phoenix_llm::otel",
            "llm.request",
            otel.kind = "client",
            otel.name = %self.model_id,
            otel.status_code = tracing::field::Empty,
            model = %self.model_id,
            provider = self.provider,
            transport = transport.as_str(),
            streaming,
            conv_id = telemetry.map(|value| value.conversation_id.as_str()),
            root_conv_id = telemetry.map(|value| value.root_conversation_id.as_str()),
            request_id,
            retry_attempt = telemetry.map_or(1, |value| value.retry_attempt),
            effort_source = request.effective_effort.source().as_str(),
            effort_level = request.effective_effort.level().map(ModelEffort::as_wire_name),
            service_tier = request.service_tier.as_wire_name(),
            reserved_output_tokens = request.reserved_output_tokens(),
            input_tokens = tracing::field::Empty,
            output_tokens = tracing::field::Empty,
            reasoning_tokens = tracing::field::Empty,
            cache_read_tokens = tracing::field::Empty,
            cache_creation_tokens = tracing::field::Empty,
            error.kind = tracing::field::Empty,
            stream.first_provider_event_ms = tracing::field::Empty,
            stream.first_generation_event_ms = tracing::field::Empty,
            stream.first_visible_text_ms = tracing::field::Empty,
            stream.provider_event_count = tracing::field::Empty,
            stream.generation_event_count = tracing::field::Empty,
            stream.visible_text_event_count = tracing::field::Empty,
            stream.max_provider_gap_ms = tracing::field::Empty,
            stream.max_generation_gap_ms = tracing::field::Empty,
            stream.output_kind = tracing::field::Empty,
            stream.completed = tracing::field::Empty,
        )
    }

    fn record_stream_telemetry(span: &tracing::Span, telemetry: &ProviderStreamTelemetry) {
        if let Some(value) = telemetry.dispatch_to_first_provider_event_ms {
            span.record(
                "stream.first_provider_event_ms",
                i64::try_from(value).unwrap_or(i64::MAX),
            );
        }
        if let Some(value) = telemetry.dispatch_to_first_generation_event_ms {
            span.record(
                "stream.first_generation_event_ms",
                i64::try_from(value).unwrap_or(i64::MAX),
            );
        }
        if let Some(value) = telemetry.dispatch_to_first_visible_text_ms {
            span.record(
                "stream.first_visible_text_ms",
                i64::try_from(value).unwrap_or(i64::MAX),
            );
        }
        span.record(
            "stream.provider_event_count",
            telemetry.provider_event_count,
        );
        span.record(
            "stream.generation_event_count",
            telemetry.generation_event_count,
        );
        span.record(
            "stream.visible_text_event_count",
            telemetry.visible_text_event_count,
        );
        if let Some(value) = telemetry.max_provider_gap_ms {
            span.record(
                "stream.max_provider_gap_ms",
                i64::try_from(value).unwrap_or(i64::MAX),
            );
        }
        if let Some(value) = telemetry.max_generation_gap_ms {
            span.record(
                "stream.max_generation_gap_ms",
                i64::try_from(value).unwrap_or(i64::MAX),
            );
        }
        span.record("stream.output_kind", format!("{:?}", telemetry.output_kind));
        span.record("stream.completed", telemetry.completed);
    }

    fn finalize_capture(
        span: &tracing::Span,
        request: &LlmRequest,
        result: &Result<LlmResponse, LlmError>,
    ) {
        let Some(telemetry) = request.telemetry.as_ref() else {
            return;
        };
        let outcome = match result {
            Ok(_) => LlmAttemptOutcome::Success,
            Err(e) => match e.kind {
                LlmErrorKind::RateLimit => LlmAttemptOutcome::RateLimited,
                LlmErrorKind::UsageLimitReached => LlmAttemptOutcome::UsageLimitReached,
                LlmErrorKind::ServerError => LlmAttemptOutcome::ServerError,
                LlmErrorKind::InvalidResponse => LlmAttemptOutcome::InvalidResponse,
                LlmErrorKind::ServerOverloaded => LlmAttemptOutcome::ServerOverloaded,
                // Connectivity-unavailable is a classified network failure:
                // no new persisted outcome value, no outcome-schema migration owed.
                LlmErrorKind::Network | LlmErrorKind::ConnectivityUnavailable => {
                    LlmAttemptOutcome::NetworkError
                }
                LlmErrorKind::TimedOut => LlmAttemptOutcome::TimedOut,
                // Output-token exhaustion reuses the existing token-budget
                // outcome (REQ-LLM-006c): no new persisted outcome value, no
                // outcome-schema migration owed.
                LlmErrorKind::ContextWindowExceeded | LlmErrorKind::OutputTokensExhausted => {
                    LlmAttemptOutcome::TokenBudgetExceeded
                }
                LlmErrorKind::Auth => LlmAttemptOutcome::AuthError,
                LlmErrorKind::InvalidRequest
                | LlmErrorKind::PromptRejected
                | LlmErrorKind::ContentFilter => LlmAttemptOutcome::RequestRejected,
            },
        };
        let stream = match result {
            Ok(response) => Some(response.stream_telemetry.clone()),
            Err(_) => None,
        };
        let _ = telemetry
            .attempt_capture
            .finalize(LlmAttemptFinalization { stream, outcome });
        if let Some(metrics) = telemetry.attempt_capture.finalized() {
            Self::record_stream_telemetry(span, &metrics.stream);
        }
    }

    fn record_outcome(span: &tracing::Span, result: &Result<LlmResponse, LlmError>) {
        match result {
            Ok(response) => {
                span.record("input_tokens", response.usage.input_tokens);
                span.record("output_tokens", response.usage.output_tokens);
                if let Some(reasoning_tokens) = response.usage.reasoning_tokens {
                    span.record("reasoning_tokens", reasoning_tokens);
                }
                span.record("cache_read_tokens", response.usage.cache_read_tokens);
                span.record(
                    "cache_creation_tokens",
                    response.usage.cache_creation_tokens,
                );
                Self::record_stream_telemetry(span, &response.stream_telemetry);
            }
            Err(e) => {
                span.record("otel.status_code", "ERROR");
                span.record("error.kind", format!("{:?}", e.kind));
            }
        }
    }
}

#[async_trait]
impl LlmService for LoggingService {
    fn tool_discovery_mode(&self) -> phoenix_core::domain::tool_discovery::ToolDiscoveryMode {
        self.inner.tool_discovery_mode()
    }
    async fn count_input(
        &self,
        request: &LlmRequest,
    ) -> Result<Option<ProviderInputCount>, LlmError> {
        self.inner.count_input(request).await
    }
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let span = self.request_span(request, false);
        if self.streaming_transport == LlmTransport::InProcess {
            if let Some(telemetry) = &request.telemetry {
                telemetry.attempt_capture.begin(
                    telemetry,
                    self.provider,
                    &self.model_id,
                    self.fallback_transport_for(false),
                );
            }
        }
        let start = phoenix_time::Instant::now();
        let result = self.inner.complete(request).instrument(span.clone()).await;
        let duration = start.elapsed();
        Self::record_outcome(&span, &result);
        Self::finalize_capture(&span, request, &result);

        match &result {
            Ok(response) => {
                tracing::info!(
                    parent: &span,
                    model = %self.model_id,
                    duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                    input_tokens = response.usage.input_tokens,
                    output_tokens = response.usage.output_tokens,
                    "LLM request completed"
                );
            }
            Err(e) => {
                tracing::error!(
                    parent: &span,
                    model = %self.model_id,
                    duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                    error_kind = ?e.kind,
                    auto_retryable = e.kind.is_auto_retryable(),
                    user_resumable = e.kind.is_user_resumable(),
                    "LLM request failed"
                );
            }
        }

        result
    }

    async fn complete_streaming(
        &self,
        request: &LlmRequest,
        chunk_tx: &mpsc::Sender<TokenChunk>,
    ) -> Result<LlmResponse, LlmError> {
        let span = self.request_span(request, true);
        if self.streaming_transport == LlmTransport::InProcess {
            if let Some(telemetry) = &request.telemetry {
                telemetry.attempt_capture.begin(
                    telemetry,
                    self.provider,
                    &self.model_id,
                    self.fallback_transport_for(true),
                );
            }
        }
        let start = phoenix_time::Instant::now();

        let result = self
            .inner
            .complete_streaming(request, chunk_tx)
            .instrument(span.clone())
            .await;
        let duration = start.elapsed();
        Self::record_outcome(&span, &result);
        Self::finalize_capture(&span, request, &result);

        match &result {
            Ok(response) => {
                tracing::info!(
                    parent: &span,
                    model = %self.model_id,
                    duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                    input_tokens = response.usage.input_tokens,
                    output_tokens = response.usage.output_tokens,
                    first_provider_event_ms = response.stream_telemetry.dispatch_to_first_provider_event_ms,
                    first_generation_event_ms = response.stream_telemetry.dispatch_to_first_generation_event_ms,
                    first_visible_text_ms = response.stream_telemetry.dispatch_to_first_visible_text_ms,
                    provider_event_count = response.stream_telemetry.provider_event_count,
                    generation_event_count = response.stream_telemetry.generation_event_count,
                    visible_text_event_count = response.stream_telemetry.visible_text_event_count,
                    max_provider_gap_ms = response.stream_telemetry.max_provider_gap_ms,
                    max_generation_gap_ms = response.stream_telemetry.max_generation_gap_ms,
                    output_kind = ?response.stream_telemetry.output_kind,
                    stream_completed = response.stream_telemetry.completed,
                    "LLM streaming request completed"
                );
            }
            Err(e) => {
                tracing::error!(
                    parent: &span,
                    model = %self.model_id,
                    duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
                    error_kind = ?e.kind,
                    stream_failure_kind = ?e.kind,
                    auto_retryable = e.kind.is_auto_retryable(),
                    user_resumable = e.kind.is_user_resumable(),
                    "LLM streaming request failed"
                );
            }
        }

        result
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn outbound_model_name(&self) -> Option<&str> {
        self.inner.outbound_model_name()
    }

    fn diagnostic_route_class(&self) -> phoenix_core::domain::request_capacity::SafeRouteClass {
        self.inner.diagnostic_route_class()
    }

    fn continuation_route_key(&self) -> String {
        self.inner.continuation_route_key()
    }

    #[cfg(test)]
    fn route_debug(&self) -> Option<crate::service::RouteDebug> {
        self.inner.route_debug()
    }

    fn uses_codex_bridge(&self) -> bool {
        self.inner.uses_codex_bridge()
    }

    fn uses_official_openai_responses(&self) -> bool {
        self.inner.uses_official_openai_responses()
    }

    fn uses_official_anthropic(&self) -> bool {
        self.inner.uses_official_anthropic()
    }

    fn uses_gemini_developer_chat(&self) -> bool {
        self.inner.uses_gemini_developer_chat()
    }

    fn max_input_tokens(&self) -> Option<usize> {
        self.inner.max_input_tokens()
    }

    fn continuation_request_limits(&self) -> ContinuationRequestLimits {
        self.inner.continuation_request_limits()
    }

    #[cfg(test)]
    fn route_wire_snapshot(&self) -> Option<RouteWireSnapshot> {
        self.inner.route_wire_snapshot()
    }
}

/// Conservative character count for tool restrictions that a provider may append.
#[must_use]
pub fn tool_availability_advisory_chars(
    availability: &phoenix_core::domain::tool_availability::ToolAvailability,
) -> usize {
    let openai = openai::tool_advisory_text(availability);
    if openai.is_some() || anthropic::native_policy_needs_advisory(availability) {
        openai
            .as_ref()
            .map_or(0, |text| text.chars().count())
            .max(anthropic::tool_advisory(availability).chars().count())
    } else {
        0
    }
}
#[cfg(test)]
mod logging_tests {
    use super::*;
    use crate::mock::MockLlmService;

    #[test]
    fn logging_transport_matches_the_actual_call_path() {
        let http =
            LoggingService::new(Arc::new(MockLlmService), "anthropic", LlmTransport::HttpSse);
        assert_eq!(http.fallback_transport_for(false), LlmTransport::HttpJson);
        assert_eq!(http.fallback_transport_for(true), LlmTransport::HttpSse);

        let codex =
            LoggingService::new(Arc::new(MockLlmService), "openai", LlmTransport::Websocket);
        assert_eq!(codex.fallback_transport_for(false), LlmTransport::HttpJson);
        assert_eq!(codex.fallback_transport_for(true), LlmTransport::Websocket);

        let mock = LoggingService::new(Arc::new(MockLlmService), "mock", LlmTransport::InProcess);
        assert_eq!(mock.fallback_transport_for(false), LlmTransport::InProcess);
        assert_eq!(mock.fallback_transport_for(true), LlmTransport::InProcess);
    }
}
