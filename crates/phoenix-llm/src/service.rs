//! Unified LLM service implementation

use super::codex_credential::AccountBoundCodexCredential;
use super::models::{ApiFormat, ModelSpec};
use super::registry::{RejectionRecovery, RejectionTerminal};
use super::types::{LlmRequest, LlmResponse};
use super::{anthropic, openai, LlmAuth, LlmError, LlmService, TokenChunk, CODEX_BACKEND_URL};
use async_trait::async_trait;
use phoenix_time::DeadlineClock;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

const AWAITING_REFRESH_MESSAGE: &str =
    "Provider rejected the cached credential; refreshing it with the credential helper";

const DEFAULT_LLM_ATTEMPT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Total lifetime allowed for one provider attempt. The service captures one
/// absolute instant at dispatch; transport retries and fallback cannot renew it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LlmAttemptDeadline {
    duration: std::time::Duration,
    clock: DeadlineClock,
}

impl LlmAttemptDeadline {
    #[must_use]
    pub const fn new(duration: std::time::Duration) -> Self {
        Self {
            duration,
            clock: DeadlineClock::System,
        }
    }

    #[cfg(test)]
    pub(crate) const fn virtual_time(duration: std::time::Duration) -> Self {
        Self {
            duration,
            clock: DeadlineClock::Virtual,
        }
    }

    #[must_use]
    pub const fn duration(self) -> std::time::Duration {
        self.duration
    }
}

impl Default for LlmAttemptDeadline {
    fn default() -> Self {
        Self::new(DEFAULT_LLM_ATTEMPT_DEADLINE)
    }
}

pub(crate) async fn enforce_attempt_deadline<T>(
    policy: LlmAttemptDeadline,
    request: &LlmRequest,
    operation: impl std::future::Future<Output = Result<T, LlmError>>,
) -> Result<T, LlmError> {
    match policy.clock.timeout(policy.duration(), operation).await {
        Ok(result) => result,
        Err(expired) => {
            if let Some(telemetry) = &request.telemetry {
                let _ = telemetry
                    .attempt_capture
                    .finalize_timed_out(expired.elapsed);
            }
            Err(LlmError::timed_out(format!(
                "LLM provider attempt exceeded its {}s total deadline",
                policy.duration().as_secs()
            )))
        }
    }
}

/// Empty placeholder used when no tags should be forwarded — keeps the
/// provider-call signatures uniform without allocating per request.
fn empty_tags() -> &'static BTreeMap<String, String> {
    use std::sync::OnceLock;
    static EMPTY: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    EMPTY.get_or_init(BTreeMap::new)
}

/// Test-only snapshot of a service's configured route fields.
#[cfg(test)]
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct RouteDebug {
    pub headers: Vec<(String, String)>,
    pub request_tags: BTreeMap<String, String>,
    pub anthropic_base_url: Option<String>,
    pub openai_responses_base_url: Option<String>,
    pub openai_chat_completions_base_url: Option<String>,
}

/// Unified service implementation that dispatches by API format
pub struct LlmServiceImpl {
    pub spec: ModelSpec,
    request_name: crate::models::RequestModelName,
    /// LLM auth: credential source + header style.
    pub auth: LlmAuth,
    pub anthropic_base_url: Option<String>,
    pub openai_responses_base_url: Option<String>,
    pub openai_chat_completions_base_url: Option<String>,
    pub custom_headers: Vec<(String, String)>,
    /// Free-form metadata pairs injected as a top-level `tags` object on
    /// every outbound request. Phoenix doesn't interpret these — they're a
    /// pass-through channel for whatever proxy the request is routed
    /// through. Attached only when the request is going to a non-default
    /// endpoint (`*_base_url`); direct provider APIs reject unknown top-level
    /// fields. See `effective_request_tags`.
    pub request_tags: BTreeMap<String, String>,
    /// When true, `OpenAI` Responses requests target the `ChatGPT` backend
    /// (`chatgpt.com/backend-api/codex`) and the request body is adjusted:
    /// `store: false` is set and a default `instructions` value is injected
    /// when the caller did not provide one.
    pub use_codex_backend: bool,
    /// Account-bound Codex credential used for both the bearer token and the
    /// `chatgpt-account-id` header. A file switch to another account fails
    /// closed until registry reload publishes that account's catalog.
    pub(crate) codex_credential: Option<Arc<AccountBoundCodexCredential>>,
    /// WebSocket continuation is shared by all calls through this service and
    /// isolated by the caller's prompt-cache cohort.
    attempt_deadline: LlmAttemptDeadline,
    /// Per-chunk read timeout applied to open HTTP SSE streams.
    stream_read_timeout: std::time::Duration,
    /// Declared access plan; appended to the continuation route key.
    route_key_access: Option<crate::AccessPlanName>,
    /// The declared plan's connectivity checker; consulted when a request
    /// fails with a network error.
    connectivity_checker: Option<Arc<crate::connectivity::ConnectivityChecker>>,
    pub(crate) codex_ws_sessions: Arc<Mutex<openai::CodexWsSessions>>,
}

impl LlmServiceImpl {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        spec: ModelSpec,
        auth: LlmAuth,
        anthropic_base_url: Option<String>,
        openai_responses_base_url: Option<String>,
        openai_chat_completions_base_url: Option<String>,
        custom_headers: Vec<(String, String)>,
        request_tags: BTreeMap<String, String>,
    ) -> Self {
        Self {
            request_name: spec.default_request_name.clone(),
            spec,
            auth,
            anthropic_base_url,
            openai_responses_base_url,
            openai_chat_completions_base_url,
            custom_headers,
            request_tags,
            use_codex_backend: false,
            codex_credential: None,
            codex_ws_sessions: Arc::new(Mutex::new(openai::CodexWsSessions::default())),
            attempt_deadline: LlmAttemptDeadline::default(),
            stream_read_timeout: crate::sse::DEFAULT_SSE_STREAM_READ_TIMEOUT,
            route_key_access: None,
            connectivity_checker: None,
        }
    }

    /// Build a service that routes `OpenAI` Responses calls through the `ChatGPT`
    /// backend (codex bridge). The base URL is forced to `CODEX_BACKEND_URL`
    /// regardless of any `OPENAI_BASE_URL` setting; `Anthropic` URL fields are
    /// ignored on this path.
    #[must_use]
    pub(crate) fn new_with_codex_backend(
        spec: ModelSpec,
        auth: LlmAuth,
        custom_headers: Vec<(String, String)>,
        codex_credential: Arc<AccountBoundCodexCredential>,
    ) -> Self {
        Self {
            request_name: spec.default_request_name.clone(),
            spec,
            auth,
            anthropic_base_url: None,
            openai_responses_base_url: Some(CODEX_BACKEND_URL.to_string()),
            openai_chat_completions_base_url: None,
            custom_headers,
            // No proxy in front of the codex bridge — tags would be sent
            // directly to chatgpt.com which rejects unknown body fields.
            request_tags: BTreeMap::new(),
            use_codex_backend: true,
            codex_credential: Some(codex_credential),
            codex_ws_sessions: Arc::new(Mutex::new(openai::CodexWsSessions::default())),
            attempt_deadline: LlmAttemptDeadline::default(),
            stream_read_timeout: crate::sse::DEFAULT_SSE_STREAM_READ_TIMEOUT,
            route_key_access: None,
            connectivity_checker: None,
        }
    }

    #[must_use]
    pub(crate) fn with_request_name(mut self, name: crate::models::RequestModelName) -> Self {
        self.request_name = name;
        self
    }

    #[must_use]
    pub(crate) fn with_declared_access_plan(mut self, plan: crate::AccessPlanName) -> Self {
        self.route_key_access = Some(plan);
        self
    }

    #[must_use]
    pub fn with_connectivity_checker(
        mut self,
        checker: Arc<crate::connectivity::ConnectivityChecker>,
    ) -> Self {
        self.connectivity_checker = Some(checker);
        self
    }

    /// Reclassify a network failure as `ConnectivityUnavailable` when the
    /// plan's connectivity probe reports the plan unreachable.
    async fn classify_network_failure<T>(
        &self,
        result: Result<T, LlmError>,
    ) -> Result<T, LlmError> {
        let error = match result {
            Err(error) if error.kind == crate::LlmErrorKind::Network => error,
            other => return other,
        };
        let Some(checker) = self.connectivity_checker.as_ref() else {
            return Err(error);
        };
        match checker
            .check(crate::connectivity::CheckFreshness::ReuseRecent)
            .await
        {
            crate::connectivity::ProbeOutcome::Reachable => Err(error),
            crate::connectivity::ProbeOutcome::Unreachable(failure) => {
                tracing::warn!(
                    model = %self.spec.id,
                    plan = %checker.plan(),
                    probe_failure = %failure,
                    original_error = %error.message,
                    "Network error on a plan whose connectivity probe reports it unreachable"
                );
                Err(LlmError::connectivity_unavailable(
                    checker.user_message(&failure),
                ))
            }
        }
    }

    #[must_use]
    pub fn with_attempt_deadline(mut self, deadline: LlmAttemptDeadline) -> Self {
        self.attempt_deadline = deadline;
        self
    }

    /// Returns the tags map to attach on the wire for this request. Empty
    /// unless the request is routed through a non-default endpoint
    /// (the API-format-specific `*_BASE_URL` override). Direct-to-provider
    /// calls go out untagged so unknown-field rejection can't break us. The
    /// codex bridge sets
    /// `request_tags = BTreeMap::new()` in its constructor, so it stays
    /// untagged even though it does set `openai_responses_base_url`.
    fn effective_request_tags(&self, format_base_url: Option<&str>) -> &BTreeMap<String, String> {
        if format_base_url.is_some() {
            &self.request_tags
        } else {
            empty_tags()
        }
    }
}

#[async_trait]
impl LlmService for LlmServiceImpl {
    fn max_input_tokens(&self) -> Option<usize> {
        use phoenix_core::builtin_models::BuiltinModelId;
        (self.uses_official_openai_responses()
            && matches!(
                self.spec.builtin_model(),
                Some(BuiltinModelId::Gpt62Astra | BuiltinModelId::Gpt63Astra)
            ))
        .then_some(922_000)
    }

    fn tool_discovery_mode(&self) -> phoenix_core::domain::tool_discovery::ToolDiscoveryMode {
        use phoenix_core::domain::tool_discovery::ToolDiscoveryMode;
        match self.spec.backend.api_format() {
            ApiFormat::Anthropic if self.spec.supports_tool_search => ToolDiscoveryMode::Anthropic,
            ApiFormat::Anthropic => ToolDiscoveryMode::Eager,
            ApiFormat::OpenAIResponses => openai::native_tool_search_mode(
                &self.spec,
                self.use_codex_backend,
                self.openai_responses_base_url.as_deref(),
            ),
            ApiFormat::OpenAIChatCompletions => ToolDiscoveryMode::Local,
        }
    }
    async fn count_input(
        &self,
        request: &LlmRequest,
    ) -> Result<Option<super::ProviderInputCount>, LlmError> {
        if self.uses_official_openai_responses() {
            let key = self.auth.resolve().await?.credential;
            openai::count_input(
                &self.spec,
                &self.request_name,
                &key,
                &self.headers_for_provider(),
                request,
            )
            .await
            .map(Some)
        } else if self.uses_official_anthropic() {
            anthropic::count_input(
                &self.spec,
                &self.request_name,
                &self.resolve_auth().await?,
                &self.headers_for_provider(),
                request,
            )
            .await
        } else {
            Ok(None)
        }
    }
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        self.begin_provider_attempt(request, self.attempt_transport(false));
        Box::pin(enforce_attempt_deadline(
            self.attempt_deadline,
            request,
            async {
                let result = async {
                    let auth = self.resolve_auth().await?;
                    let error = match self.complete_inner(request, &auth).await {
                        Ok(response) => return Ok(response),
                        Err(error) => error,
                    };
                    match self.recover_rejected_auth(&error, &auth).await {
                        None => Err(error),
                        Some(RejectionRecovery::RetryNow) => {
                            tracing::warn!(
                                model = %self.spec.id,
                                "Auth failure; credential cache invalidated, retrying"
                            );
                            let refreshed = self.resolve_auth().await?;
                            let retry = self.complete_inner(request, &refreshed).await;
                            if let Err(ref error) = retry {
                                if self.codex_credential.is_some() {
                                    self.recover_rejected_auth(error, &refreshed).await;
                                }
                            }
                            retry
                        }
                        Some(recovery) => Err(self.unretried_rejection(error, recovery)),
                    }
                }
                .await;
                self.classify_network_failure(result).await
            },
        ))
        .await
    }

    async fn complete_streaming(
        &self,
        request: &LlmRequest,
        chunk_tx: &mpsc::Sender<TokenChunk>,
    ) -> Result<LlmResponse, LlmError> {
        self.begin_provider_attempt(request, self.attempt_transport(true));
        Box::pin(enforce_attempt_deadline(self.attempt_deadline, request, async {
            let result = async {
            let auth = self.resolve_auth().await?;
            let error = match self.complete_streaming_inner(request, chunk_tx, &auth).await {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            // A stream is never retried inline: tokens already sent through
            // chunk_tx would be duplicated.
            match self.recover_rejected_auth(&error, &auth).await {
                None => Err(error),
                Some(RejectionRecovery::RetryNow) => {
                    tracing::warn!(
                        model = %self.spec.id,
                        "Auth failure (streaming); credential cache invalidated (next request will use fresh credentials)"
                    );
                    Err(error)
                }
                Some(recovery) => Err(self.unretried_rejection(error, recovery)),
            }
            }
            .await;
            self.classify_network_failure(result).await
        }))
        .await
    }

    fn model_id(&self) -> &str {
        &self.spec.id
    }

    fn outbound_model_name(&self) -> Option<&str> {
        Some(self.request_name.as_str())
    }

    fn diagnostic_route_class(&self) -> phoenix_core::domain::request_capacity::SafeRouteClass {
        use phoenix_core::domain::request_capacity::SafeRouteClass as R;
        match self.spec.backend.api_format() {
            ApiFormat::Anthropic if self.anthropic_base_url.is_none() => R::AnthropicDirect,
            ApiFormat::Anthropic => R::AnthropicCompatible,
            ApiFormat::OpenAIResponses if self.use_codex_backend => R::CodexAuth,
            ApiFormat::OpenAIResponses if self.uses_official_openai_responses() => {
                R::OpenAiResponsesDirect
            }
            ApiFormat::OpenAIResponses => R::OpenAiResponsesCompatible,
            ApiFormat::OpenAIChatCompletions if self.openai_chat_completions_base_url.is_none() => {
                R::ChatCompletionsDirect
            }
            ApiFormat::OpenAIChatCompletions => R::ChatCompletionsCompatible,
        }
    }

    fn continuation_route_key(&self) -> String {
        let endpoint = match self.spec.backend.api_format() {
            ApiFormat::Anthropic => self
                .anthropic_base_url
                .as_deref()
                .unwrap_or("https://api.anthropic.com/v1/messages"),
            ApiFormat::OpenAIResponses if self.use_codex_backend => {
                "https://chatgpt.com/backend-api/codex/responses"
            }
            ApiFormat::OpenAIResponses => self
                .openai_responses_base_url
                .as_deref()
                .unwrap_or("https://api.openai.com/v1/responses"),
            ApiFormat::OpenAIChatCompletions => self
                .openai_chat_completions_base_url
                .as_deref()
                .unwrap_or("https://api.openai.com/v1/chat/completions"),
        };
        let route = format!(
            "{}:{}:{endpoint}",
            self.spec.backend.header_value(),
            self.request_name.as_str()
        );
        let route = if self.use_codex_backend {
            let account_id = self
                .codex_credential
                .as_ref()
                .map(|credential| credential.account_id());
            format!(
                "{route}:codex-account={}",
                serde_json::to_string(&account_id).expect("optional account string serializes")
            )
        } else {
            route
        };
        match &self.route_key_access {
            Some(plan) => format!("{route}:access={plan}"),
            None => route,
        }
    }

    #[cfg(test)]
    fn route_debug(&self) -> Option<RouteDebug> {
        Some(RouteDebug {
            headers: self.custom_headers.clone(),
            request_tags: self.request_tags.clone(),
            anthropic_base_url: self.anthropic_base_url.clone(),
            openai_responses_base_url: self.openai_responses_base_url.clone(),
            openai_chat_completions_base_url: self.openai_chat_completions_base_url.clone(),
        })
    }

    fn uses_codex_bridge(&self) -> bool {
        self.use_codex_backend
    }

    fn uses_official_openai_responses(&self) -> bool {
        self.spec.backend == crate::ModelBackend::OpenAIResponses
            && !self.use_codex_backend
            && openai::is_official_responses_route(self.openai_responses_base_url.as_deref())
    }

    fn uses_official_anthropic(&self) -> bool {
        self.spec.backend == crate::ModelBackend::Anthropic
            && anthropic::is_official_anthropic_route(self.anthropic_base_url.as_deref())
    }

    fn continuation_request_limits(&self) -> super::ContinuationRequestLimits {
        if self.use_codex_backend && openai::supports_responses_lite(&self.spec) {
            super::ContinuationRequestLimits::codex_responses_lite()
        } else if self.use_codex_backend {
            super::ContinuationRequestLimits::codex_bridge()
        } else {
            super::ContinuationRequestLimits::TokenWindowOnly
        }
    }

    #[cfg(test)]
    fn route_wire_snapshot(&self) -> Option<super::RouteWireSnapshot> {
        let endpoint = match self.spec.backend.api_format() {
            ApiFormat::Anthropic => self.anthropic_base_url.clone(),
            ApiFormat::OpenAIResponses => self.openai_responses_base_url.clone(),
            ApiFormat::OpenAIChatCompletions => self.openai_chat_completions_base_url.clone(),
        };
        Some(super::RouteWireSnapshot {
            request_tags: self.effective_request_tags(endpoint.as_deref()).clone(),
            endpoint,
            auth_style: format!("{:?}", self.auth.style()),
            headers: self.headers_for_provider(),
        })
    }
}

impl LlmServiceImpl {
    /// Build explicit custom headers and native Codex headers.
    /// When the Codex bridge is in use, the account ID is pinned to the same
    /// registry generation as its discovered model catalog.
    fn headers_for_provider(&self) -> Vec<(String, String)> {
        let mut headers = self.custom_headers.clone();
        if let Some(ref cred) = self.codex_credential {
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case("chatgpt-account-id"));
            headers.push((
                "chatgpt-account-id".to_string(),
                cred.account_id().to_owned(),
            ));
            // OpenAI-Beta is required by the ChatGPT-backend Responses
            // endpoint for the experimental Responses surface; Codex CLI
            // and Pi both send it. `originator` is OpenAI's telemetry-
            // attribution channel so traffic from Phoenix is identifiable
            // alongside Codex CLI and Pi traffic.
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("openai-beta"))
            {
                headers.push((
                    "OpenAI-Beta".to_string(),
                    "responses=experimental".to_string(),
                ));
            }
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("originator"))
            {
                headers.push(("originator".to_string(), "phoenix-ide".to_string()));
            }
        }
        headers
    }

    fn attempt_transport(&self, streaming: bool) -> super::LlmTransport {
        if !streaming {
            return super::LlmTransport::HttpJson;
        }
        if self.spec.backend.api_format() == ApiFormat::OpenAIResponses
            && self.use_codex_backend
            && crate::openai::supports_responses_lite(&self.spec)
        {
            super::LlmTransport::Websocket
        } else {
            super::LlmTransport::HttpSse
        }
    }

    fn begin_provider_attempt(&self, request: &LlmRequest, transport: super::LlmTransport) {
        if let Some(telemetry) = &request.telemetry {
            telemetry.attempt_capture.begin(
                telemetry,
                self.spec.backend.header_value(),
                &self.spec.id,
                transport,
            );
        }
    }

    async fn complete_inner(
        &self,
        request: &LlmRequest,
        auth: &super::ResolvedAuth,
    ) -> Result<LlmResponse, LlmError> {
        let headers = self.headers_for_provider();
        match self.spec.backend.api_format() {
            ApiFormat::Anthropic => {
                self.begin_provider_attempt(request, super::LlmTransport::HttpJson);
                anthropic::complete(
                    &self.spec,
                    &self.request_name,
                    auth,
                    self.anthropic_base_url.as_deref(),
                    &headers,
                    self.effective_request_tags(self.anthropic_base_url.as_deref()),
                    request,
                )
                .await
            }
            ApiFormat::OpenAIResponses => {
                openai::complete(
                    &self.spec,
                    &self.request_name,
                    &auth.credential,
                    self.openai_responses_base_url.as_deref(),
                    &headers,
                    self.effective_request_tags(self.openai_responses_base_url.as_deref()),
                    request,
                    self.use_codex_backend,
                )
                .await
            }
            ApiFormat::OpenAIChatCompletions => {
                openai::complete_chat(
                    &self.spec,
                    &self.request_name,
                    &auth.credential,
                    self.openai_chat_completions_base_url.as_deref(),
                    &headers,
                    self.effective_request_tags(self.openai_chat_completions_base_url.as_deref()),
                    request,
                )
                .await
            }
        }
    }

    /// Override the per-chunk read timeout for open HTTP SSE streams.
    /// Never renews `LlmAttemptDeadline` (REQ-LLM-011).
    #[must_use]
    pub fn with_stream_read_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.stream_read_timeout = timeout.max(std::time::Duration::from_millis(1));
        self
    }

    async fn complete_streaming_inner(
        &self,
        request: &LlmRequest,
        chunk_tx: &mpsc::Sender<TokenChunk>,
        auth: &super::ResolvedAuth,
    ) -> Result<LlmResponse, LlmError> {
        let headers = self.headers_for_provider();
        match self.spec.backend.api_format() {
            ApiFormat::Anthropic => {
                anthropic::complete_streaming(
                    &self.spec,
                    &self.request_name,
                    auth,
                    self.anthropic_base_url.as_deref(),
                    &headers,
                    self.effective_request_tags(self.anthropic_base_url.as_deref()),
                    request,
                    chunk_tx,
                    self.stream_read_timeout,
                )
                .await
            }
            ApiFormat::OpenAIResponses => {
                openai::complete_streaming_with_read_timeout(
                    &self.spec,
                    &self.request_name,
                    &auth.credential,
                    self.openai_responses_base_url.as_deref(),
                    &headers,
                    self.effective_request_tags(self.openai_responses_base_url.as_deref()),
                    request,
                    chunk_tx,
                    self.use_codex_backend,
                    Some(&self.codex_ws_sessions),
                    self.stream_read_timeout,
                )
                .await
            }
            ApiFormat::OpenAIChatCompletions => {
                openai::complete_streaming_chat(
                    &self.spec,
                    &self.request_name,
                    &auth.credential,
                    self.openai_chat_completions_base_url.as_deref(),
                    &headers,
                    self.effective_request_tags(self.openai_chat_completions_base_url.as_deref()),
                    request,
                    chunk_tx,
                    self.stream_read_timeout,
                )
                .await
            }
        }
    }

    /// Resolve auth credential for this request.
    async fn resolve_auth(&self) -> Result<super::ResolvedAuth, super::LlmError> {
        self.auth.resolve().await
    }

    /// Report a provider rejection of `auth` to its credential source.
    /// Returns `None` when `error` is not a credential rejection.
    async fn recover_rejected_auth(
        &self,
        error: &LlmError,
        auth: &super::ResolvedAuth,
    ) -> Option<RejectionRecovery> {
        let rejected = if self.codex_credential.is_some() {
            error.credential_rejected()
        } else {
            error.kind == super::LlmErrorKind::Auth
        };
        if rejected {
            Some(self.auth.on_rejected(auth).await)
        } else {
            None
        }
    }

    /// Shape a rejection error that is returned without an inline retry.
    fn unretried_rejection(&self, mut error: LlmError, recovery: RejectionRecovery) -> LlmError {
        match recovery {
            RejectionRecovery::AwaitSettlement => {
                tracing::warn!(
                    model = %self.spec.id,
                    error = %error.message,
                    "Provider rejected the cached credential; awaiting credential refresh"
                );
                error.message = format!("{AWAITING_REFRESH_MESSAGE} ({})", error.message);
                error.recovery_in_progress = true;
            }
            RejectionRecovery::Terminal(RejectionTerminal::RefreshedCredentialRejected) => {
                error.message = format!(
                    "The credential helper's refreshed credential was also rejected: {}",
                    error.message
                );
            }
            RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
            | RejectionRecovery::RetryNow => {}
        }
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::all_models;
    use crate::registry::{AuthStyle, CredentialSource, StaticCredential};
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;

    #[derive(Debug)]
    struct MissingCredential;

    #[async_trait::async_trait]
    impl crate::registry::CredentialSource for MissingCredential {
        async fn get(&self) -> Option<String> {
            None
        }

        async fn invalidate(&self) -> bool {
            false
        }

        async fn on_rejected(&self, _rejected: &str) -> RejectionRecovery {
            RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
        }
    }

    #[derive(Debug)]
    struct DelayedCredential;

    #[async_trait::async_trait]
    impl crate::registry::CredentialSource for DelayedCredential {
        async fn get(&self) -> Option<String> {
            std::future::pending().await
        }

        async fn invalidate(&self) -> bool {
            false
        }

        async fn on_rejected(&self, _rejected: &str) -> RejectionRecovery {
            RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
        }
    }

    fn request_with_capture() -> (LlmRequest, crate::LlmAttemptCapture) {
        let attempt_capture = crate::LlmAttemptCapture::new();
        let request = LlmRequest {
            system: vec![],
            messages: vec![],
            provider_replay: None,
            output_replay: Vec::new(),
            tool_availability: phoenix_core::domain::tool_availability::ToolAvailability::all(
                vec![],
            ),
            max_tokens: 16_384,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::EffectiveServiceTier::Standard,
            telemetry: Some(crate::LlmRequestTelemetry {
                capacity_plan_id: None,
                conversation_id: "conversation".to_string(),
                root_conversation_id: "root".to_string(),
                request_id: "request".to_string(),
                retry_attempt: 1,
                attempt_capture: attempt_capture.clone(),
            }),
            cache_key: crate::PromptCacheKey::stable("test"),
        };
        (request, attempt_capture)
    }

    fn make_service(
        anthropic_base_url: Option<&str>,
        openai_base_url: Option<&str>,
        tags: BTreeMap<String, String>,
    ) -> LlmServiceImpl {
        let spec = all_models()
            .into_iter()
            .find(|s| s.id == "claude-sonnet-5-5")
            .expect("claude-sonnet-5-5 must be in the model registry");
        let auth = LlmAuth::new(Arc::new(StaticCredential::new("k")), AuthStyle::ApiKey);
        LlmServiceImpl::new(
            spec,
            auth,
            anthropic_base_url.map(String::from),
            openai_base_url.map(String::from),
            None,
            vec![],
            tags,
        )
    }

    fn one_tag() -> BTreeMap<String, String> {
        let mut t = BTreeMap::new();
        t.insert("disable_data_logging".to_string(), "true".to_string());
        t
    }

    fn begin_test_attempt(capture: &crate::LlmAttemptCapture, request: &LlmRequest) {
        capture.begin(
            request.telemetry.as_ref().expect("test telemetry"),
            "openai",
            "gpt-test",
            crate::LlmTransport::Websocket,
        );
    }

    #[tokio::test(start_paused = true)]
    async fn active_non_visible_progress_cannot_extend_absolute_deadline() {
        let (request, capture) = request_with_capture();
        begin_test_attempt(&capture, &request);
        let progress_capture = capture.clone();
        let operation = async move {
            loop {
                // test-timing-allow: paused Tokio time is the deadline behavior under test
                phoenix_time::timer::sleep(std::time::Duration::from_secs(1)).await;
                progress_capture.publish_progress(crate::ProviderStreamTelemetry {
                    dispatch_to_first_provider_event_ms: Some(1_000),
                    dispatch_to_first_generation_event_ms: Some(1_000),
                    dispatch_to_first_visible_text_ms: None,
                    provider_event_count: 1,
                    generation_event_count: 1,
                    visible_text_event_count: 0,
                    max_provider_gap_ms: Some(1_000),
                    max_generation_gap_ms: Some(1_000),
                    output_kind: crate::StreamTelemetryOutputKind::Reasoning,
                    completed: false,
                });
            }
            #[allow(unreachable_code)]
            Ok::<(), LlmError>(())
        };
        let task = tokio::spawn({
            let request = request.clone();
            async move {
                enforce_attempt_deadline(
                    LlmAttemptDeadline::virtual_time(std::time::Duration::from_secs(10)),
                    &request,
                    operation,
                )
                .await
            }
        });

        tokio::task::yield_now().await;
        phoenix_time::timer::advance(std::time::Duration::from_secs(9)).await;
        assert!(!task.is_finished());
        phoenix_time::timer::advance(std::time::Duration::from_secs(1)).await;
        let error = task.await.unwrap().expect_err("deadline must win");
        assert_eq!(error.kind, crate::LlmErrorKind::TimedOut);
        let metrics = capture.finalized().expect("timeout metric");
        assert_eq!(metrics.outcome, crate::LlmAttemptOutcome::TimedOut);
        assert_eq!(metrics.total_duration_ms, 10_000);
        assert_eq!(metrics.stream.visible_text_event_count, 0);
        assert!(!metrics.stream.completed);
    }

    #[tokio::test(start_paused = true)]
    async fn fallback_phase_receives_only_remaining_absolute_budget() {
        let (request, capture) = request_with_capture();
        begin_test_attempt(&capture, &request);
        let reached_fallback = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fallback_flag = reached_fallback.clone();
        let operation = async move {
            // test-timing-allow: paused Tokio time models the pre-fallback phase
            phoenix_time::timer::sleep(std::time::Duration::from_secs(8)).await;
            fallback_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            // test-timing-allow: paused Tokio time proves fallback cannot renew the deadline
            phoenix_time::timer::sleep(std::time::Duration::from_secs(8)).await;
            Ok::<(), LlmError>(())
        };
        let task = tokio::spawn({
            let request = request.clone();
            async move {
                enforce_attempt_deadline(
                    LlmAttemptDeadline::virtual_time(std::time::Duration::from_secs(10)),
                    &request,
                    operation,
                )
                .await
            }
        });

        tokio::task::yield_now().await;
        phoenix_time::timer::advance(std::time::Duration::from_secs(8)).await;
        tokio::task::yield_now().await;
        assert!(reached_fallback.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!task.is_finished());
        phoenix_time::timer::advance(std::time::Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            task.await.unwrap().expect_err("shared deadline").kind,
            crate::LlmErrorKind::TimedOut
        );
        assert_eq!(
            capture
                .finalized()
                .expect("timeout metric")
                .total_duration_ms,
            10_000
        );
    }

    #[tokio::test(start_paused = true)]
    async fn success_before_deadline_remains_the_single_terminal_metric() {
        let (request, capture) = request_with_capture();
        begin_test_attempt(&capture, &request);
        let result = enforce_attempt_deadline(
            LlmAttemptDeadline::virtual_time(std::time::Duration::from_secs(10)),
            &request,
            async {
                // test-timing-allow: paused Tokio time places success before the deadline
                phoenix_time::timer::sleep(std::time::Duration::from_secs(9)).await;
                Ok::<_, LlmError>(())
            },
        )
        .await;
        assert!(result.is_ok());
        let success = capture
            .finalize(crate::LlmAttemptFinalization {
                stream: Some(crate::ProviderStreamTelemetry::non_streaming()),
                outcome: crate::LlmAttemptOutcome::Success,
            })
            .expect("started attempt");
        assert_eq!(success.outcome, crate::LlmAttemptOutcome::Success);
        assert_eq!(capture.finalize_cancelled(), Some(success));
    }

    #[test]
    fn unsupported_codex_model_attempt_transport_is_http_sse() {
        let mut spec = all_models()
            .into_iter()
            .find(|model| model.id == "gpt-6.2-sol")
            .expect("gpt-6.2-sol must be in the model registry");
        spec.backend = crate::ModelBackend::OpenAIResponses;
        spec.id = "unsupported-codex-model".into();
        let mut service = LlmServiceImpl::new(
            spec,
            LlmAuth::new(Arc::new(MissingCredential), AuthStyle::PlainBearer),
            None,
            None,
            None,
            vec![],
            BTreeMap::new(),
        );
        service.use_codex_backend = true;

        assert_eq!(
            service.attempt_transport(true),
            crate::LlmTransport::HttpSse
        );
    }

    #[tokio::test]
    async fn unsupported_codex_auth_failure_records_http_sse_transport() {
        let mut spec = all_models()
            .into_iter()
            .find(|model| model.id == "gpt-6.2-sol")
            .expect("gpt-6.2-sol must be in the model registry");
        spec.backend = crate::ModelBackend::OpenAIResponses;
        spec.id = "unsupported-codex-model".into();
        let mut service = LlmServiceImpl::new(
            spec,
            LlmAuth::new(Arc::new(MissingCredential), AuthStyle::PlainBearer),
            None,
            None,
            None,
            vec![],
            BTreeMap::new(),
        );
        service.use_codex_backend = true;
        let service: Arc<dyn LlmService> = Arc::new(service);
        let service = crate::LoggingService::new(service, "openai", crate::LlmTransport::HttpSse);
        let (request, capture) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(1);

        let error = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect_err("missing credential should fail before adapter dispatch");

        assert_eq!(error.kind, crate::LlmErrorKind::Auth);
        assert_eq!(
            capture.finalized().expect("attempt finalized").transport,
            crate::LlmTransport::HttpSse
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unsupported_codex_deadline_before_adapter_records_http_sse_transport() {
        let mut spec = all_models()
            .into_iter()
            .find(|model| model.id == "gpt-6.2-sol")
            .expect("gpt-6.2-sol must be in the model registry");
        spec.backend = crate::ModelBackend::OpenAIResponses;
        spec.id = "unsupported-codex-model".into();
        let mut service = LlmServiceImpl::new(
            spec,
            LlmAuth::new(Arc::new(DelayedCredential), AuthStyle::PlainBearer),
            None,
            None,
            None,
            vec![],
            BTreeMap::new(),
        )
        .with_attempt_deadline(LlmAttemptDeadline::virtual_time(
            std::time::Duration::from_millis(100),
        ));
        service.use_codex_backend = true;
        let service: Arc<dyn LlmService> = Arc::new(service);
        let service = crate::LoggingService::new(service, "openai", crate::LlmTransport::HttpSse);
        let (request, capture) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(1);

        let error = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect_err("deadline wins before credential or adapter work");

        assert_eq!(error.kind, crate::LlmErrorKind::TimedOut);
        assert_eq!(
            capture.finalized().expect("attempt finalized").transport,
            crate::LlmTransport::HttpSse
        );
    }

    #[tokio::test]
    async fn local_auth_failure_finalizes_the_service_dispatched_attempt() {
        let spec = all_models()
            .into_iter()
            .find(|model| model.id == "claude-sonnet-5-5")
            .expect("claude-sonnet-5-5 must be in the model registry");
        let service: Arc<dyn LlmService> = Arc::new(LlmServiceImpl::new(
            spec,
            LlmAuth::new(Arc::new(MissingCredential), AuthStyle::ApiKey),
            None,
            None,
            None,
            vec![],
            BTreeMap::new(),
        ));
        let service =
            crate::LoggingService::new(service, "anthropic", crate::LlmTransport::HttpSse);
        let (request, capture) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(1);

        let error = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect_err("missing local credential should fail");

        assert_eq!(error.kind, crate::LlmErrorKind::Auth);
        assert_eq!(
            capture
                .finalized()
                .expect("service attempt is terminal")
                .outcome,
            crate::LlmAttemptOutcome::AuthError
        );
    }

    #[test]
    fn codex_continuation_route_tracks_pinned_account_without_tracking_tokens() {
        fn service(path: std::path::PathBuf, account: &str, token_marker: &str) -> LlmServiceImpl {
            let jwt = format!(
                "e30.{}.sig",
                base64::Engine::encode(
                    &base64::engine::general_purpose::URL_SAFE_NO_PAD,
                    format!(r#"{{"exp":9999999999,"marker":"{token_marker}"}}"#)
                )
            );
            std::fs::write(
                &path,
                format!(
                    r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{jwt}","refresh_token":"refresh-{token_marker}","account_id":"{account}"}}}}"#
                ),
            )
            .unwrap();
            let (credential, account_id) = crate::CodexCredential::load(path).unwrap();
            let bound = Arc::new(
                AccountBoundCodexCredential::new(credential, account_id.unwrap()).unwrap(),
            );
            let spec = all_models()
                .into_iter()
                .find(|spec| spec.id == "gpt-6.2-astra")
                .unwrap();
            let auth = LlmAuth::new(
                Arc::clone(&bound) as Arc<dyn CredentialSource>,
                AuthStyle::PlainBearer,
            );
            LlmServiceImpl::new_with_codex_backend(spec, auth, Vec::new(), bound)
        }
        let dir = tempfile::tempdir().unwrap();
        let first = service(dir.path().join("first.json"), "account-a", "first-secret");
        let refreshed = service(dir.path().join("refreshed.json"), "account-a", "new-secret");
        let switched = service(
            dir.path().join("switched.json"),
            "account-b",
            "other-secret",
        );
        assert_eq!(
            first.continuation_route_key(),
            refreshed.continuation_route_key()
        );
        assert_ne!(
            first.continuation_route_key(),
            switched.continuation_route_key()
        );
        assert!(first.continuation_route_key().contains("account-a"));
        assert!(!first.continuation_route_key().contains("first-secret"));
        assert!(!refreshed.continuation_route_key().contains("new-secret"));
    }

    #[test]
    fn codex_bound_account_header_replaces_custom_override() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
        let payload = URL_SAFE_NO_PAD.encode(br#"{"exp":4102444800}"#);
        let jwt = format!("{header}.{payload}.");
        std::fs::write(
            &path,
            format!(
                r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{jwt}","refresh_token":"r","account_id":"catalog-account"}}}}"#
            ),
        )
        .unwrap();
        let (credential, account_id) = crate::CodexCredential::load(path).unwrap();
        let bound =
            Arc::new(AccountBoundCodexCredential::new(credential, account_id.unwrap()).unwrap());
        let mut spec = all_models()
            .into_iter()
            .find(|spec| spec.id == "gpt-6.2-astra")
            .unwrap();
        spec.default_request_name = "gpt-6.2-astra".into();
        let auth = LlmAuth::new(
            Arc::clone(&bound) as Arc<dyn CredentialSource>,
            AuthStyle::PlainBearer,
        );
        let mut service = LlmServiceImpl::new_with_codex_backend(spec, auth, Vec::new(), bound);
        service.custom_headers = vec![(
            "ChatGPT-Account-ID".to_string(),
            "custom-account".to_string(),
        )];

        let headers = service.headers_for_provider();
        assert!(!headers.iter().any(|(_, value)| value == "custom-account"));
        assert!(!headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("provider")));
        assert!(service.continuation_route_key().contains(":gpt-6.2-astra:"));
        assert_eq!(
            service.attempt_transport(true),
            crate::LlmTransport::Websocket
        );
        assert!(headers.iter().any(|(name, value)| name
            .eq_ignore_ascii_case("chatgpt-account-id")
            && value == "catalog-account"));
    }

    #[test]
    fn astra_codex_continuation_reserves_responses_lite_prefix() {
        let mut spec = all_models()
            .into_iter()
            .find(|spec| spec.id == "gpt-6.2-astra")
            .expect("Astra spec");
        spec.default_request_name = "gpt-6.2-astra".into();
        let auth = LlmAuth::new(Arc::new(StaticCredential::new("k")), AuthStyle::PlainBearer);
        let service = LlmServiceImpl {
            request_name: spec.default_request_name.clone(),
            spec,
            auth,
            anthropic_base_url: None,
            openai_responses_base_url: Some(crate::CODEX_BACKEND_URL.to_string()),
            openai_chat_completions_base_url: None,
            custom_headers: Vec::new(),
            request_tags: BTreeMap::new(),
            use_codex_backend: true,
            codex_credential: None,
            codex_ws_sessions: Arc::new(Mutex::new(openai::CodexWsSessions::default())),
            attempt_deadline: LlmAttemptDeadline::default(),
            stream_read_timeout: crate::sse::DEFAULT_SSE_STREAM_READ_TIMEOUT,
            route_key_access: None,
            connectivity_checker: None,
        };

        assert_eq!(
            service.continuation_request_limits(),
            crate::ContinuationRequestLimits::codex_responses_lite()
        );
    }

    #[test]
    fn gpt6_codex_models_use_websocket_and_responses_lite_limits() {
        for model in ["gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna"] {
            let spec = all_models()
                .into_iter()
                .find(|spec| spec.id == model)
                .unwrap();
            let auth = LlmAuth::new(Arc::new(StaticCredential::new("k")), AuthStyle::PlainBearer);
            let service = LlmServiceImpl {
                request_name: spec.default_request_name.clone(),
                spec,
                auth,
                anthropic_base_url: None,
                openai_responses_base_url: Some(crate::CODEX_BACKEND_URL.to_string()),
                openai_chat_completions_base_url: None,
                custom_headers: Vec::new(),
                request_tags: BTreeMap::new(),
                use_codex_backend: true,
                codex_credential: None,
                codex_ws_sessions: Arc::new(Mutex::new(openai::CodexWsSessions::default())),
                attempt_deadline: LlmAttemptDeadline::default(),
                stream_read_timeout: crate::sse::DEFAULT_SSE_STREAM_READ_TIMEOUT,
                route_key_access: None,
                connectivity_checker: None,
            };
            assert_eq!(
                service.attempt_transport(true),
                crate::LlmTransport::Websocket
            );
            assert_eq!(
                service.continuation_request_limits(),
                crate::ContinuationRequestLimits::codex_responses_lite()
            );
        }
    }

    fn chat_gateway_service_with_api_name(api_name: &str) -> LlmServiceImpl {
        let mut spec = all_models()
            .into_iter()
            .find(|s| s.id == "gpt-6.2-sol")
            .expect("gpt-6.2-sol must be in the model registry");
        spec.backend = crate::ModelBackend::OpenAIChatCompletions;
        spec.default_request_name = api_name.into();
        let auth = LlmAuth::new(Arc::new(StaticCredential::new("k")), AuthStyle::PlainBearer);
        LlmServiceImpl::new(
            spec,
            auth,
            None,
            None,
            Some("https://gateway.example/v1/chat/completions".to_string()),
            vec![
                ("tenant-id".to_string(), "example".to_string()),
                ("source".to_string(), "test-source".to_string()),
            ],
            BTreeMap::new(),
        )
    }

    #[tokio::test]
    async fn mapped_claude_and_gpt_requests_use_alias_without_implicit_provider_header() {
        use axum::{
            extract::State,
            http::{HeaderMap, StatusCode},
            routing::post,
            Json, Router,
        };
        async fn capture(
            State(tx): State<
                tokio::sync::mpsc::UnboundedSender<(serde_json::Value, Option<String>)>,
            >,
            headers: HeaderMap,
            Json(body): Json<serde_json::Value>,
        ) -> (StatusCode, &'static str) {
            tx.send((
                body,
                headers
                    .get("provider")
                    .map(|v| v.to_str().unwrap().to_owned()),
            ))
            .unwrap();
            (StatusCode::BAD_REQUEST, "{}")
        }
        let (tx, mut rx) =
            tokio::sync::mpsc::unbounded_channel::<(serde_json::Value, Option<String>)>();
        let app = Router::new()
            .route("/messages", post(capture))
            .route("/responses", post(capture))
            .with_state(tx);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for (id, path, alias) in [
            (
                "claude-sonnet-5-5",
                "messages",
                "anthropic/claude-sonnet-5-5",
            ),
            ("gpt-6.2-sol", "responses", "gateway/gpt-sol"),
        ] {
            let spec = all_models().into_iter().find(|s| s.id == id).unwrap();
            let before = spec.effort_capabilities.clone();
            let service = LlmServiceImpl::new(
                spec,
                LlmAuth::new(Arc::new(StaticCredential::new("key")), AuthStyle::ApiKey),
                (path == "messages").then(|| format!("{base}/messages")),
                (path == "responses").then(|| format!("{base}/responses")),
                None,
                vec![],
                BTreeMap::new(),
            )
            .with_request_name(alias.into());
            assert_eq!(service.spec.effort_capabilities, before);
            assert!(service.complete(&request_with_capture().0).await.is_err());
            let (body, provider) = rx.try_recv().expect("request captured before HTTP reply");
            assert_eq!(body["model"], alias);
            assert_eq!(provider, None);
        }
        server.abort();
    }

    #[tokio::test]
    async fn codex_stream_401_forces_refresh_before_the_next_request() {
        use axum::{http::StatusCode, routing::post, Router};
        let dir = tempfile::tempdir().unwrap();
        let auth_path = dir.path().join("codex-auth.json");
        let expires = phoenix_time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let claims = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{expires}}}"#));
        std::fs::write(
            &auth_path,
            serde_json::json!({
                "auth_mode": "chatgpt",
                "tokens": {"access_token": format!("jwt.{claims}.sig"), "account_id": "test-account"}
            }).to_string(),
        ).unwrap();
        let (source, account_id) = crate::CodexCredential::load(auth_path).unwrap();
        let bound =
            Arc::new(AccountBoundCodexCredential::new(source, account_id.unwrap()).unwrap());
        let spec = all_models()
            .into_iter()
            .find(|spec| spec.id == "gpt-6.2-sol")
            .unwrap();
        let auth = LlmAuth::new(bound.clone(), AuthStyle::PlainBearer);
        let mut service = LlmServiceImpl::new_with_codex_backend(spec, auth, vec![], bound);

        let (tx, mut calls) = mpsc::unbounded_channel();
        let access_denied = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let provider_access_denied = Arc::clone(&access_denied);
        let app = Router::new().route(
            "/responses",
            post(move || {
                let access_denied =
                    provider_access_denied.load(std::sync::atomic::Ordering::SeqCst);
                async move {
                    tx.send(()).unwrap();
                    if access_denied {
                        return (
                            StatusCode::TOO_MANY_REQUESTS,
                            r#"{"error":{"type":"usage_not_included"}}"#,
                        );
                    }
                    (
                        StatusCode::UNAUTHORIZED,
                        r#"{"error":{"message":"Your authentication token has expired."}}"#,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        service.openai_responses_base_url = Some(format!(
            "http://{}/responses",
            listener.local_addr().unwrap()
        ));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (chunks, _rx) = mpsc::channel(1);
        let denial = service
            .complete(&request_with_capture().0)
            .await
            .unwrap_err();
        assert!(denial.message.contains("Upgrade required"));
        calls
            .try_recv()
            .expect("provider received the denied request");
        assert!(calls.try_recv().is_err());
        let denial = service
            .complete_streaming(&request_with_capture().0, &chunks)
            .await
            .unwrap_err();
        assert!(denial.message.contains("Upgrade required"));
        calls
            .try_recv()
            .expect("provider received the denied stream");

        access_denied.store(false, std::sync::atomic::Ordering::SeqCst);
        let error = service
            .complete_streaming(&request_with_capture().0, &chunks)
            .await
            .unwrap_err();
        assert_eq!(error.kind, crate::LlmErrorKind::Auth);
        assert!(error.message.contains("authentication token has expired"));
        calls
            .try_recv()
            .expect("the provider received the stream request");

        let error = service
            .complete_streaming(&request_with_capture().0, &chunks)
            .await
            .unwrap_err();
        assert_eq!(error.kind, crate::LlmErrorKind::Auth);
        assert!(error.message.contains("sign in with Codex from Phoenix"));
        assert!(calls.try_recv().is_err());
        server.abort();
    }

    /// Anthropic-shaped endpoint that rejects every request with 401 and
    /// records the `x-api-key` each request carried.
    async fn rejecting_anthropic_endpoint() -> (
        String,
        Arc<std::sync::Mutex<Vec<String>>>,
        tokio::task::JoinHandle<()>,
    ) {
        use axum::{http::HeaderMap, http::StatusCode, routing::post, Router};
        let keys = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&keys);
        let app = Router::new().route(
            "/messages",
            post(move |headers: HeaderMap| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().push(
                        headers
                            .get("x-api-key")
                            .map(|v| v.to_str().unwrap().to_owned())
                            .unwrap_or_default(),
                    );
                    (
                        StatusCode::UNAUTHORIZED,
                        r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/messages", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, keys, server)
    }

    fn anthropic_service(source: Arc<dyn CredentialSource>, url: &str) -> LlmServiceImpl {
        let spec = all_models()
            .into_iter()
            .find(|s| s.id == "claude-sonnet-5-5")
            .expect("claude-sonnet-5-5 must be in the model registry");
        LlmServiceImpl::new(
            spec,
            LlmAuth::new(source, AuthStyle::ApiKey),
            Some(url.to_string()),
            None,
            None,
            vec![],
            BTreeMap::new(),
        )
    }

    /// A credential helper that prints `tok-N` for its Nth run, already holding `tok-1`.
    async fn primed_counting_helper(dir: &std::path::Path) -> Arc<crate::CredentialHelper> {
        let counter = dir.join("runs");
        let helper = crate::CredentialHelper::new(
            format!(
                "n=$(cat '{0}' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{0}'; printf 'tok-%s\\n' $n",
                counter.display()
            ),
            std::time::Duration::from_hours(1),
        );
        assert_eq!(helper.get().await, None);
        helper.wait_for_settlement().await;
        assert_eq!(helper.get().await.as_deref(), Some("tok-1"));
        helper
    }

    #[tokio::test]
    async fn helper_stream_401_awaits_refresh_then_refreshed_rejection_is_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let helper = primed_counting_helper(dir.path()).await;
        let (url, keys, server) = rejecting_anthropic_endpoint().await;
        let service = anthropic_service(Arc::clone(&helper) as Arc<dyn CredentialSource>, &url);
        let (chunk_tx, mut chunk_rx) = mpsc::channel(8);

        let error = service
            .complete_streaming(&request_with_capture().0, &chunk_tx)
            .await
            .unwrap_err();
        assert_eq!(error.kind, crate::LlmErrorKind::Auth);
        assert!(error.recovery_in_progress);
        assert!(
            error.message.starts_with(AWAITING_REFRESH_MESSAGE)
                && error.message.contains("Authentication failed"),
            "{}",
            error.message
        );
        assert_eq!(
            *keys.lock().unwrap(),
            vec!["tok-1"],
            "no inline stream retry"
        );
        assert!(chunk_rx.try_recv().is_err(), "nothing may reach chunk_tx");

        helper.wait_for_settlement().await;
        assert_eq!(helper.get().await.as_deref(), Some("tok-2"));

        let error = service
            .complete_streaming(&request_with_capture().0, &chunk_tx)
            .await
            .unwrap_err();
        assert_eq!(error.kind, crate::LlmErrorKind::Auth);
        assert!(!error.recovery_in_progress);
        assert!(
            error
                .message
                .starts_with("The credential helper's refreshed credential was also rejected"),
            "message was {:?}",
            error.message
        );
        assert!(error.message.contains("invalid x-api-key"));
        assert_eq!(*keys.lock().unwrap(), vec!["tok-1", "tok-2"]);
        assert_eq!(
            helper.credential_status().await,
            crate::CredentialStatus::Failed
        );
        assert!(chunk_rx.try_recv().is_err());
        server.abort();
    }

    #[tokio::test]
    async fn helper_complete_401_awaits_refresh_without_resending() {
        let dir = tempfile::tempdir().unwrap();
        let helper = primed_counting_helper(dir.path()).await;
        let (url, keys, server) = rejecting_anthropic_endpoint().await;
        let service = anthropic_service(Arc::clone(&helper) as Arc<dyn CredentialSource>, &url);

        let error = service
            .complete(&request_with_capture().0)
            .await
            .unwrap_err();
        assert!(error.recovery_in_progress);
        assert!(
            error.message.starts_with(AWAITING_REFRESH_MESSAGE)
                && error.message.contains("Authentication failed"),
            "{}",
            error.message
        );
        assert_eq!(*keys.lock().unwrap(), vec!["tok-1"]);
        helper.wait_for_settlement().await;
        assert_eq!(helper.get().await.as_deref(), Some("tok-2"));
        server.abort();
    }

    #[tokio::test]
    async fn static_key_401_is_returned_unchanged() {
        let (url, keys, server) = rejecting_anthropic_endpoint().await;
        let service = anthropic_service(Arc::new(StaticCredential::new("static")), &url);
        let (chunk_tx, _chunk_rx) = mpsc::channel(8);

        let streamed = service
            .complete_streaming(&request_with_capture().0, &chunk_tx)
            .await
            .unwrap_err();
        let completed = service
            .complete(&request_with_capture().0)
            .await
            .unwrap_err();
        for error in [streamed, completed] {
            assert_eq!(error.kind, crate::LlmErrorKind::Auth);
            assert!(!error.recovery_in_progress);
            assert!(error.message.starts_with("Authentication failed"));
        }
        assert_eq!(*keys.lock().unwrap(), vec!["static", "static"]);
        server.abort();
    }

    #[test]
    fn request_name_prefix_does_not_inject_provider_header() {
        let svc = chat_gateway_service_with_api_name("gateway-provider/example-org/Code-Model");
        let headers = svc.headers_for_provider();
        assert_eq!(
            headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("provider"))
                .map(|(_, value)| value.as_str()),
            None
        );
    }

    #[test]
    fn explicit_provider_header_still_wins() {
        let mut svc = chat_gateway_service_with_api_name("gateway-provider/example-org/Code-Model");
        svc.custom_headers
            .push(("provider".to_string(), "custom".to_string()));
        let headers = svc.headers_for_provider();
        assert_eq!(
            headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("provider"))
                .map(|(_, value)| value.as_str()),
            Some("custom")
        );
    }

    #[test]
    fn openai_format_base_urls_are_isolated() {
        let mut responses_spec = all_models()
            .into_iter()
            .find(|s| s.id == "gpt-6.2-sol")
            .expect("gpt-6.2-sol must be in the model registry");
        responses_spec.backend = crate::ModelBackend::OpenAIResponses;
        let mut chat_spec = responses_spec.clone();
        chat_spec.backend = crate::ModelBackend::OpenAIChatCompletions;
        let auth = LlmAuth::new(Arc::new(StaticCredential::new("k")), AuthStyle::PlainBearer);

        let responses = LlmServiceImpl::new(
            responses_spec,
            auth.clone(),
            None,
            Some("https://gateway.example/v1/responses".to_string()),
            Some("https://gateway.example/v1/chat/completions".to_string()),
            vec![],
            one_tag(),
        );
        let chat = LlmServiceImpl::new(
            chat_spec,
            auth,
            None,
            Some("https://gateway.example/v1/responses".to_string()),
            Some("https://gateway.example/v1/chat/completions".to_string()),
            vec![],
            one_tag(),
        );

        assert_eq!(
            responses.openai_responses_base_url.as_deref(),
            Some("https://gateway.example/v1/responses")
        );
        assert_eq!(
            chat.openai_chat_completions_base_url.as_deref(),
            Some("https://gateway.example/v1/chat/completions")
        );
        assert_eq!(
            responses
                .effective_request_tags(responses.openai_responses_base_url.as_deref())
                .len(),
            1
        );
        assert_eq!(
            chat.effective_request_tags(chat.openai_chat_completions_base_url.as_deref())
                .len(),
            1
        );
    }

    #[test]
    fn tags_attached_for_anthropic_base_url_only_path() {
        // Helper + ANTHROPIC_BASE_URL means a proxy is in front; tags must reach it.
        let svc = make_service(
            Some("https://proxy.example/anthropic/v1/messages"),
            None,
            one_tag(),
        );
        assert_eq!(
            svc.effective_request_tags(svc.anthropic_base_url.as_deref())
                .len(),
            1
        );
    }

    #[test]
    fn tags_dropped_for_direct_provider_call() {
        // No base_url override -> direct to api.anthropic.com,
        // which 400s on unknown body fields. Drop the tags.
        let svc = make_service(None, None, one_tag());
        assert!(svc.effective_request_tags(None).is_empty());
    }

    #[test]
    fn tags_isolated_per_api_format() {
        // Anthropic via proxy, OpenAI direct: an OpenAI call must not
        // pick up tags just because anthropic_base_url is set.
        let svc = make_service(
            Some("https://proxy.example/anthropic/v1/messages"),
            None,
            one_tag(),
        );
        assert!(
            svc.effective_request_tags(svc.openai_responses_base_url.as_deref())
                .is_empty(),
            "OpenAI call must not inherit Anthropic's base-URL gate"
        );
    }

    async fn closed_local_url() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        format!("http://127.0.0.1:{port}")
    }

    fn command_checker(command: &str) -> Arc<crate::connectivity::ConnectivityChecker> {
        let probe = crate::access::parse_probe_for_test(&format!(
            "kind = \"command\"\ncommand = \"{command}\"\nmessage = \"Connect the VPN.\"\n"
        ))
        .unwrap();
        Arc::new(crate::connectivity::ConnectivityChecker::new(
            crate::AccessPlanName::parse("gateway").unwrap(),
            probe,
        ))
    }

    async fn network_failure_kinds(
        checker: Option<Arc<crate::connectivity::ConnectivityChecker>>,
    ) -> [LlmError; 2] {
        let url = closed_local_url().await;
        let mut service = make_service(Some(&url), None, BTreeMap::new());
        if let Some(checker) = checker {
            service = service.with_connectivity_checker(checker);
        }
        let (request, _) = request_with_capture();
        let complete = service.complete(&request).await.expect_err("closed port");
        let (request, _) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(8);
        let streaming = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect_err("closed port");
        [complete, streaming]
    }

    #[tokio::test]
    async fn network_error_on_unreachable_plan_becomes_connectivity_unavailable() {
        for error in network_failure_kinds(Some(command_checker("exit 1"))).await {
            assert_eq!(error.kind, crate::LlmErrorKind::ConnectivityUnavailable);
            assert!(
                error
                    .message
                    .starts_with("Connect the VPN.\n\nConnectivity check: "),
                "{}",
                error.message
            );
        }
    }

    #[tokio::test]
    async fn network_error_on_reachable_plan_stays_network() {
        for error in network_failure_kinds(Some(command_checker("exit 0"))).await {
            assert_eq!(
                error.kind,
                crate::LlmErrorKind::Network,
                "{}",
                error.message
            );
        }
    }

    #[tokio::test]
    async fn network_error_without_checker_stays_network() {
        for error in network_failure_kinds(None).await {
            assert_eq!(
                error.kind,
                crate::LlmErrorKind::Network,
                "{}",
                error.message
            );
        }
    }

    async fn spawn_scripted_sse_server(
        chunks: Vec<(std::time::Duration, &'static str)>,
        hold_open: bool,
    ) -> (
        String,
        Option<tokio::sync::oneshot::Sender<()>>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (hold_tx, hold_rx) = if hold_open {
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let handle = tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut req_buf = [0u8; 4096];
            let _ = socket.read(&mut req_buf).await;
            let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
            if socket.write_all(headers.as_bytes()).await.is_err() {
                return;
            }
            for (delay, payload) in chunks {
                if !delay.is_zero() {
                    // test-timing-allow: paces chunks on mock HTTP SSE socket to exercise per-chunk read_timeout vs LlmAttemptDeadline
                    phoenix_time::timer::sleep(delay).await;
                }
                if socket.write_all(payload.as_bytes()).await.is_err() {
                    return;
                }
                let _ = socket.flush().await;
            }
            if let Some(rx) = hold_rx {
                let _ = rx.await;
            }
        });
        (format!("http://{addr}/stream"), hold_tx, handle)
    }

    #[tokio::test]
    async fn anthropic_sse_stream_read_timeout_fails_promptly_on_mid_stream_stall() {
        let first_delta = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-5-5\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
        );
        let (url, hold_tx, server) =
            spawn_scripted_sse_server(vec![(std::time::Duration::ZERO, first_delta)], true).await;

        let service = make_service(Some(&url), None, BTreeMap::new())
            .with_stream_read_timeout(std::time::Duration::from_millis(150));
        let (request, _) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(8);
        let err = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect_err("mid-stream stall must time out");
        drop(hold_tx);
        let _ = server.await;

        assert_eq!(err.kind, crate::LlmErrorKind::Network);
        assert!(
            err.message.to_lowercase().contains("timeout"),
            "expected stream read timeout error, got: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn anthropic_sse_stream_read_timeout_resets_per_chunk_for_steady_stream() {
        let start = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m2\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-5-5\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        );
        let delta = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"a\"}}\n\n";
        let end = concat!(
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":5}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        // 5 chunks spaced 80ms apart = 400ms total > 200ms per-chunk read timeout -> must SUCCEED
        let (url, _hold_tx, server) = spawn_scripted_sse_server(
            vec![
                (std::time::Duration::ZERO, start),
                (std::time::Duration::from_millis(80), delta),
                (std::time::Duration::from_millis(80), delta),
                (std::time::Duration::from_millis(80), delta),
                (std::time::Duration::from_millis(80), delta),
                (std::time::Duration::from_millis(80), end),
            ],
            false,
        )
        .await;

        let service = make_service(Some(&url), None, BTreeMap::new())
            .with_stream_read_timeout(std::time::Duration::from_millis(200));
        let (request, _) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(16);
        let resp = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect("steady chunked stream must reset read timeout per chunk");
        let _ = server.await;
        assert!(resp.end_turn);
    }

    #[tokio::test]
    async fn sse_stream_read_timeout_never_renews_attempt_deadline() {
        let start = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"m3\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-5-5\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
        );
        let ping = "event: ping\ndata: {\"type\":\"ping\"}\n\n";
        // Pings arrive every 40ms (< 200ms read timeout), so read timeout never fires,
        // but LlmAttemptDeadline (180ms) MUST still expire and classify as TimedOut (REQ-LLM-011).
        let mut chunks = vec![(std::time::Duration::ZERO, start)];
        for _ in 0..20 {
            chunks.push((std::time::Duration::from_millis(40), ping));
        }
        let (url, hold_tx, server) = spawn_scripted_sse_server(chunks, true).await;

        let service = make_service(Some(&url), None, BTreeMap::new())
            .with_attempt_deadline(LlmAttemptDeadline::new(std::time::Duration::from_millis(
                180,
            )))
            .with_stream_read_timeout(std::time::Duration::from_millis(200));
        let (request, _) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(16);
        let err = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect_err("absolute attempt deadline must still expire despite keepalive pings");
        drop(hold_tx);
        server.abort();
        assert_eq!(err.kind, crate::LlmErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn openai_responses_sse_stream_read_timeout_fails_promptly_on_mid_stream_stall() {
        let first_chunk = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n";
        let (url, hold_tx, server) =
            spawn_scripted_sse_server(vec![(std::time::Duration::ZERO, first_chunk)], true).await;

        let spec = crate::models::all_models()
            .into_iter()
            .find(|m| m.backend == crate::models::ModelBackend::OpenAIResponses)
            .expect("OpenAIResponses model");
        let auth = LlmAuth::new(
            Arc::new(crate::registry::StaticCredential::new("test-key")),
            crate::AuthStyle::PlainBearer,
        );
        let service =
            LlmServiceImpl::new(spec, auth, None, Some(url), None, vec![], BTreeMap::new())
                .with_stream_read_timeout(std::time::Duration::from_millis(150));
        let (request, _) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(8);
        let err = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect_err("OpenAI Responses mid-stream stall must time out");
        drop(hold_tx);
        let _ = server.await;

        assert_eq!(err.kind, crate::LlmErrorKind::Network);
        assert!(
            err.message.to_lowercase().contains("timeout"),
            "expected stream read timeout error, got: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn openai_chat_completions_sse_stream_read_timeout_fails_promptly_on_mid_stream_stall() {
        let first_chunk = "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"}}]}\n\n";
        let (url, hold_tx, server) =
            spawn_scripted_sse_server(vec![(std::time::Duration::ZERO, first_chunk)], true).await;

        let spec = crate::models::all_models()
            .into_iter()
            .find(|m| m.backend == crate::models::ModelBackend::OpenAIChatCompletions)
            .expect("OpenAIChatCompletions model");
        let auth = LlmAuth::new(
            Arc::new(crate::registry::StaticCredential::new("test-key")),
            crate::AuthStyle::PlainBearer,
        );
        let service =
            LlmServiceImpl::new(spec, auth, None, None, Some(url), vec![], BTreeMap::new())
                .with_stream_read_timeout(std::time::Duration::from_millis(150));
        let (request, _) = request_with_capture();
        let (chunk_tx, _chunk_rx) = mpsc::channel(8);
        let err = service
            .complete_streaming(&request, &chunk_tx)
            .await
            .expect_err("OpenAI Chat Completions mid-stream stall must time out");
        drop(hold_tx);
        let _ = server.await;

        assert_eq!(err.kind, crate::LlmErrorKind::Network);
        assert!(
            err.message.to_lowercase().contains("timeout"),
            "expected stream read timeout error, got: {}",
            err.message
        );
    }
}
