//! MCP (Model Context Protocol) client engine.
//!
//! The JSON-RPC 2.0 protocol layer (`initialize`, paginated `tools/list`,
//! `tools/call`, notification handling) lives on `McpServer` and is
//! transport-agnostic; how a request's bytes leave and a response's bytes
//! arrive is behind the `McpTransport` trait. `StdioTransport` reaches a
//! server spawned as a child subprocess; `HttpTransport` reaches a remote
//! server over the Streamable HTTP transport. Discovered tools are surfaced
//! to callers as [`McpToolDef`] metadata and invoked via
//! [`McpClientManager::call_tool`]; the thin `Tool`-trait wrapper that exposes
//! them as Phoenix tools lives in the `phoenix-tools` crate. Spec: `specs/mcp/`.

pub mod broker;
mod broker_renewal;
pub use broker_renewal::{BrokerGrantPin, BrokerRenewalBinding, BrokerRenewalError};
mod gmail_desktop;
pub mod http;
pub mod oauth;
mod reauthorize;
pub mod stdio;
pub use reauthorize::{
    ReadyReauthorizationResult, ReadyReauthorizationStart, ReadyReauthorizationStartError,
};
mod supervisor;

pub use http::HttpTransport;
pub use stdio::StdioTransport;

use async_trait::async_trait;
use oauth::{
    GmailDesktopBinding, LoopbackRegistration, McpOAuthRefreshTarget, NativeOAuthGrantCandidate,
    OAuthRegistrationRecord, OAuthStore, OAuthTokenRecord, OAuthTokenWrite,
};
pub use oauth::{McpOAuthGrantId, OAuthCallbackError, StandardTokenError, TokenHttpClass};
use phoenix_core::domain::mcp_consent::{ConsentRequestV1, ConsentSource, EffectiveScopeV1};
use phoenix_core::mcp_oauth_grant::{RemovableGmailDesktopGrant, RemovableGmailDesktopGrantKind};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use supervisor::{
    CallOutcome, CallRecovery, DispatchEpoch, OAuthRetryPlan, RecoveryClaim, RecoveryPermit,
    SupervisorHandle, SupervisorState,
};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

/// One OAuth access token paired with the saved grant that issued it. Keeping
/// these in one value prevents a refreshed/replaced bearer from being mistaken
/// for the grant previously admitted by the actor.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthBearer {
    access_token: String,
    grant_id: McpOAuthGrantId,
    expires_at: Option<i64>,
    rejected: bool,
    suspended: bool,
    generation: u64,
    desktop: Option<Arc<GmailDesktopDispatch>>,
}

impl OAuthBearer {
    fn new(access_token: String, grant_id: McpOAuthGrantId) -> Self {
        Self {
            access_token,
            grant_id,
            expires_at: None,
            rejected: false,
            suspended: false,
            generation: 0,
            desktop: None,
        }
    }

    fn is_unexpired(&self) -> bool {
        self.expires_at
            .is_some_and(|expiry| expiry > oauth::now_unix())
    }

    fn expiring(access_token: String, grant_id: McpOAuthGrantId, expires_at: i64) -> Self {
        Self {
            expires_at: Some(expires_at),
            ..Self::new(access_token, grant_id)
        }
    }

    fn can_dispatch(&self) -> bool {
        self.desktop
            .as_deref()
            .is_none_or(GmailDesktopDispatch::is_current)
    }

    #[cfg(test)]
    fn for_test(access_token: &str) -> Self {
        Self::new(access_token.into(), McpOAuthGrantId::generate())
    }
}

#[derive(Debug)]
struct NativeEligibilityStoreUnavailable;

type VerifyNativeDispatch = dyn Fn() -> futures::future::BoxFuture<'static, Result<bool, NativeEligibilityStoreUnavailable>>
    + Send
    + Sync;

/// A live authorization check for one pinned native OAuth connection.
#[derive(Clone)]
pub struct NativeDispatchGuard {
    grant: McpOAuthGrantId,
    verify: Arc<VerifyNativeDispatch>,
}

impl NativeDispatchGuard {
    fn grant_id(&self) -> McpOAuthGrantId {
        self.grant
    }

    async fn is_current(&self) -> bool {
        self.check_current().await.unwrap_or(false)
    }

    async fn check_current(&self) -> Result<bool, NativeEligibilityStoreUnavailable> {
        (self.verify)().await
    }
}

/// The OAuth bearer and its originating grant are shared atomically between
/// the manager and transports. `None` until a token exists.
pub type SharedBearer = Arc<std::sync::RwLock<Option<OAuthBearer>>>;

/// Timeout for a single MCP tool call request-response round trip.
const DEFAULT_TOOL_CALL_TIMEOUT: Duration = Duration::from_mins(5);

/// Longer timeout for initialize + tools/list during server connection.
/// Five minutes gives OAuth flows (mcp-remote prompts, browser redirect) time to complete.
const CONNECT_TIMEOUT: Duration = Duration::from_mins(5);

/// Upper bound for a reload request waiting for a changed server to reconnect.
const RELOAD_RESTART_TIMEOUT: Duration = Duration::from_mins(1);

enum ConnectionPhase {
    Mutating(tokio::sync::OwnedMutexGuard<()>),
    Handshaking,
}

enum ConnectionIo<T> {
    Current(T),
    Superseded(T),
}

struct ConnectionFence {
    gate: Arc<tokio::sync::Mutex<()>>,
    owner: Option<(SupervisorHandle, u64)>,
    phase: ConnectionPhase,
}

impl ConnectionFence {
    async fn new(
        gate: Arc<tokio::sync::Mutex<()>>,
        owner: Option<(SupervisorHandle, u64)>,
    ) -> Self {
        let guard = Arc::clone(&gate).lock_owned().await;
        Self {
            gate,
            owner,
            phase: ConnectionPhase::Mutating(guard),
        }
    }

    fn is_current(&self) -> bool {
        self.owner
            .as_ref()
            .is_none_or(|(handle, epoch)| handle.snapshot().epoch == *epoch)
    }

    async fn network<T>(
        &mut self,
        future: impl std::future::Future<Output = T>,
    ) -> ConnectionIo<T> {
        let ConnectionPhase::Mutating(guard) =
            std::mem::replace(&mut self.phase, ConnectionPhase::Handshaking)
        else {
            unreachable!("connection I/O cannot overlap")
        };
        drop(guard);
        let result = future.await;
        self.phase = ConnectionPhase::Mutating(Arc::clone(&self.gate).lock_owned().await);
        if self.is_current() {
            ConnectionIo::Current(result)
        } else {
            ConnectionIo::Superseded(result)
        }
    }
}

fn initialize_params(protocol_version: &str, capabilities: Value) -> Value {
    Value::Object(serde_json::Map::from_iter([
        ("protocolVersion".into(), Value::from(protocol_version)),
        ("capabilities".into(), capabilities),
        (
            "clientInfo".into(),
            serde_json::json!({"name": "phoenix-ide", "version": env!("CARGO_PKG_VERSION")}),
        ),
    ]))
}

fn initialized_notification() -> Value {
    serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
}

fn list_tools_params(cursor: Option<&str>) -> Value {
    match cursor {
        Some(cursor) => serde_json::json!({"cursor": cursor}),
        None => serde_json::json!({}),
    }
}

fn call_tool_params(name: &str, arguments: Value) -> Value {
    Value::Object(serde_json::Map::from_iter([
        ("name".into(), Value::from(name)),
        ("arguments".into(), arguments),
    ]))
}

/// Timeout for a fire-and-forget JSON-RPC notification; notifications never
/// legitimately take as long as a tool call.
pub(crate) const NOTIFY_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Transport boundary
// ---------------------------------------------------------------------------

/// A transport-classified failure. The lifecycle dispatches on the variant
/// (crash detection today; session and authorization recovery for HTTP), so
/// the transport classifies each failure once and callers never string-match
/// to recover it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// HTTP 401; carries the `WWW-Authenticate` challenge when present.
    Unauthorized { www_authenticate: Option<String> },
    /// HTTP 403 `insufficient_scope`; carries the challenge when present.
    InsufficientScope { www_authenticate: Option<String> },
    /// HTTP 404 on a session-bearing request: the server-side session is gone.
    SessionExpired,
    RetryableHttp {
        status: u16,
        retry_after: Option<Duration>,
    },
    /// The connection itself is gone (pipe closed, process exited, reset).
    /// For stdio this is the crash-like class that triggers a respawn.
    Disconnected(String),
    /// A server stream could not be stopped cleanly.
    Quiescence(String),
    /// The request deadline elapsed without evidence the connection is dead.
    /// Distinct from `Disconnected`: a live-but-slow stdio server is not
    /// respawned for this.
    Timeout(String),
    /// The server returned a JSON-RPC error result.
    Rpc { code: i64, message: String },
    /// Malformed or unreadable frame.
    Protocol(String),
    /// A local authorization failure before any network dispatch.
    NotDispatched(String),
    /// A guarded request was not sent because its saved eligibility could not be read.
    NativeEligibilityStoreUnavailable,
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized { .. } => write!(f, "unauthorized (HTTP 401)"),
            Self::InsufficientScope { .. } => write!(f, "insufficient scope (HTTP 403)"),
            Self::SessionExpired => write!(f, "session expired"),
            Self::RetryableHttp {
                status,
                retry_after,
            } => {
                write!(f, "HTTP {status} from MCP endpoint")?;
                if let Some(delay) = retry_after {
                    write!(f, "; Retry-After: {}", delay.as_secs())?;
                }
                Ok(())
            }
            Self::Disconnected(detail)
            | Self::Quiescence(detail)
            | Self::Timeout(detail)
            | Self::Protocol(detail)
            | Self::NotDispatched(detail) => {
                write!(f, "{detail}")
            }
            Self::NativeEligibilityStoreUnavailable => {
                write!(
                    f,
                    "Pinned native MCP OAuth eligibility store is unavailable"
                )
            }
            Self::Rpc { code, message } => write!(f, "JSON-RPC error {code}: {message}"),
        }
    }
}

/// Receives server-initiated JSON-RPC messages (requests or notifications)
/// that a transport encounters while waiting for a request's response. The
/// transport frames and forwards them without interpreting them; protocol
/// handling (e.g. `notifications/tools/list_changed`) stays above the
/// transport boundary.
pub trait ServerMessageSink: Send + Sync {
    fn on_message(&self, message: Value);

    /// The transport observed its session reset out-of-band -- a session-bearing
    /// GET-stream 404 (REQ-MCP-005, REQ-MCP-006). The stream cannot rebuild the
    /// transport itself; the sink flags stale tools and wakes the serving
    /// connection's recovery owner. Default no-op for sinks with no such state.
    fn on_session_reset(&self) {}

    /// A reset caused by this exact installed OAuth bearer, not a transport failure.
    fn on_oauth_session_reset(&self, _generation: u64) {
        self.on_session_reset();
    }
}

/// How a request's bytes leave and a response's bytes arrive. The JSON-RPC
/// protocol layer (`McpServer`) is identical across transports; impls own
/// framing, request-id correlation, and failure classification.
#[async_trait]
pub trait McpTransport: Send + Sync {
    /// Send one JSON-RPC request and return the correlated `result` value.
    /// Server-initiated messages that arrive before the matching response
    /// are forwarded to `sink`.
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        sink: &dyn ServerMessageSink,
    ) -> Result<Value, TransportError>;

    /// Dispatch only with the bearer for the admitted native OAuth grant.
    /// Send a call using only the credential observed when the actor admitted it.
    async fn request_admitted(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        sink: &dyn ServerMessageSink,
        _credential: Option<&OAuthBearer>,
    ) -> Result<Value, TransportError> {
        self.request(method, params, timeout, sink).await
    }

    async fn request_bound(
        &self,
        _method: &str,
        _params: Value,
        _timeout: Duration,
        _sink: &dyn ServerMessageSink,
        _guard: &NativeDispatchGuard,
    ) -> Result<Value, TransportError> {
        Err(TransportError::NotDispatched(
            "Transport cannot enforce native OAuth authorization".into(),
        ))
    }

    /// Send a JSON-RPC notification (no id, no response expected).
    async fn notify(&self, notification: &Value) -> Result<(), TransportError>;

    /// Send a notification during a pinned native OAuth handshake.
    async fn notify_bound(
        &self,
        _notification: &Value,
        _guard: &NativeDispatchGuard,
    ) -> Result<(), TransportError> {
        Err(TransportError::NotDispatched(
            "Transport cannot enforce native OAuth authorization".into(),
        ))
    }

    /// The protocol revision advertised in the `initialize` request. A
    /// transport property: stdio predates the Streamable HTTP transport,
    /// while HTTP servers negotiate from the revision that introduced it.
    fn requested_protocol_version(&self) -> &'static str;

    /// Whether the underlying connection is still usable
    /// (stdio: the child process is running).
    fn is_alive(&self) -> bool;

    fn requires_reviewed_pin(&self) -> bool {
        false
    }

    /// Mark this transport unsafe for another request after an abandoned
    /// exchange. Stdio uses this to fence already-queued writers before the
    /// manager can acquire exclusive ownership and rebuild the process.
    fn invalidate(&self) {}

    /// Whether abandoning a request makes the connection unsafe to reuse.
    fn requires_reestablish_after_cancel(&self) -> bool {
        false
    }

    /// Remote session identifier, if the transport owns one. Never render or log it.
    fn remote_session_id(&self) -> Option<String> {
        None
    }

    /// Start any stream that requires a published, initialized session.
    fn on_published(&self) {}

    /// Stop local exchanges and background work while retaining remote session ownership.
    async fn quiesce(&self) -> Result<(), TransportError> {
        Ok(())
    }

    /// Tear down the transport and confirm owned resources have exited.
    async fn shutdown(&self) -> Result<(), TransportError>;

    /// Retire a session on behalf of a pinned caller without following redirects.
    async fn shutdown_pinned(&self) -> Result<(), TransportError> {
        self.shutdown().await
    }
}

/// Build a transport for `config`: stdio spawns the child process, HTTP
/// builds the client (the connection itself is exercised by `initialize`).
/// `oauth_bearer` is the server's shared OAuth bearer cell, attached by the
/// HTTP transport to every request unless a static credential supersedes it.
/// `sink` is the protocol-layer handler the HTTP transport drives from its
/// server-initiated GET stream (REQ-MCP-006); stdio has no such stream and
/// ignores it (its notifications ride inline on the per-request sink).
///
/// # Errors
/// Returns a display string when the transport cannot be established.
async fn connect_transport(
    name: &str,
    config: &McpServerConfig,
    pending_oauth_urls: Arc<RwLock<HashMap<String, String>>>,
    oauth_bearer: &SharedBearer,
    sink: Arc<dyn ServerMessageSink>,
    routing: HttpRouting,
) -> Result<Box<dyn McpTransport>, String> {
    match config {
        McpServerConfig::Stdio {
            command, args, env, ..
        } => {
            #[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
            gmail_desktop::reject_non_desktop_fixture_http()?;
            Ok(Box::new(
                StdioTransport::spawn(name, command, args, env, pending_oauth_urls).await?,
            ))
        }
        McpServerConfig::Http {
            url, headers, auth, ..
        } => {
            let transport =
                HttpTransport::connect(name, url, headers, auth, Arc::clone(oauth_bearer), sink)?;
            Ok(Box::new(match routing {
                HttpRouting::Ordinary => transport,
                HttpRouting::Prepare => transport.defer_stream(),
                HttpRouting::Pinned(guard) => transport.with_pinned_handshake(guard, false),
                HttpRouting::GmailManagement(guard) => transport.with_pinned_handshake(guard, true),
            }))
        }
    }
}

enum HttpRouting {
    Ordinary,
    Prepare,
    Pinned(NativeDispatchGuard),
    GmailManagement(NativeDispatchGuard),
}

type ServerMap = HashMap<String, SupervisorHandle>;

#[cfg(test)]
fn server_handle(server: McpServer) -> SupervisorHandle {
    SupervisorHandle::connected(server)
}

/// Extract a string-to-string map from an optional JSON object, dropping
/// non-string values.
fn string_map(value: Option<&Value>) -> HashMap<String, String> {
    value
        .and_then(|v| v.as_object())
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|val| (k.clone(), val.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// McpToolDef
// ---------------------------------------------------------------------------

/// Cached tool metadata from a tools/list response.
#[derive(Debug, Clone)]
pub struct McpToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// The lifecycle state surfaced for a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpConnState {
    Connecting,
    Recovering,
    Ready,
    Unauthorized,
    Failed,
    Dormant,
}

/// Which transport a configured server uses, surfaced for the status panel.
#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    Stdio,
    Http,
}

/// The declared auth scheme of a configured server, surfaced for the panel. A
/// `none` HTTP server still drives OAuth discovery on a 401; the `state` +
/// `pending_oauth_url` convey that, while this reflects the config as written.
#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum McpAuthKind {
    None,
    Static,
    Oauth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "ready_reauthorization_status", rename_all = "snake_case")]
pub enum ReadyReauthorizationStatus {
    NoPendingAttempt,
    Pending {
        ready_reauthorization_attempt_id: uuid::Uuid,
    },
    Unavailable,
}

/// Passive observation of one ordinary tool, not an admission result.
pub enum CachedOrdinaryAccess {
    Selected { saved_grant_matches: bool },
    SharedReviewRequired,
    Unavailable,
}

/// Status of one MCP server (for API responses, REQ-MCP-013, REQ-MCP-018).
/// A failed server is retained here with its error rather than vanishing, so a
/// misconfiguration is distinguishable from a server merely awaiting auth.
#[derive(Debug, Clone, serde::Serialize)]
#[allow(clippy::struct_excessive_bools)] // Independent wire flags.
pub struct McpServerStatus {
    pub name: String,
    pub state: McpConnState,
    pub transport: McpTransportKind,
    pub auth: McpAuthKind,
    pub tool_count: usize,
    pub tools: Vec<String>,
    pub enabled: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub can_reauthorize: bool,
    pub reauthorization_adds_gmail_permissions: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fresh_permissions_predecessor: Option<McpOAuthGrantId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replacement_predecessor: Option<McpOAuthGrantId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_desktop_grant: Option<RemovableGmailDesktopGrant>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reauthorization_login_expired: bool,
    #[serde(flatten)]
    pub ready_reauthorization: ReadyReauthorizationStatus,
    /// Set while the server is waiting for the user to complete an OAuth flow.
    pub pending_oauth_url: Option<String>,
    /// Latest failed attempt or actionable failure; cleared on readiness.
    pub last_error: Option<String>,
    /// Process-local scheduled retry, represented as Unix seconds for diagnostics.
    pub next_retry_at: Option<i64>,
    /// On an `unauthorized` entry, a diagnostic when the OAuth redirect base is
    /// unreachable from another machine, so the authorize link will fail
    /// (REQ-MCP-020).
    pub auth_redirect_warning: Option<String>,
}

// ---------------------------------------------------------------------------
// McpServer
// ---------------------------------------------------------------------------

/// Failure from one MCP request round trip (`tools/call`, `tools/list`),
/// keeping the transport classification intact so recovery paths dispatch on
/// the variant rather than string-matching the message.
#[derive(Debug)]
pub enum McpRequestError {
    /// Local schema validation stopped the request before transport dispatch.
    NotDispatched(String),
    /// Classified by the transport. The detail is unprefixed; format with the
    /// server name via `into_message`.
    Transport(TransportError),
    /// The caller cancelled the request. The serving transport must be
    /// re-established before this server accepts another request because a
    /// stdio response may still arrive on the abandoned stream.
    Cancelled,
    /// An explicit MCP `isError` tool result, preserving provider evidence.
    ToolRejected(String),
    /// Malformed response; the string is the complete display message.
    Other(String),
}

impl McpRequestError {
    fn into_message(self, server_name: &str) -> String {
        match self {
            Self::Transport(e) => format!("MCP server '{server_name}': {e}"),
            Self::Cancelled => format!("MCP server '{server_name}': tool call cancelled"),
            Self::Other(message) | Self::NotDispatched(message) | Self::ToolRejected(message) => {
                message
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpToolCallError {
    Cancelled,
    Failed(String),
}

#[derive(Debug)]
pub enum McpOneShotError {
    /// No tool request was dispatched.
    NotDispatched(String),
    /// The remote tool reported failure. Effects are still application-specific.
    ToolRejected(String),
    /// Dispatch may have occurred; another attempt could duplicate a write.
    Uncertain(String),
}

impl McpOneShotError {
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::NotDispatched(message)
            | Self::Uncertain(message)
            | Self::ToolRejected(message) => message,
        }
    }
}

impl From<String> for McpToolCallError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// Failure establishing a connection (transport build or handshake). The 401
/// classification survives to the connect path, which dispatches on it:
/// `StaticAuthRejected` for config credentials, the OAuth entry point
/// otherwise (REQ-MCP-008, REQ-MCP-009).
enum HandshakeFailure {
    /// The handshake was rejected with HTTP 401; carries the
    /// `WWW-Authenticate` challenge when present.
    Unauthorized {
        www_authenticate: Option<String>,
        message: String,
    },
    Other(String),
    Temporary {
        message: String,
        retry_after: Option<Duration>,
    },
    Teardown {
        failure: Box<Self>,
        teardown: TransportError,
        retry: Option<Box<McpServer>>,
    },
}

#[derive(Clone, Copy)]
enum OAuthHandshakeAction {
    Refresh,
    Authorize,
    Pinned(NativeGrantPin, PinnedRecoveryStep),
}

#[derive(Clone, Copy)]
enum PinnedRecoveryStep {
    Refresh,
    Reconnect,
    VerifyRefreshed,
    RetireRejected,
}

// A fresh grant must not be refreshed repeatedly for the same rejection. A
// later expiry or a changed scope/resource challenge is a new refresh attempt.
fn oauth_challenge_changed(previous: Option<&str>, current: Option<&str>) -> bool {
    let previous = oauth::parse_bearer_challenge(previous.unwrap_or_default());
    let current = oauth::parse_bearer_challenge(current.unwrap_or_default());
    current
        .get("resource_metadata")
        .is_some_and(|value| previous.get("resource_metadata") != Some(value))
        || current.get("scope").is_some_and(|value| {
            let scopes = |value: &str| {
                value
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<std::collections::BTreeSet<_>>()
            };
            scopes(value) != scopes(previous.get("scope").map_or("", String::as_str))
        })
}

fn merge_oauth_challenges<'a>(challenges: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut parameters = std::collections::BTreeMap::new();
    let mut scopes = Vec::new();
    let mut present = false;
    for challenge in challenges {
        present = true;
        let mut parsed = oauth::parse_bearer_challenge(challenge);
        if let Some(scope) = parsed.remove("scope") {
            extend_unique(&mut scopes, scope.split_whitespace());
        }
        parameters.extend(parsed);
    }
    if !present {
        return None;
    }
    if !scopes.is_empty() {
        parameters.insert("scope".to_owned(), scopes.join(" "));
    }
    let parameters = parameters
        .into_iter()
        .map(|(key, value)| {
            let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
            format!("{key}=\"{escaped}\"")
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(if parameters.is_empty() {
        "Bearer".to_owned()
    } else {
        format!("Bearer {parameters}")
    })
}

struct OAuthRefreshContinuation {
    minimum: Duration,
    server: McpServer,
    plan: OAuthRetryPlan,
}

enum ConnectTeardown {
    Other(McpServer),
    Refresh(OAuthRefreshContinuation),
    Quiescence {
        server: McpServer,
        oauth_plan: Option<OAuthRetryPlan>,
    },
}

struct ConnectRetry {
    minimum: Duration,
    action: OAuthHandshakeAction,
    plan: Option<OAuthRetryPlan>,
}

struct ConnectFailure {
    message: String,
    teardown_retry: Option<ConnectTeardown>,
    retry: Option<ConnectRetry>,
}

impl std::fmt::Debug for ConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectFailure")
            .field("message", &self.message)
            .field("retry", &self.retry.is_some())
            .field("has_teardown_retry", &self.teardown_retry.is_some())
            .finish()
    }
}

impl From<String> for ConnectFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            teardown_retry: None,
            retry: None,
        }
    }
}

impl HandshakeFailure {
    fn quiescence_failed(&self) -> bool {
        match self {
            Self::Teardown {
                failure, teardown, ..
            } => matches!(teardown, TransportError::Quiescence(_)) || failure.quiescence_failed(),
            Self::Unauthorized { .. } | Self::Other(_) | Self::Temporary { .. } => false,
        }
    }

    fn classify(error: McpRequestError, server_name: &str) -> Self {
        match error {
            McpRequestError::Transport(TransportError::RetryableHttp {
                status,
                retry_after,
            }) => Self::Temporary {
                message: format!("MCP server '{server_name}': HTTP {status}"),
                retry_after,
            },
            McpRequestError::Transport(
                error @ (TransportError::Disconnected(_)
                | TransportError::Timeout(_)
                | TransportError::SessionExpired),
            ) => Self::Temporary {
                message: format!("MCP server '{server_name}': {error}"),
                retry_after: None,
            },
            McpRequestError::Transport(TransportError::Unauthorized { www_authenticate }) => {
                Self::Unauthorized {
                    www_authenticate,
                    message: format!("MCP server '{server_name}': unauthorized (HTTP 401)"),
                }
            }
            McpRequestError::Transport(TransportError::Rpc { code, .. }) => Self::Other(format!(
                "MCP server '{server_name}': handshake rejected (JSON-RPC error {code})"
            )),
            other @ (McpRequestError::Transport(_)
            | McpRequestError::Cancelled
            | McpRequestError::Other(_)
            | McpRequestError::NotDispatched(_)
            | McpRequestError::ToolRejected(_)) => Self::Other(other.into_message(server_name)),
        }
    }
}

impl HandshakeFailure {
    fn with_teardown(self, teardown: TransportError) -> Self {
        Self::Teardown {
            failure: Box::new(self),
            teardown,
            retry: None,
        }
    }

    fn authorization_challenges<'a>(&'a self, challenges: &mut Vec<&'a Option<String>>) {
        match self {
            Self::Unauthorized {
                www_authenticate, ..
            } => challenges.push(www_authenticate),
            Self::Teardown { failure, .. } => {
                failure.authorization_challenges(challenges);
            }
            Self::Other(_) | Self::Temporary { .. } => {}
        }
    }

    fn into_connect_failure(
        self,
        caller: Option<McpServer>,
        action: OAuthHandshakeAction,
        prior_plan: Option<&OAuthRetryPlan>,
    ) -> ConnectFailure {
        let message = self.to_string();
        let mut challenges = Vec::new();
        self.authorization_challenges(&mut challenges);
        let unauthorized = !challenges.is_empty();
        let quiescence_failed = self.quiescence_failed();
        let www_authenticate = merge_oauth_challenges(
            prior_plan
                .and_then(|plan| plan.www_authenticate.as_deref())
                .into_iter()
                .chain(challenges.into_iter().filter_map(|value| value.as_deref())),
        );
        match self {
            Self::Teardown { retry, .. } => ConnectFailure {
                message,
                retry: None,
                teardown_retry: retry.map(|server| *server).or(caller).map(|server| {
                    let plan = OAuthRetryPlan {
                        scopes: prior_plan.map_or_else(Vec::new, |plan| plan.scopes.clone()),
                        www_authenticate,
                    };
                    if quiescence_failed {
                        let oauth_plan = (oauth_resource_url(&server.config).is_some()
                            && (unauthorized
                                || oauth_active(&server.config, &server.oauth_bearer)
                                || prior_plan.is_some()))
                        .then_some(plan);
                        ConnectTeardown::Quiescence { server, oauth_plan }
                    } else {
                        ConnectTeardown::Other(server)
                    }
                }),
            },
            Self::Unauthorized { .. } | Self::Other(_) => ConnectFailure {
                message,
                teardown_retry: None,
                retry: None,
            },
            Self::Temporary { retry_after, .. } => ConnectFailure {
                message,
                teardown_retry: None,
                retry: Some(ConnectRetry {
                    minimum: retry_after.unwrap_or_default(),
                    action,
                    plan: prior_plan.cloned(),
                }),
            },
        }
    }
}

impl std::fmt::Display for HandshakeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized { message, .. }
            | Self::Other(message)
            | Self::Temporary { message, .. } => write!(f, "{message}"),
            Self::Teardown {
                failure, teardown, ..
            } => {
                write!(f, "{failure}; transport teardown also failed: {teardown}")
            }
        }
    }
}

#[derive(Default)]
struct ToolCatalog {
    revision: u64,
    listing: Option<(u64, Vec<McpToolDef>)>,
    native_listing: Option<(u64, Vec<McpToolDef>)>,
}

impl ToolCatalog {
    fn invalidate(&mut self) {
        self.revision += 1;
    }

    fn publish(&mut self, revision: u64, tools: &[McpToolDef]) {
        Self::publish_listing(&mut self.listing, revision, tools);
    }

    fn publish_native(&mut self, revision: u64, tools: &[McpToolDef]) {
        Self::publish_listing(&mut self.native_listing, revision, tools);
    }

    fn publish_listing(
        listing: &mut Option<(u64, Vec<McpToolDef>)>,
        revision: u64,
        tools: &[McpToolDef],
    ) {
        if listing
            .as_ref()
            .is_none_or(|(listed, _)| *listed <= revision)
        {
            *listing = Some((revision, tools.to_vec()));
        }
    }

    fn cached(&self) -> &[McpToolDef] {
        self.listing
            .as_ref()
            .map_or(&[], |(_, tools)| tools.as_slice())
    }

    fn current_native(&self) -> Option<&[McpToolDef]> {
        self.current(self.native_listing.as_ref())
    }

    fn current<'a>(&self, listing: Option<&'a (u64, Vec<McpToolDef>)>) -> Option<&'a [McpToolDef]> {
        let (revision, tools) = listing?;
        (*revision == self.revision).then_some(tools.as_slice())
    }
}

type SharedToolCatalog = Arc<std::sync::RwLock<ToolCatalog>>;

#[derive(Clone, Copy)]
enum ToolListing<'a> {
    Ordinary,
    Native(&'a NativeDispatchGuard),
    PinnedHandshake(&'a NativeDispatchGuard),
}

/// Protocol-layer handling of server-initiated messages forwarded by the
/// transport: flags `tools/list_changed` for lazy refresh, logs and drops
/// everything else. The same sink handles messages on a POST reply stream and
/// on the long-lived server-initiated GET stream (REQ-MCP-006), so it owns its
/// state (shared `tools_changed`) rather than borrowing the server: the GET
/// stream runs in a detached task that outlives any one request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetCause {
    Session,
    Bearer(u64),
}

#[derive(Default)]
struct SessionReset {
    notify: tokio::sync::Notify,
    pending: std::sync::Mutex<Option<ResetCause>>,
}

impl SessionReset {
    fn signal(&self, cause: ResetCause) {
        let mut pending = self.pending.lock().unwrap();
        if !matches!(*pending, Some(ResetCause::Session))
            && !matches!((*pending, cause), (Some(ResetCause::Bearer(current)), ResetCause::Bearer(next)) if current > next)
        {
            *pending = Some(cause);
        }
        self.notify.notify_one();
    }
}

struct NotificationSink {
    server: String,
    tools: SharedToolCatalog,
    tools_changed: Arc<AtomicBool>,
    session_reset: Arc<SessionReset>,
}

impl NotificationSink {
    fn invalidate_tools(&self) {
        self.tools.write().unwrap().invalidate();
        self.tools_changed.store(true, Ordering::Release);
    }
}

impl ServerMessageSink for NotificationSink {
    fn on_message(&self, message: Value) {
        let method = message
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        if method == "notifications/tools/list_changed" {
            tracing::info!(
                server = %self.server,
                "Server signaled tools/list_changed -- will refresh on next definitions() call"
            );
            self.invalidate_tools();
        } else {
            tracing::debug!(
                server = %self.server,
                "Skipping server notification"
            );
        }
    }

    fn on_session_reset(&self) {
        tracing::info!(
            server = %self.server,
            "GET stream observed a session reset -- waking connection recovery"
        );
        self.invalidate_tools();
        self.session_reset.signal(ResetCause::Session);
    }

    fn on_oauth_session_reset(&self, generation: u64) {
        self.session_reset.signal(ResetCause::Bearer(generation));
    }
}

fn ready_reset_transport(snapshot: &supervisor::Snapshot, reset: &Arc<SessionReset>) -> bool {
    matches!(&snapshot.state, SupervisorState::Ready(server) if Arc::ptr_eq(&server.session_reset, reset))
}

fn current_reset_evidence(snapshot: &supervisor::Snapshot, cause: ResetCause) -> bool {
    match (&snapshot.state, cause) {
        (SupervisorState::Ready(_), ResetCause::Session) => true,
        (SupervisorState::Ready(server), ResetCause::Bearer(generation)) => server
            .oauth_bearer
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|bearer| bearer.generation == generation),
        (
            SupervisorState::Connecting
            | SupervisorState::Recovering
            | SupervisorState::Failed
            | SupervisorState::Removed,
            _,
        ) => false,
    }
}

/// Build the protocol-layer sink for a server, shared between the per-request
/// path and the transport's server-initiated GET stream.
fn notification_sink(
    name: &str,
    tools: &SharedToolCatalog,
    tools_changed: &Arc<AtomicBool>,
    session_reset: &Arc<SessionReset>,
) -> Arc<dyn ServerMessageSink> {
    Arc::new(NotificationSink {
        server: name.to_string(),
        tools: Arc::clone(tools),
        tools_changed: Arc::clone(tools_changed),
        session_reset: Arc::clone(session_reset),
    })
}

/// One MCP server connection: the transport-agnostic JSON-RPC protocol layer
/// (REQ-MCP-002) over a `McpTransport`.
impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServer")
            .field("name", &self.name)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

pub struct McpServer {
    name: String,
    transport: Arc<dyn McpTransport>,
    tools: SharedToolCatalog,
    /// Config retained for reload comparison and for rebuilding the
    /// transport on respawn.
    config: McpServerConfig,
    /// Set when the server sends `notifications/tools/list_changed`.
    /// Cleared after the next `list_tools()` refresh. Shared (`Arc`) because
    /// the HTTP transport's server-initiated GET stream sets it from a
    /// detached task (REQ-MCP-006), not only the per-request sink.
    tools_changed: Arc<AtomicBool>,
    session_reset: Arc<SessionReset>,
    /// Shared map of server name → OAuth URL; written by the stdio stderr
    /// drain, read by `McpClientManager::status()`. Retained so a respawned
    /// transport keeps feeding the same map.
    pending_oauth_urls: Arc<RwLock<HashMap<String, String>>>,
    /// The OAuth bearer this server's transports attach to every request
    /// (REQ-MCP-012). Seeded from the token store at connect, rotated in
    /// place on refresh, and retained across re-establish so a rebuilt
    /// transport keeps the credential.
    legacy_without_bearer: Option<McpOAuthGrantId>,
    oauth_bearer: SharedBearer,
}

impl McpServer {
    /// Establish the transport for `config` without running the handshake.
    ///
    /// # Errors
    /// Returns a display string when the transport cannot be established.
    async fn connect(
        name: &str,
        config: McpServerConfig,
        pending_oauth_urls: Arc<RwLock<HashMap<String, String>>>,
        oauth_bearer: SharedBearer,
    ) -> Result<Self, String> {
        Self::connect_with_routing(
            name,
            config,
            pending_oauth_urls,
            oauth_bearer,
            HttpRouting::Ordinary,
        )
        .await
    }

    async fn connect_with_routing(
        name: &str,
        config: McpServerConfig,
        pending_oauth_urls: Arc<RwLock<HashMap<String, String>>>,
        oauth_bearer: SharedBearer,
        routing: HttpRouting,
    ) -> Result<Self, String> {
        let tools = SharedToolCatalog::default();
        let tools_changed = Arc::new(AtomicBool::new(false));
        let session_reset = Arc::new(SessionReset::default());
        let transport = connect_transport(
            name,
            &config,
            Arc::clone(&pending_oauth_urls),
            &oauth_bearer,
            notification_sink(name, &tools, &tools_changed, &session_reset),
            routing,
        )
        .await?;
        Ok(Self {
            name: name.to_string(),
            transport: Arc::from(transport),
            tools,
            config,
            tools_changed,
            session_reset,
            pending_oauth_urls,
            legacy_without_bearer: None,
            oauth_bearer,
        })
    }

    /// Send one JSON-RPC request through the transport, forwarding
    /// server-initiated messages to the protocol-layer sink.
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        guard: Option<&NativeDispatchGuard>,
    ) -> Result<Value, TransportError> {
        let sink = NotificationSink {
            server: self.name.clone(),
            tools: Arc::clone(&self.tools),
            tools_changed: Arc::clone(&self.tools_changed),
            session_reset: Arc::clone(&self.session_reset),
        };
        match guard {
            Some(guard) => {
                self.transport
                    .request_bound(method, params, timeout, &sink, guard)
                    .await
            }
            None => self.transport.request(method, params, timeout, &sink).await,
        }
    }

    /// Send the JSON-RPC `initialize` handshake followed by the
    /// `notifications/initialized` notification.
    ///
    /// # Errors
    /// Returns a `McpRequestError` when the handshake request or response
    /// fails, so callers can dispatch on the transport classification.
    pub async fn initialize(&mut self) -> Result<(), McpRequestError> {
        self.initialize_guarded(None).await
    }

    async fn initialize_guarded(
        &self,
        guard: Option<&NativeDispatchGuard>,
    ) -> Result<(), McpRequestError> {
        let params = initialize_params(
            self.transport.requested_protocol_version(),
            serde_json::json!({"tools": {"listChanged": true}}),
        );

        let _resp = self
            .request("initialize", params, CONNECT_TIMEOUT, guard)
            .await
            .map_err(McpRequestError::Transport)?;

        // Send the initialized notification (no id, no response expected).
        let notification = initialized_notification();
        match guard {
            Some(guard) => self.transport.notify_bound(&notification, guard).await,
            None => self.transport.notify(&notification).await,
        }
        .map_err(McpRequestError::Transport)
    }

    /// Discover tools from the server via `tools/list`.
    /// Follows cursor-based pagination if the server returns `nextCursor`.
    ///
    /// # Errors
    /// Returns a `McpRequestError` when a `tools/list` request or response
    /// fails, so callers can dispatch recovery on the transport
    /// classification (the lazy `list_changed` refresh re-establishes an
    /// expired HTTP session, REQ-MCP-005).
    ///
    /// # Panics
    /// Panics if the internal tool cache lock is poisoned.
    pub async fn list_tools(&self) -> Result<Vec<McpToolDef>, McpRequestError> {
        self.list_tools_for(ToolListing::Ordinary).await
    }

    async fn list_tools_for(
        &self,
        listing: ToolListing<'_>,
    ) -> Result<Vec<McpToolDef>, McpRequestError> {
        const MAX_PAGES: usize = 20;

        let guard = match listing {
            ToolListing::Ordinary => None,
            ToolListing::Native(guard) | ToolListing::PinnedHandshake(guard) => Some(guard),
        };
        let revision = self.tools.read().unwrap().revision;
        let mut all_defs = Vec::new();
        let mut cursor: Option<String> = None;

        for page in 0..MAX_PAGES {
            let params = list_tools_params(cursor.as_deref());

            let resp = self
                .request("tools/list", params, CONNECT_TIMEOUT, guard)
                .await
                .map_err(McpRequestError::Transport)?;

            let tools_arr = resp
                .get("tools")
                .and_then(|v| v.as_array())
                .ok_or_else(|| {
                    McpRequestError::Other(format!(
                        "MCP server '{}': tools/list response missing 'tools' array",
                        self.name
                    ))
                })?;

            for tool in tools_arr {
                let name = tool
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let description = tool
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let input_schema = tool
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or(serde_json::json!({"type": "object"}));

                if !name.is_empty() {
                    all_defs.push(McpToolDef {
                        name,
                        description,
                        input_schema,
                    });
                }
            }

            match resp.get("nextCursor").and_then(|v| v.as_str()) {
                Some(next) => {
                    tracing::debug!(
                        server = %self.name,
                        page = page + 1,
                        tools_so_far = all_defs.len(),
                        "tools/list pagination: following nextCursor"
                    );
                    cursor = Some(next.to_string());
                }
                None => break,
            }
        }

        if cursor.is_some() {
            tracing::warn!(
                server = %self.name,
                pages = MAX_PAGES,
                tools = all_defs.len(),
                "tools/list pagination hit safety cap -- some tools may be missing"
            );
        }

        let mut catalog = self.tools.write().unwrap();
        match listing {
            ToolListing::Ordinary => catalog.publish(revision, &all_defs),
            ToolListing::Native(_) => catalog.publish_native(revision, &all_defs),
            ToolListing::PinnedHandshake(_) => {
                catalog.publish(revision, &all_defs);
                catalog.publish_native(revision, &all_defs);
            }
        }
        Ok(all_defs)
    }

    fn matches_replacement_predecessor(&self, predecessor: McpOAuthGrantId) -> bool {
        self.is_alive()
            && match self.oauth_bearer.read().unwrap().as_ref() {
                Some(bearer) => {
                    bearer.grant_id == predecessor && !bearer.rejected && !bearer.suspended
                }
                None => self.legacy_without_bearer == Some(predecessor),
            }
    }

    fn matches_ordinary_saved_status(&self, grant: McpOAuthGrantId, resource: &str) -> bool {
        let McpServerConfig::Http {
            url,
            auth: HttpAuth::None | HttpAuth::OAuth(_),
            ..
        } = &self.config
        else {
            return false;
        };
        oauth::canonical_resource(url) == resource
            && (self.installed_grant() == Some(grant) || self.legacy_without_bearer == Some(grant))
    }

    fn installed_grant(&self) -> Option<McpOAuthGrantId> {
        self.oauth_bearer
            .read()
            .unwrap()
            .as_ref()
            .filter(|bearer| !bearer.rejected)
            .map(|bearer| bearer.grant_id)
    }

    fn tools(&self) -> Vec<McpToolDef> {
        self.tools.read().unwrap().cached().to_vec()
    }

    fn current_native_tools(&self) -> Option<Vec<McpToolDef>> {
        self.tools
            .read()
            .unwrap()
            .current_native()
            .map(<[_]>::to_vec)
    }

    fn matches_current_schema(&self, name: &str, schema: &Value) -> bool {
        self.tools
            .read()
            .unwrap()
            .current_native()
            .is_some_and(|tools| {
                tools
                    .iter()
                    .any(|tool| tool.name == name && tool.input_schema == *schema)
            })
    }

    /// Call a tool on this server via `tools/call`.
    ///
    /// # Errors
    /// Returns a `McpRequestError` when the `tools/call` request fails or the
    /// server reports a tool error.
    #[cfg(test)]
    async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
        cancel: &CancellationToken,
    ) -> Result<String, McpRequestError> {
        self.call_context()
            .call_tool(tool_name, arguments, cancel)
            .await
    }

    fn call_context(&self) -> CallContext {
        CallContext {
            name: self.name.clone(),
            transport: Arc::clone(&self.transport),
            config: self.config.clone(),
            tools_changed: Arc::clone(&self.tools_changed),
            session_reset: Arc::clone(&self.session_reset),
            admitted_bearer: self.oauth_bearer.read().unwrap().clone(),
            oauth_bearer: Arc::clone(&self.oauth_bearer),
            tools: Arc::clone(&self.tools),
        }
    }

    #[cfg(test)]
    pub(crate) fn config(&self) -> McpServerConfig {
        self.config.clone()
    }

    async fn terminate(&self) -> Result<(), TransportError> {
        self.transport.shutdown().await
    }

    /// Check whether the underlying transport is still usable.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.transport.is_alive()
    }
    fn should_reestablish(&self, error: &McpRequestError) -> bool {
        should_reestablish(&self.config, error)
    }

    /// Run the post-connect handshake: `initialize` then the first
    /// `tools/list`.
    async fn handshake(&mut self) -> Result<(), HandshakeFailure> {
        let Err(error) = self.handshake_attempt().await else {
            return Ok(());
        };
        let recoverable =
            matches!(self.config, McpServerConfig::Stdio { .. }) && self.should_reestablish(&error);
        let failure = HandshakeFailure::classify(error, &self.name);
        if let Err(teardown) = self.terminate().await {
            return Err(failure.with_teardown(teardown));
        }
        if !recoverable {
            return Err(failure);
        }

        tracing::warn!(
            server = %self.name,
            error = %failure,
            "Handshake hit a recoverable transport failure; retrying once on a fresh connection"
        );
        self.transport = Arc::from(
            connect_transport(
                &self.name,
                &self.config,
                Arc::clone(&self.pending_oauth_urls),
                &self.oauth_bearer,
                notification_sink(
                    &self.name,
                    &self.tools,
                    &self.tools_changed,
                    &self.session_reset,
                ),
                HttpRouting::Ordinary,
            )
            .await
            .map_err(HandshakeFailure::Other)?,
        );
        match self.handshake_attempt().await {
            Ok(()) => Ok(()),
            Err(error) => {
                let failure = HandshakeFailure::classify(error, &self.name);
                match self.terminate().await {
                    Ok(()) => Err(failure),
                    Err(teardown) => Err(failure.with_teardown(teardown)),
                }
            }
        }
    }

    async fn handshake_attempt(&self) -> Result<(), McpRequestError> {
        self.handshake_guarded(None).await
    }

    async fn handshake_guarded(
        &self,
        guard: Option<&NativeDispatchGuard>,
    ) -> Result<(), McpRequestError> {
        self.initialize_guarded(guard).await?;
        self.list_tools_for(match guard {
            None => ToolListing::Ordinary,
            Some(guard) => ToolListing::PinnedHandshake(guard),
        })
        .await?;
        Ok(())
    }

    async fn fresh_recovery(self) -> Result<Self, HandshakeFailure> {
        let name = self.name.clone();
        let config = self.config.clone();
        let pending_oauth_urls = Arc::clone(&self.pending_oauth_urls);
        let oauth_bearer = Arc::clone(&self.oauth_bearer);
        if let Err(teardown) = self.terminate().await {
            return Err(HandshakeFailure::Teardown {
                failure: Box::new(HandshakeFailure::Other(format!(
                    "MCP server '{name}': transport teardown failed before recovery"
                ))),
                teardown,
                retry: Some(Box::new(self)),
            });
        }
        let mut replacement = Self::connect(&name, config, pending_oauth_urls, oauth_bearer)
            .await
            .map_err(HandshakeFailure::Other)?;
        match replacement.handshake().await {
            Ok(()) => Ok(replacement),
            Err(HandshakeFailure::Teardown {
                failure, teardown, ..
            }) => Err(HandshakeFailure::Teardown {
                failure,
                teardown,
                retry: Some(Box::new(replacement)),
            }),
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ToolResultMode {
    ProjectedText,
    StrictText,
}

const MAX_STRICT_TOOL_TEXT_BYTES: usize = 16 * 1024;

fn strict_tool_text(result: &Value) -> Result<String, McpRequestError> {
    let invalid = || McpRequestError::Other("Invalid strict MCP tool result".into());
    let result = result.as_object().ok_or_else(invalid)?;
    if result.contains_key("structuredContent") {
        return Err(invalid());
    }
    let is_error = match result.get("isError") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return Err(invalid()),
    };
    let Some([block]) = result
        .get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    else {
        return Err(invalid());
    };
    let text = block
        .get("text")
        .and_then(Value::as_str)
        .filter(|_| block.get("type").and_then(Value::as_str) == Some("text"))
        .ok_or_else(invalid)?;
    if text.len() > MAX_STRICT_TOOL_TEXT_BYTES {
        return Err(McpRequestError::Other(
            "MCP tool text exceeds 16 KiB".into(),
        ));
    }
    if is_error {
        return Err(McpRequestError::ToolRejected(
            "MCP tool reported an error".into(),
        ));
    }
    Ok(text.to_owned())
}

#[derive(Clone)]
pub(crate) struct CallContext {
    name: String,
    tools: SharedToolCatalog,
    transport: Arc<dyn McpTransport>,
    config: McpServerConfig,
    tools_changed: Arc<AtomicBool>,
    session_reset: Arc<SessionReset>,
    admitted_bearer: Option<OAuthBearer>,
    oauth_bearer: SharedBearer,
}

impl CallContext {
    pub(crate) fn should_reestablish(&self, error: &McpRequestError) -> bool {
        should_reestablish(&self.config, error)
    }

    pub(crate) fn is_http(&self) -> bool {
        matches!(self.config, McpServerConfig::Http { .. })
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        guard: Option<&NativeDispatchGuard>,
    ) -> Result<Value, TransportError> {
        let sink = NotificationSink {
            server: self.name.clone(),
            tools: Arc::clone(&self.tools),
            tools_changed: Arc::clone(&self.tools_changed),
            session_reset: Arc::clone(&self.session_reset),
        };
        match guard {
            Some(guard) => {
                self.transport
                    .request_bound(method, params, timeout, &sink, guard)
                    .await
            }
            None => {
                self.transport
                    .request_admitted(
                        method,
                        params,
                        timeout,
                        &sink,
                        self.admitted_bearer.as_ref(),
                    )
                    .await
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
        cancel: &CancellationToken,
    ) -> Result<String, McpRequestError> {
        self.call_tool_with_schema(
            tool_name,
            arguments,
            cancel,
            None,
            None,
            ToolResultMode::ProjectedText,
        )
        .await
    }

    pub(crate) async fn call_tool_with_schema(
        &self,
        tool_name: &str,
        arguments: Value,
        cancel: &CancellationToken,
        expected_schema: Option<&Value>,
        guard: Option<&NativeDispatchGuard>,
        result_mode: ToolResultMode,
    ) -> Result<String, McpRequestError> {
        if guard.is_none() && self.config.shares_ember_tools() {
            return Err(McpRequestError::NotDispatched(
                SHARED_EMBER_UNAVAILABLE.into(),
            ));
        }
        if guard.is_none() && expected_schema.is_some() {
            let catalog = self
                .tools
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let tools = (!self.tools_changed.load(Ordering::Acquire)).then(|| catalog.cached());
            let Some(tools) = tools else {
                return Err(McpRequestError::NotDispatched(
                    "EUNAVAIL: MCP catalog changed before execution".into(),
                ));
            };
            if !tools.iter().any(|tool| {
                tool.name == tool_name
                    && expected_schema.is_none_or(|schema| tool.input_schema == *schema)
            }) {
                return Err(McpRequestError::NotDispatched(format!(
                    "EUNAVAIL: MCP tool '{tool_name}' schema changed or is unavailable"
                )));
            }
        }
        let params = call_tool_params(tool_name, arguments);

        let resp = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                self.transport.invalidate();
                return Err(McpRequestError::Cancelled);
            },
            result = self.request("tools/call", params, self.config.tool_call_timeout(), guard) => result,
        }
        .map_err(|error| match error {
            TransportError::NotDispatched(message) => McpRequestError::NotDispatched(message),
            error @ TransportError::NativeEligibilityStoreUnavailable => {
                McpRequestError::NotDispatched(error.to_string())
            }
            other @ (TransportError::Unauthorized { .. }
            | TransportError::InsufficientScope { .. }
            | TransportError::SessionExpired
            | TransportError::RetryableHttp { .. }
            | TransportError::Disconnected(_)
            | TransportError::Quiescence(_)
            | TransportError::Timeout(_)
            | TransportError::Rpc { .. }
            | TransportError::Protocol(_)) => McpRequestError::Transport(other),
        })?;

        if matches!(result_mode, ToolResultMode::StrictText) {
            return strict_tool_text(&resp);
        }

        // MCP tools/call can signal failure via isError at the result level.
        let is_error = resp
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Extract text from content blocks.
        let content = resp
            .get("content")
            .and_then(|v| v.as_array())
            .ok_or_else(|| {
                McpRequestError::Other(format!(
                    "MCP server '{}': tools/call response missing 'content' array",
                    self.name
                ))
            })?;

        let text: Vec<&str> = content
            .iter()
            .filter_map(|block| {
                let block_type = block.get("type").and_then(|v| v.as_str());
                match block_type {
                    Some("text") => block.get("text").and_then(|v| v.as_str()),
                    Some(other) => {
                        tracing::debug!(
                            server = %self.name,
                            tool = %tool_name,
                            block_type = other,
                            "Dropping non-text MCP content block"
                        );
                        None
                    }
                    None => None,
                }
            })
            .collect();

        let output = text.join("\n");

        if is_error {
            Err(McpRequestError::ToolRejected(output))
        } else {
            Ok(output)
        }
    }

    pub(crate) fn outcome(
        &self,
        epoch: u64,
        result: Result<String, McpRequestError>,
    ) -> CallOutcome {
        let recovery = match &result {
            Err(McpRequestError::Cancelled)
                if self.transport.requires_reestablish_after_cancel() =>
            {
                CallRecovery::CancelledTransport
            }
            Err(error) if should_reestablish(&self.config, error) => CallRecovery::Transport,
            Err(error) => oauth_recovery_kind_parts(&self.config, &self.oauth_bearer, error)
                .map(CallRecovery::OAuth)
                .unwrap_or(CallRecovery::None),
            Ok(_) => CallRecovery::None,
        };
        CallOutcome {
            epoch,
            result,
            recovery,
        }
    }
}

fn should_reestablish(config: &McpServerConfig, error: &McpRequestError) -> bool {
    let McpRequestError::Transport(transport_error) = error else {
        return false;
    };
    match config {
        McpServerConfig::Stdio { .. } => {
            matches!(transport_error, TransportError::Disconnected(_))
        }
        McpServerConfig::Http { .. } => matches!(
            transport_error,
            TransportError::Disconnected(_)
                | TransportError::Timeout(_)
                | TransportError::SessionExpired
        ),
    }
}

fn required_sign_in(config: &McpServerConfig) -> Option<&OAuthConfig> {
    oauth_config(config).filter(|oauth| oauth.require_sign_in)
}

fn pending_sign_in_error(snapshot: &supervisor::Snapshot) -> Option<String> {
    (required_sign_in(&snapshot.config).is_some() && snapshot.pending_oauth_url.is_some())
        .then(|| "MCP sign-in required; open MCP connections to sign in".to_owned())
}

fn matches_required_grant(config: &OAuthConfig, url: &str, record: &OAuthTokenWrite) -> bool {
    let mode_matches = match config.gmail_desktop {
        GmailDesktopMode::Off => record.gmail_desktop_binding.is_none(),
        GmailDesktopMode::Unavailable => false,
        GmailDesktopMode::Bound(expected) => {
            url == gmail_desktop::RESOURCE
                && record.gmail_desktop_binding == Some(expected)
                && matches!(expected, GmailDesktopBinding::Configured(_))
                && ember_desktop_read_only_scopes(&config.scopes)
                && ember_desktop_read_only_scopes(&record.scopes)
                && record.loopback_registration_id.is_none()
                && record.refresh_target.as_ref().is_some_and(|target| {
                    target.issuer == gmail_desktop::ISSUER
                        && target.token_endpoint == gmail_desktop::TOKEN_ENDPOINT
                })
        }
    };
    mode_matches
        && record.resource == oauth::canonical_resource(url)
        && record
            .refresh_target
            .as_ref()
            .is_some_and(|target| config.client_id.as_deref() == Some(target.client_id.as_str()))
        && config
            .scopes
            .iter()
            .all(|scope| record.scopes.contains(scope))
        && http::valid_access_token(&record.access_token)
}

fn oauth_active(config: &McpServerConfig, bearer: &SharedBearer) -> bool {
    oauth_resource_url(config).is_some() && bearer.read().unwrap().is_some()
}

// ---------------------------------------------------------------------------
// OAuth lifecycle (REQ-MCP-009..013) -- the manager-side orchestration of the
// protocol mechanics in `mcp/oauth.rs`.
// ---------------------------------------------------------------------------

fn is_retained_expired_legacy(config: &McpServerConfig, saved: &OAuthTokenRecord) -> bool {
    oauth_config(config).is_some()
        && required_sign_in(config).is_none()
        && gmail_desktop_mode(config) == GmailDesktopMode::Off
        && saved.is_expired()
        && saved.token.refresh_token.is_none()
        && saved.token.refresh_target.is_none()
        && saved.token.gmail_desktop_binding.is_none()
        && oauth_resource_url(config)
            .is_some_and(|url| oauth::canonical_resource(url) == saved.token.resource)
}

/// The pre-configured OAuth client id a config carries, if any. `None` for a
/// dynamically registered client and for non-OAuth configs. A change here
/// invalidates a stored token: it was minted under the old client identity.
fn preconfigured_client_id(config: &McpServerConfig) -> Option<&str> {
    oauth_config(config).and_then(|oauth| oauth.client_id.as_deref())
}

fn oauth_config(config: &McpServerConfig) -> Option<&OAuthConfig> {
    match config {
        McpServerConfig::Http {
            auth: HttpAuth::OAuth(oauth),
            ..
        } => Some(oauth),
        McpServerConfig::Http { .. } | McpServerConfig::Stdio { .. } => None,
    }
}

fn configured_oauth_scopes(config: &McpServerConfig) -> &[String] {
    oauth_config(config)
        .map(|oauth| oauth.scopes.as_slice())
        .unwrap_or_default()
}

/// The URL of an HTTP server whose 401s drive the OAuth flow: an explicit
/// static credential opts out (`StaticAuthRejected`, REQ-MCP-008), stdio has no
/// auth at all.
fn oauth_resource_url(config: &McpServerConfig) -> Option<&str> {
    match config {
        McpServerConfig::Http {
            url,
            auth: HttpAuth::None | HttpAuth::OAuth(_),
            ..
        } => Some(url),
        McpServerConfig::Http {
            auth: HttpAuth::Static(_),
            ..
        }
        | McpServerConfig::Stdio { .. } => None,
    }
}

/// One in-flight authorization awaiting the operator's browser round trip
/// (`oauth_phase = awaiting_user` in `specs/mcp/mcp.allium`). Keyed by server
/// name in `OAuthRuntime::pending`; the `state_nonce` binds the callback to
/// exactly this flow.
type OAuthFlowOwner = (SupervisorHandle, u64);

struct PendingAuthFlow {
    consent_request: Option<ConsentRequestV1>,
    ready_reauthorization: Option<reauthorize::ReadyReauthorization>,
    www_authenticate: Option<String>,
    owner: Option<OAuthFlowOwner>,
    config: McpServerConfig,
    state_nonce: String,
    pkce_verifier: String,
    redirect_uri: String,
    token_endpoint: String,
    issuer: String,
    /// The authorization server advertises
    /// `authorization_response_iss_parameter_supported`, so a callback
    /// without a matching `iss` is rejected (REQ-MCP-011).
    iss_required: bool,
    registration: Registration,
    resource: String,
    scopes: Vec<String>,
}

/// The cloneable subset of a pending flow that the callback path reads before
/// exchanging the code (the flow itself stays parked until the exchange
/// succeeds, so a failed exchange leaves the URL retryable).
#[derive(Clone)]
struct FlowSnapshot {
    consent_request: Option<ConsentRequestV1>,
    issuer: String,
    config: McpServerConfig,
    pkce_verifier: String,
    redirect_uri: String,
    token_endpoint: String,
    registration: Registration,
    resource: String,
    scopes: Vec<String>,
}

enum OAuthCancellation<'a> {
    ProviderDenied { issuer: Option<&'a str> },
    ListenerExpired,
    ReadyAttemptEnded,
}

enum PendingOAuthEnd {
    Canceled,
    Committed,
}

impl FlowSnapshot {
    fn refresh_target(&self) -> McpOAuthRefreshTarget {
        McpOAuthRefreshTarget {
            issuer: self.issuer.clone(),
            token_endpoint: self.token_endpoint.clone(),
            client_id: self.registration.credentials().client_id.clone(),
        }
    }

    async fn exchange_for_slot(
        &self,
        oauth: &OAuthRuntime,
        name: &str,
        code: &str,
        pin_token_endpoint: bool,
    ) -> Result<(oauth::TokenResponse, Option<Arc<GmailDesktopDispatch>>), OAuthCallbackError> {
        if !self.registration.is_gmail_desktop() {
            return Ok((
                self.exchange_ordinary(code, pin_token_endpoint).await?,
                None,
            ));
        }
        let desktop = oauth
            .gmail_desktop_dispatch(name, &self.config)
            .ok_or(OAuthCallbackError::Superseded)?;
        let credential = desktop.credential().ok_or(OAuthCallbackError::Superseded)?;
        let response = oauth::exchange_gmail_desktop_code(
            &self.registration.credentials().client_id,
            credential.secret(),
            &self.redirect_uri,
            code,
            &self.pkce_verifier,
        )
        .await?;
        Ok((response, Some(desktop)))
    }

    async fn exchange_ordinary(
        &self,
        code: &str,
        pin_token_endpoint: bool,
    ) -> Result<oauth::TokenResponse, OAuthCallbackError> {
        let registration = match &self.registration {
            Registration::Shared(registration) => registration,
            Registration::Loopback(registration) => &registration.credentials,
            Registration::GmailDesktop(_) => return Err(OAuthCallbackError::GrantValidation),
        };
        let client = if pin_token_endpoint {
            oauth::pinned_oauth_http_client()
        } else {
            oauth::oauth_http_client()
        }
        .map_err(|_| OAuthCallbackError::Transport)?;
        oauth::exchange_code(
            &client,
            &self.token_endpoint,
            registration,
            &self.redirect_uri,
            code,
            &self.pkce_verifier,
            &self.resource,
        )
        .await
    }
}

impl PendingAuthFlow {
    fn validate_callback_issuer(&self, issuer: Option<&str>) -> Result<(), OAuthCallbackError> {
        match issuer {
            Some(issuer)
                if if self.registration.is_gmail_desktop() {
                    issuer != gmail_desktop::ISSUER
                } else {
                    issuer.trim_end_matches('/') != self.issuer.trim_end_matches('/')
                } =>
            {
                Err(OAuthCallbackError::IssuerMismatch)
            }
            None if self.iss_required => Err(OAuthCallbackError::MissingIssuer),
            _ => Ok(()),
        }
    }

    fn snapshot(&self) -> FlowSnapshot {
        FlowSnapshot {
            consent_request: self.consent_request.clone(),
            issuer: self.issuer.clone(),
            config: self.config.clone(),
            pkce_verifier: self.pkce_verifier.clone(),
            redirect_uri: self.redirect_uri.clone(),
            token_endpoint: self.token_endpoint.clone(),
            registration: self.registration.clone(),
            resource: self.resource.clone(),
            scopes: self.scopes.clone(),
        }
    }
}

#[derive(Clone)]
struct PendingTokenRefresh {
    broker: Option<broker_renewal::BrokerRefreshPredecessor>,
    exact_scope_encoding: bool,
    predecessor: McpOAuthGrantId,
    token: OAuthTokenWrite,
}

/// Manager-side OAuth state, shared (via `Arc`) with the connect tasks that
/// outlive a `&self` borrow. Persistence is behind `OAuthStore`; the redirect
/// base is the server's own externally reachable address, set once the
/// listener is bound.
struct OAuthRuntime {
    broker_renewals: broker_renewal::BrokerRenewals,
    store: std::sync::RwLock<Arc<dyn OAuthStore>>,
    slot_fences: std::sync::Mutex<HashMap<String, OAuthSlotFences>>,
    gmail_desktop_config_path: std::sync::OnceLock<PathBuf>,
    redirect_base: std::sync::Mutex<Option<String>>,
    /// A diagnostic surfaced on `unauthorized` status entries when the resolved
    /// redirect base is unreachable from another machine (a loopback redirect
    /// on a remote-reachable bind, REQ-MCP-020), so the operator sees why the
    /// authorize link will fail before opening it.
    redirect_warning: std::sync::Mutex<Option<String>>,
    #[cfg(test)]
    pending_publications: tokio::sync::watch::Sender<u64>,
    pending: std::sync::Mutex<HashMap<String, PendingAuthFlow>>,
    completed_native_grants: std::sync::Mutex<HashMap<uuid::Uuid, (McpOAuthGrantId, i64)>>,
    ready_returns: std::sync::Mutex<reauthorize::ReadyReturns>,
    unpersisted_refresh_tokens: std::sync::Mutex<HashMap<String, PendingTokenRefresh>>,
    /// Loopback callback listeners, keyed by server name. A server whose
    /// pre-registered OAuth app only allows a fixed `http://localhost:<port>/callback`
    /// redirect (it cannot register Phoenix's own callback route) gets a listener
    /// on that port that bounces the browser to the real callback route
    /// (REQ-MCP-020). The `JoinHandle` is held so a re-prompt can abort *and
    /// await* a stale listener — releasing the port before rebinding it — and so
    /// a completed flow can abort its listener.
    loopback_listeners: std::sync::Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
}

#[derive(Default)]
struct OAuthSlotFences {
    mutations: Arc<tokio::sync::Mutex<()>>,
    ready_availability: Arc<tokio::sync::Mutex<()>>,
}

impl Default for OAuthRuntime {
    fn default() -> Self {
        Self {
            store: std::sync::RwLock::new(Arc::new(oauth::MemoryOAuthStore::default())),
            slot_fences: std::sync::Mutex::new(HashMap::new()),
            gmail_desktop_config_path: std::sync::OnceLock::new(),
            redirect_base: std::sync::Mutex::new(None),
            redirect_warning: std::sync::Mutex::new(None),
            #[cfg(test)]
            pending_publications: tokio::sync::watch::channel(0).0,
            pending: std::sync::Mutex::new(HashMap::new()),
            completed_native_grants: std::sync::Mutex::new(HashMap::new()),
            ready_returns: std::sync::Mutex::default(),
            unpersisted_refresh_tokens: std::sync::Mutex::new(HashMap::new()),
            broker_renewals: broker_renewal::BrokerRenewals::default(),
            loopback_listeners: std::sync::Mutex::new(HashMap::new()),
        }
    }
}

impl OAuthRuntime {
    fn mutation_gate(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            &self
                .slot_fences
                .lock()
                .unwrap()
                .entry(name.to_string())
                .or_default()
                .mutations,
        )
    }

    fn ready_availability_gate(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            &self
                .slot_fences
                .lock()
                .unwrap()
                .entry(name.to_string())
                .or_default()
                .ready_availability,
        )
    }

    fn store(&self) -> Arc<dyn OAuthStore> {
        Arc::clone(&self.store.read().unwrap())
    }

    async fn delete_token(&self, name: &str) -> Result<(), String> {
        self.unpersisted_refresh_tokens.lock().unwrap().remove(name);
        self.store().delete_token(name).await
    }

    fn retain_refresh(&self, name: &str, refresh: &PendingTokenRefresh) {
        self.unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .insert(name.to_string(), refresh.clone());
    }

    async fn persist_refreshed_token(
        &self,
        refresh: PendingTokenRefresh,
        desktop: Option<Arc<GmailDesktopDispatch>>,
    ) -> Result<OAuthBearer, RefreshFailure> {
        self.settle_refreshed_token(
            refresh,
            desktop,
            oauth::BrokerRotationSettlement::OrdinaryRefresh,
        )
        .await
    }

    async fn settle_refreshed_token(
        &self,
        refresh: PendingTokenRefresh,
        desktop: Option<Arc<GmailDesktopDispatch>>,
        settlement: oauth::BrokerRotationSettlement,
    ) -> Result<OAuthBearer, RefreshFailure> {
        let matches_desktop =
            match (&desktop, refresh.token.gmail_desktop_binding) {
                (None, None) => true,
                (Some(guard), Some(binding)) => guard.is_current()
                    && (guard.binding == binding
                        || (binding.is_management()
                            && phoenix_core::mcp_oauth_grant::GmailDesktopManagementUpgrade::new(
                                guard.binding,
                            )
                            .is_some_and(|upgrade| upgrade.target() == binding))),
                _ => false,
            };
        if !matches_desktop {
            self.unpersisted_refresh_tokens
                .lock()
                .unwrap()
                .remove(&refresh.token.server_name);
            return Err(RefreshFailure::Rejected(
                "Gmail Desktop client binding changed".into(),
            ));
        }
        let store = self.store();
        let saved = match (&refresh.broker, &refresh.token.refresh_token) {
            (Some(proof), None) => {
                store
                    .retire_broker_refresh(&proof.saved, &proof.scope_text)
                    .await
            }
            (Some(proof), Some(_)) => {
                store
                    .refresh_broker_grant(
                        &proof.saved,
                        &proof.scope_text,
                        &proof.registration,
                        &refresh.token,
                        settlement,
                    )
                    .await
            }
            (None, _) => {
                store
                    .refresh_token(refresh.predecessor, &refresh.token)
                    .await
            }
        }
        .map_err(|error| RefreshFailure::Transient(error, Duration::ZERO))?;
        self.unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .remove(&refresh.token.server_name);
        if !saved {
            return Err(RefreshFailure::Transient(
                "stored OAuth grant changed before refresh was saved".into(),
                Duration::ZERO,
            ));
        }
        tracing::info!(server = %refresh.token.server_name, "Refreshed MCP OAuth access token");
        Ok(OAuthBearer {
            desktop,
            ..OAuthBearer::expiring(
                refresh.token.access_token,
                refresh.predecessor,
                refresh.token.expires_at,
            )
        })
    }

    /// The redirect-unreachable diagnostic, when one applies (REQ-MCP-020).
    fn redirect_warning(&self) -> Option<String> {
        self.redirect_warning.lock().unwrap().clone()
    }

    /// The local callback the authorization server redirects to; `None` until
    /// the server address is known.
    fn redirect_uri(&self) -> Option<String> {
        self.redirect_base
            .lock()
            .unwrap()
            .as_ref()
            .map(|base| format!("{}/api/mcp/oauth/callback", base.trim_end_matches('/')))
    }

    /// Phoenix's own externally reachable origin (no callback path), the bounce
    /// target for a loopback listener. `None` until the server address is known.
    fn redirect_base(&self) -> Option<String> {
        self.redirect_base.lock().unwrap().clone()
    }
}

/// Failure from a token refresh. The split decides the stored token's fate
/// (REQ-MCP-012): a definitive rejection discards it and re-prompts, while a
/// transport failure is no evidence of staleness — the token is kept and the
/// next 401 retries the refresh.
enum RefreshFailure {
    Rejected(String),
    Permanent(String),
    Transient(String, Duration),
}

impl RefreshFailure {
    fn metadata(error: oauth::OAuthRequestError) -> Self {
        match error {
            oauth::OAuthRequestError::Transport(detail) => Self::Transient(detail, Duration::ZERO),
            oauth::OAuthRequestError::Retryable { detail, minimum } => {
                Self::Transient(detail, minimum)
            }
            oauth::OAuthRequestError::Rejected(detail)
            | oauth::OAuthRequestError::Permanent(detail) => Self::Permanent(detail),
            oauth::OAuthRequestError::AmbiguousLegacyChallenge => {
                Self::Permanent(error.to_string())
            }
        }
    }
}

#[derive(Debug, Clone)]
enum Registration {
    Shared(OAuthRegistrationRecord),
    Loopback(LoopbackRegistration),
    GmailDesktop(OAuthRegistrationRecord),
}

impl Registration {
    fn credentials(&self) -> &OAuthRegistrationRecord {
        match self {
            Self::Shared(record) | Self::GmailDesktop(record) => record,
            Self::Loopback(record) => &record.credentials,
        }
    }

    fn is_gmail_desktop(&self) -> bool {
        matches!(self, Self::GmailDesktop(_))
    }

    fn loopback_id(&self) -> Option<i64> {
        match self {
            Self::Shared(_) | Self::GmailDesktop(_) => None,
            Self::Loopback(record) => Some(record.id),
        }
    }
}

#[derive(Clone, Copy)]
enum RegistrationLookup<'a> {
    Shared,
    Loopback(&'a str),
    Bound(&'a LoopbackRegistration),
}

fn authorization_servers_for_lookup(
    prm: &oauth::ProtectedResourceMetadata,
    retained_issuer: Option<&str>,
) -> Result<Vec<String>, oauth::OAuthRequestError> {
    let Some(issuer) = retained_issuer else {
        return Ok(prm.authorization_servers.clone());
    };
    if prm
        .authorization_servers
        .iter()
        .any(|advertised| advertised.trim_end_matches('/') == issuer.trim_end_matches('/'))
    {
        Ok(vec![issuer.to_owned()])
    } else {
        Err(oauth::OAuthRequestError::Rejected(
            "the retained authorization server is no longer advertised".into(),
        ))
    }
}

async fn resolve_authorization_server(
    oauth_rt: &OAuthRuntime,
    client: &reqwest::Client,
    prm: &oauth::ProtectedResourceMetadata,
    lookup: RegistrationLookup<'_>,
    retained_issuer: Option<(&str, oauth::IssuerTrust)>,
    accept_registration: impl Fn(&Registration) -> bool,
) -> Result<(oauth::AuthServerMetadata, Option<Registration>), oauth::OAuthRequestError> {
    let store = oauth_rt.store();
    let issuers = authorization_servers_for_lookup(prm, retained_issuer.map(|(issuer, _)| issuer))?;
    let mut fallback: Option<oauth::AuthServerMetadata> = None;
    let mut errors = Vec::new();
    for issuer in issuers {
        let metadata = match oauth::fetch_auth_server_metadata(
            client,
            &issuer,
            retained_issuer.map_or(oauth::IssuerTrust::ResourceAdvertised, |(_, trust)| trust),
        )
        .await
        {
            Ok(metadata) => metadata,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let registration = match lookup {
            RegistrationLookup::Shared => store
                .registration(&metadata.issuer)
                .await
                .map_err(oauth::OAuthRequestError::Transport)?
                .map(Registration::Shared),
            RegistrationLookup::Loopback(uri) => store
                .loopback_registration(&metadata.issuer, uri)
                .await
                .map_err(oauth::OAuthRequestError::Transport)?
                .map(Registration::Loopback),
            RegistrationLookup::Bound(record)
                if record.credentials.auth_server == metadata.issuer =>
            {
                Some(Registration::Loopback(record.clone()))
            }
            RegistrationLookup::Bound(_) => continue,
        };
        if let Some(registration) = registration.filter(&accept_registration) {
            return Ok((metadata, Some(registration)));
        }
        if fallback.as_ref().is_none_or(|prior| {
            matches!(lookup, RegistrationLookup::Loopback(_))
                && prior.registration_endpoint.is_none()
                && metadata.registration_endpoint.is_some()
        }) {
            fallback = Some(metadata);
        }
    }
    if matches!(lookup, RegistrationLookup::Bound(_)) && errors.is_empty() {
        return Err(oauth::OAuthRequestError::Rejected(
            "the authorization server registered for this refresh grant is no longer advertised"
                .into(),
        ));
    }
    match fallback {
        Some(metadata) => Ok((metadata, None)),
        None => Err(oauth::OAuthRequestError::metadata_failure(
            "no usable authorization server among those advertised",
            &errors,
        )),
    }
}

/// Refresh through the ordinary OAuth flow, preserving challenge-based discovery.
async fn oauth_refresh(
    oauth_rt: &OAuthRuntime,
    name: &str,
    url: &str,
    www_authenticate: Option<&str>,
    token: &OAuthTokenRecord,
    config: Option<&McpServerConfig>,
) -> Result<OAuthBearer, RefreshFailure> {
    let required = config.and_then(required_sign_in);
    let eligible = |record: &OAuthTokenWrite| {
        record.server_name == name
            && required.map_or_else(
                || record.gmail_desktop_binding.is_none(),
                |config| matches_required_grant(config, url, record),
            )
    };
    if !eligible(&token.token) {
        return Err(RefreshFailure::Rejected(
            "stored grant no longer matches configured OAuth".into(),
        ));
    }
    let desktop = if token.token.gmail_desktop_binding.is_some() {
        Some(
            config
                .and_then(|config| oauth_rt.gmail_desktop_dispatch(name, config))
                .ok_or_else(|| {
                    RefreshFailure::Rejected("Gmail Desktop client binding changed".into())
                })?,
        )
    } else {
        None
    };
    let unpersisted = {
        let mut pending = oauth_rt.unpersisted_refresh_tokens.lock().unwrap();
        match pending.get(name) {
            Some(refresh) if refresh.predecessor == token.grant_id => Some(refresh.clone()),
            _ => {
                pending.remove(name);
                None
            }
        }
    };
    let allow_expired_rotation = unpersisted
        .as_ref()
        .is_some_and(|refresh| refresh.token.refresh_token.is_some());
    let refresh = if let Some(refresh) = unpersisted {
        refresh
    } else if let Some(guard) = &desktop {
        let credential = guard.credential().ok_or_else(|| {
            RefreshFailure::Rejected("Gmail Desktop client binding changed".into())
        })?;
        exchange_desktop_refresh(token, &credential).await?
    } else {
        exchange_refresh(
            oauth_rt,
            token,
            RefreshRoute::Discover {
                url,
                www_authenticate,
                require_saved_public_client: required.is_some(),
            },
        )
        .await?
    };
    if !eligible(&refresh.token)
        || (required.is_some()
            && !allow_expired_rotation
            && refresh.token.expires_at <= oauth::now_unix())
    {
        return Err(RefreshFailure::Rejected(
            "refreshed grant does not match configured OAuth".into(),
        ));
    }
    let refreshable = refresh.token.refresh_token.is_some();
    oauth_rt.retain_refresh(name, &refresh);
    let bearer = oauth_rt.persist_refreshed_token(refresh, desktop).await?;
    if required.is_some() && !bearer.is_unexpired() {
        return Err(if refreshable {
            RefreshFailure::Transient(
                "Saved rotated OAuth token needs another refresh".into(),
                Duration::ZERO,
            )
        } else {
            RefreshFailure::Rejected("Refreshed OAuth bearer has expired".into())
        });
    }
    Ok(bearer)
}

async fn exchange_desktop_refresh(
    record: &OAuthTokenRecord,
    credential: &gmail_desktop::Credential,
) -> Result<PendingTokenRefresh, RefreshFailure> {
    let token = &record.token;
    let (Some(target), Some(refresh_token)) = (&token.refresh_target, &token.refresh_token) else {
        return Err(RefreshFailure::Rejected(
            "Gmail Desktop grant is not refreshable".into(),
        ));
    };
    let response =
        oauth::refresh_gmail_desktop_grant(&target.client_id, credential.secret(), refresh_token)
            .await
            .map_err(token_refresh_failure)?;
    if !response.exact_scope_encoding {
        return Err(RefreshFailure::Rejected(
            "Gmail Desktop returned invalid OAuth scopes".into(),
        ));
    }
    Ok(PendingTokenRefresh {
        broker: None,
        exact_scope_encoding: response.exact_scope_encoding,
        predecessor: record.grant_id,
        token: OAuthTokenWrite {
            consent_request: None,
            scope_observation: response.scope_observation,
            access_token: response.access_token,
            refresh_token: response
                .refresh_token
                .or_else(|| Some(refresh_token.clone())),
            scopes: response.scopes.unwrap_or_else(|| token.scopes.clone()),
            expires_at: response.expires_at,
            ..token.clone()
        },
    })
}

fn token_refresh_failure(error: oauth::OAuthRequestError) -> RefreshFailure {
    match error {
        oauth::OAuthRequestError::Rejected(detail) => RefreshFailure::Rejected(detail),
        oauth::OAuthRequestError::Permanent(detail) => RefreshFailure::Permanent(detail),
        oauth::OAuthRequestError::AmbiguousLegacyChallenge => {
            RefreshFailure::Permanent(error.to_string())
        }
        oauth::OAuthRequestError::Transport(detail) => {
            RefreshFailure::Transient(detail, Duration::ZERO)
        }
        oauth::OAuthRequestError::Retryable { detail, minimum } => {
            RefreshFailure::Transient(detail, minimum)
        }
    }
}

enum RefreshRoute<'a> {
    Discover {
        url: &'a str,
        www_authenticate: Option<&'a str>,
        require_saved_public_client: bool,
    },
    Pinned {
        guard: &'a NativeDispatchGuard,
        require_public_client: bool,
        broker_registration: Option<&'a OAuthRegistrationRecord>,
    },
}

async fn discover_refresh_target(
    oauth_rt: &OAuthRuntime,
    client: &reqwest::Client,
    url: &str,
    www_authenticate: Option<&str>,
    bound: Option<&LoopbackRegistration>,
) -> Result<(McpOAuthRefreshTarget, OAuthRegistrationRecord), RefreshFailure> {
    let challenge = www_authenticate
        .map(oauth::parse_bearer_challenge)
        .unwrap_or_default();
    let prm = oauth::fetch_protected_resource_metadata(client, url, &challenge)
        .await
        .map_err(RefreshFailure::metadata)?;
    let lookup = bound.map_or(RegistrationLookup::Shared, RegistrationLookup::Bound);
    let (metadata, registration) =
        resolve_authorization_server(oauth_rt, client, &prm, lookup, None, |_| true)
            .await
            .map_err(|error| match error {
                oauth::OAuthRequestError::Rejected(detail) => RefreshFailure::Rejected(detail),
                error @ (oauth::OAuthRequestError::Transport(_)
                | oauth::OAuthRequestError::Permanent(_)
                | oauth::OAuthRequestError::AmbiguousLegacyChallenge
                | oauth::OAuthRequestError::Retryable { .. }) => RefreshFailure::metadata(error),
            })?;
    let registration = registration.ok_or_else(|| {
        // Without a client identity the grant can never succeed; treat as
        // a rejection so the dead token is discarded and a fresh flow
        // (which registers a client) takes over.
        RefreshFailure::Rejected("no client registration for the authorization server".into())
    })?;
    let credentials = registration.credentials().clone();
    Ok((
        McpOAuthRefreshTarget {
            issuer: metadata.issuer,
            token_endpoint: metadata.token_endpoint,
            client_id: credentials.client_id.clone(),
        },
        credentials,
    ))
}

#[allow(clippy::too_many_lines)]
async fn exchange_refresh(
    oauth_rt: &OAuthRuntime,
    token: &OAuthTokenRecord,
    route: RefreshRoute<'_>,
) -> Result<PendingTokenRefresh, RefreshFailure> {
    let predecessor = token.grant_id;
    let token = &token.token;
    if token.gmail_desktop_binding.is_some() {
        return Err(RefreshFailure::Rejected(
            "Gmail Desktop grant cannot use ordinary OAuth refresh".into(),
        ));
    }
    let Some(refresh_token) = token.refresh_token.clone() else {
        return Err(RefreshFailure::Rejected(
            "stored token has no refresh token".to_string(),
        ));
    };
    let is_broker = matches!(
        route,
        RefreshRoute::Pinned {
            broker_registration: Some(_),
            ..
        }
    );
    let client = match route {
        RefreshRoute::Pinned {
            broker_registration: Some(_),
            ..
        } => oauth::broker_oauth_http_client(),
        RefreshRoute::Pinned {
            broker_registration: None,
            ..
        } => oauth::pinned_oauth_http_client(),
        RefreshRoute::Discover { .. } => oauth::oauth_http_client(),
    }
    .map_err(RefreshFailure::Permanent)?;
    let bound = match token.loopback_registration_id {
        Some(id) => Some(
            oauth_rt
                .store()
                .loopback_registration_by_id(id)
                .await
                .map_err(|error| RefreshFailure::Transient(error, Duration::ZERO))?,
        ),
        None => None,
    };
    let (target, registration) = match route {
        RefreshRoute::Pinned {
            guard,
            require_public_client,
            broker_registration,
        } => {
            let unavailable =
                || RefreshFailure::Permanent("Pinned OAuth refresh target is unavailable".into());
            let target = token.refresh_target.as_ref().ok_or_else(unavailable)?;
            let registration = if let Some(record) = bound {
                Some(record.credentials)
            } else {
                oauth_rt
                    .store()
                    .registration(&target.issuer)
                    .await
                    .map_err(|error| RefreshFailure::Transient(error, Duration::ZERO))?
            }
            .filter(|record| {
                record.auth_server == target.issuer
                    && record.client_id == target.client_id
                    && (!require_public_client || public_client(record))
                    && broker_registration.is_none_or(|expected| expected == record)
            })
            .ok_or_else(unavailable)?;
            match guard.check_current().await {
                Ok(true) => {}
                Ok(false) => return Err(unavailable()),
                Err(NativeEligibilityStoreUnavailable) => {
                    return Err(RefreshFailure::Transient(
                        "Pinned native MCP OAuth eligibility store is unavailable".into(),
                        Duration::ZERO,
                    ));
                }
            }
            (target.clone(), registration)
        }
        RefreshRoute::Discover {
            url,
            www_authenticate,
            require_saved_public_client,
        } => {
            let (target, registration) =
                discover_refresh_target(oauth_rt, &client, url, www_authenticate, bound.as_ref())
                    .await?;
            if require_saved_public_client
                && (token.refresh_target.as_ref() != Some(&target) || !public_client(&registration))
            {
                return Err(RefreshFailure::Rejected(
                    "OAuth refresh client or endpoint changed".into(),
                ));
            }
            (target, registration)
        }
    };
    let response = oauth::refresh_grant_with_policy(
        &client,
        &target.token_endpoint,
        &registration,
        &refresh_token,
        &token.resource,
        is_broker,
    )
    .await
    .map_err(token_refresh_failure)?;

    Ok(PendingTokenRefresh {
        broker: None,
        exact_scope_encoding: response.exact_scope_encoding,
        predecessor,
        token: OAuthTokenWrite {
            consent_request: None,
            scope_observation: response.scope_observation,
            gmail_desktop_binding: None,
            server_name: token.server_name.clone(),
            refresh_target: token
                .refresh_target
                .as_ref()
                .filter(|saved| **saved == target)
                .cloned(),
            loopback_registration_id: token.loopback_registration_id,
            resource: token.resource.clone(),
            scopes: response.scopes.unwrap_or_else(|| token.scopes.clone()),
            access_token: response.access_token,
            refresh_token: response.refresh_token.or(Some(refresh_token)),
            expires_at: response.expires_at,
        },
    })
}

fn public_client(registration: &OAuthRegistrationRecord) -> bool {
    registration.client_secret.is_none() && registration.token_endpoint_auth_method == "none"
}

/// Resolve the OAuth client identity for an authorization server (REQ-MCP-010):
/// reuse a cached client whose registered `redirect_uri` still matches the
/// resolved redirect URI or resolve a new client through the configured ID or
/// dynamic registration (REQ-MCP-020). A dynamically registered loopback
/// client requires an exact cached URI match.
async fn acquire_client_registration(
    oauth_rt: &OAuthRuntime,
    client: &reqwest::Client,
    name: &str,
    metadata: &oauth::AuthServerMetadata,
    cached: Option<Registration>,
    config: Option<&OAuthConfig>,
    redirect_uri: &str,
) -> Result<Registration, String> {
    let cached = match cached {
        Some(Registration::Shared(record)) => Some(record),
        Some(loopback @ Registration::Loopback(_)) => return Ok(loopback),
        Some(Registration::GmailDesktop(_)) => {
            return Err("Gmail Desktop is not a shared registration".into());
        }
        None => None,
    };
    let client_id = config.and_then(|oauth| oauth.client_id.as_deref());
    let dynamic_loopback =
        client_id.is_none() && config.is_some_and(|oauth| oauth.callback.is_some());
    if let Some(cached) = &cached {
        // Reuse a cached registration only if it still matches the current
        // client identity and redirect. A changed pre-configured client_id
        // (the config was re-keyed) must replace the stale row, not authorize
        // against the old app forever (the registration is keyed by issuer, so
        // the client_id is not in the key).
        let client_matches = client_id.is_none_or(|id| id == cached.client_id);
        let redirect_matches = cached
            .redirect_uri
            .as_deref()
            .is_none_or(|registered| registered == redirect_uri);
        if client_matches
            && redirect_matches
            && config.is_none_or(|oauth| !oauth.require_sign_in || public_client(cached))
        {
            return Ok(Registration::Shared(cached.clone()));
        }
    }

    // A pre-configured client identity is seeded — discovery has resolved the
    // issuer the config could not name (REQ-MCP-010, preferred over DCR).
    // Reached when there is no cached row or the cached one no longer matches
    // the configured client_id; the upsert (keyed by issuer) replaces a stale
    // registration. The redirect is registered out of band by the operator, so
    // it is left unknown and not compared (REQ-MCP-020). Public client: no
    // secret, so the token endpoint uses `none` client authentication (PKCE).
    if let Some(client_id) = client_id {
        let registration = OAuthRegistrationRecord {
            auth_server: metadata.issuer.clone(),
            client_id: client_id.to_string(),
            client_secret: None,
            token_endpoint_auth_method: "none".to_string(),
            redirect_uri: None,
        };
        oauth_rt.store().upsert_registration(&registration).await?;
        tracing::info!(
            server = %name,
            "Seeded pre-configured OAuth client (authorization server disables DCR)"
        );
        return Ok(Registration::Shared(registration));
    }

    let Some(endpoint) = metadata.registration_endpoint.clone() else {
        return match cached {
            Some(cached) if !dynamic_loopback => {
                tracing::warn!(
                    server = %name,
                    "OAuth redirect base changed but the authorization server advertises no \
                     registration endpoint; reusing the existing client (its registered \
                     redirect_uri may no longer match)"
                );
                Ok(Registration::Shared(cached))
            }
            _ => Err(
                "The authorization server has no matching client registration for Phoenix and does not \
                 advertise a registration endpoint (RFC 7591); configure a pre-registered OAuth \
                 client for it".into(),
            ),
        };
    };

    let registration =
        oauth::register_client(client, metadata, &endpoint, redirect_uri, dynamic_loopback).await?;
    if dynamic_loopback {
        let record = oauth_rt
            .store()
            .retain_loopback_registration(&registration)
            .await?;
        return Ok(Registration::Loopback(record));
    }
    oauth_rt.store().upsert_registration(&registration).await?;
    if cached.is_some() {
        tracing::info!(
            server = %name,
            "Re-registered OAuth client after a redirect base change"
        );
    } else {
        tracing::info!(
            server = %name,
            "Registered OAuth client via dynamic client registration"
        );
    }
    Ok(Registration::Shared(registration))
}

/// Run discovery → client identity → PKCE for an HTTP server that needs the
/// operator's authorization, park the pending flow, and surface its URL
/// (REQ-MCP-009..011, REQ-MCP-013). `extra_scopes` carries prior grants for a
/// step-up union; `claim` keeps callers parked until re-authorization
/// completes (it is released on every failure path by drop).
/// Extract the query string (including the leading `?`) from an HTTP request's
/// first line — e.g. `GET /callback?code=x&state=y HTTP/1.1` yields
/// `?code=x&state=y`. Empty when the target has no query. The bytes are
/// forwarded verbatim to Phoenix's real callback route, so the percent-encoding
/// the authorization server produced is preserved.
fn callback_request_query(request: &str) -> String {
    let target = request
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .unwrap_or("");
    target
        .split_once('?')
        .map(|(_, query)| format!("?{query}"))
        .unwrap_or_default()
}

/// Bind the callback's literal IP, or both loopback families for `localhost`
/// (REQ-MCP-020). Returns every requested address that bound; errs if none did.
/// A few short retries
/// absorb the brief window where a just-aborted prior listener is still
/// releasing the port.
async fn bind_loopback_listeners(
    callback: &LoopbackCallback,
) -> std::io::Result<Vec<tokio::net::TcpListener>> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    let port = callback.port();
    let ipv4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let ipv6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let addresses = match callback.url().host_str() {
        Some("127.0.0.1") => vec![ipv4],
        Some("[::1]") => vec![ipv6],
        _ => vec![ipv4, ipv6],
    };
    let mut last_err = None;
    for attempt in 0..5 {
        let mut bound = Vec::new();
        for ip in &addresses {
            match tokio::net::TcpListener::bind((*ip, port)).await {
                Ok(listener) => bound.push(listener),
                // An IPv6-less host (or vice versa) is fine as long as the
                // other family bound; only a total failure is fatal.
                Err(e) => last_err = Some(e),
            }
        }
        if !bound.is_empty() {
            return Ok(bound);
        }
        if attempt < 4 {
            phoenix_time::timer::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    Err(last_err
        .unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::AddrInUse, "no loopback bound")))
}

/// Bounce the authorization server's callbacks (arriving on the pre-bound
/// loopback `listeners`) to Phoenix's real callback route under `target_base`
/// (REQ-MCP-020). Accepts in a loop so a retry after a failed token exchange —
/// which leaves the flow pending — is still received, until the flow resolves
/// (the listener is aborted) or the local sign-in window expires.
async fn run_loopback_redirect(
    server: String,
    listeners: Vec<tokio::net::TcpListener>,
    target_base: String,
    state_nonce: String,
) {
    let mut completion_deadline = None;
    let deadline = phoenix_time::timer::Instant::now() + std::time::Duration::from_secs(25 * 60);
    loop {
        let remaining = deadline.saturating_duration_since(phoenix_time::timer::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let accepts = listeners
            .iter()
            .map(|l| Box::pin(l.accept()))
            .collect::<Vec<_>>();
        match phoenix_time::timer::timeout(remaining, futures::future::select_all(accepts)).await {
            Ok((Ok((stream, _)), _, _)) => {
                if phoenix_time::timer::timeout(
                    std::time::Duration::from_secs(5),
                    bounce_loopback_callback(stream, &target_base, &state_nonce),
                )
                .await
                    == Ok(true)
                {
                    completion_deadline = Some(
                        phoenix_time::timer::Instant::now() + std::time::Duration::from_secs(30),
                    );
                }
            }
            Ok((Err(e), _, _)) => {
                tracing::warn!(server = %server, "OAuth loopback accept failed: {e}");
                // Retry readiness errors on the same sockets. In particular,
                // descriptor exhaustion/aborted connections must not discard
                // both address families or extend the authorization window.
                if !wait_for_loopback_retry(deadline).await {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    drop(listeners);
    if let Some(deadline) = completion_deadline {
        phoenix_time::timer::sleep_until(deadline).await;
    }
}

async fn wait_for_loopback_retry(deadline: phoenix_time::timer::Instant) -> bool {
    let remaining = deadline.saturating_duration_since(phoenix_time::timer::Instant::now());
    if remaining.is_zero() {
        return false;
    }
    phoenix_time::timer::sleep(remaining.min(std::time::Duration::from_millis(500))).await;
    phoenix_time::timer::Instant::now() < deadline
}

/// Read one callback request off `stream` and reply `302` to Phoenix's real
/// callback route, forwarding the query verbatim.
async fn bounce_loopback_callback(
    mut stream: tokio::net::TcpStream,
    target_base: &str,
    state_nonce: &str,
) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut buf = vec![0u8; 8192];
    let Ok(Ok(n)) =
        phoenix_time::timer::timeout(std::time::Duration::from_secs(5), stream.read(&mut buf))
            .await
    else {
        return false;
    };
    let request = String::from_utf8_lossy(&buf[..n]);
    let query = callback_request_query(&request);
    let location = format!(
        "{}/api/mcp/oauth/callback{}",
        target_base.trim_end_matches('/'),
        query
    );
    let body = "<!DOCTYPE html><html><body><p>Completing authorization, \
                returning to Phoenix…</p></body></html>";
    let response = format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.flush().await;
    tracing::debug!("OAuth loopback callback bounced to Phoenix");
    reqwest::Url::parse(&format!("http://localhost/{query}")).is_ok_and(|url| {
        let mut states = url.query_pairs().filter(|(key, _)| key == "state");
        states.next().is_some_and(|(_, value)| value == state_nonce) && states.next().is_none()
    })
}

#[allow(clippy::too_many_lines)] // One ordered sequence: discover, acquire client, bind callback, publish.
async fn begin_oauth_flow(
    oauth_rt: &OAuthRuntime,
    pending_oauth_urls: &Arc<RwLock<HashMap<String, String>>>,
    name: &str,
    entry: &McpServerConfig,
    www_authenticate: Option<&str>,
    extra_scopes: Vec<String>,
) -> Result<String, oauth::OAuthRequestError> {
    if let Some(error) = oauth_rt
        .store()
        .token(name)
        .await
        .map_err(oauth::OAuthRequestError::Permanent)?
        .and_then(|saved| saved_desktop_blocks_ordinary_restore(&saved.token))
    {
        return Err(oauth::OAuthRequestError::Permanent(error.into()));
    }
    let (flow, auth_url) =
        prepare_oauth_flow(oauth_rt, name, entry, www_authenticate, extra_scopes, None).await?;
    publish_oauth_flow(oauth_rt, name, flow).await?;
    pending_oauth_urls
        .write()
        .await
        .insert(name.to_string(), auth_url.clone());
    #[cfg(test)]
    oauth_rt
        .pending_publications
        .send_modify(|version| *version += 1);
    tracing::info!(server = %name, "MCP server requires OAuth authorization; waiting for the operator");
    Ok(auth_url)
}

struct RetainedOAuthRequest {
    issuer: Option<String>,
    scope_request: RetainedScopeRequest,
    loopback_registration_id: Option<i64>,
}

enum RetainedScopeRequest {
    Explicit {
        scopes: Vec<String>,
        source: ConsentSource,
    },
    Discover,
}

fn matches_retained_oauth_registration(
    cached: &Registration,
    retained: &RetainedOAuthRequest,
    configured: Option<&OAuthConfig>,
    redirect_uri: &str,
) -> bool {
    let credentials = cached.credentials();
    cached.loopback_id() == retained.loopback_registration_id
        && credentials
            .redirect_uri
            .as_deref()
            .is_none_or(|uri| uri == redirect_uri)
        && configured.is_none_or(|config| {
            config
                .client_id
                .as_ref()
                .is_none_or(|id| id == &credentials.client_id)
                && (!config.require_sign_in || public_client(credentials))
        })
}

fn ordinary_oauth_scopes(
    configured: Option<&OAuthConfig>,
    challenge: &HashMap<String, String>,
    advertised: Vec<String>,
    prior: &[String],
) -> (Vec<String>, ConsentSource) {
    let mut scopes = configured.map_or_else(Vec::new, |oauth| oauth.scopes.clone());
    let configured = !scopes.is_empty();
    let before_challenge = scopes.len();
    extend_unique(
        &mut scopes,
        challenge
            .get("scope")
            .into_iter()
            .flat_map(|scope| scope.split_whitespace()),
    );
    let challenge = scopes.len() > before_challenge;
    let metadata = scopes.is_empty() && !advertised.is_empty();
    if scopes.is_empty() {
        scopes = advertised;
    }
    let before_prior = scopes.len();
    extend_unique(&mut scopes, prior.iter().map(String::as_str));
    let prior = scopes.len() > before_prior;
    (
        scopes,
        ConsentSource::Ordinary {
            configured,
            challenge,
            metadata,
            prior,
        },
    )
}

async fn ready_resource_metadata_challenge(
    url: &str,
    strict: bool,
) -> Result<Option<HashMap<String, String>>, oauth::OAuthRequestError> {
    let client = oauth::pinned_oauth_http_client().map_err(oauth::OAuthRequestError::Permanent)?;
    let response = client.post(url)
        .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
        .json(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": initialize_params(http::STREAMABLE_HTTP_VERSION, serde_json::json!({}))}))
        .send().await.ok();
    let Some(response) =
        response.filter(|response| response.status() == reqwest::StatusCode::UNAUTHORIZED)
    else {
        return Ok(None);
    };
    let mut values = response
        .headers()
        .get_all(reqwest::header::WWW_AUTHENTICATE)
        .iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let challenge = if strict {
        let ambiguous = oauth::OAuthRequestError::AmbiguousLegacyChallenge;
        if values.next().is_some() {
            return Err(ambiguous);
        }
        oauth::exact_legacy_bearer_challenge(
            value
                .to_str()
                .map_err(|_| oauth::OAuthRequestError::AmbiguousLegacyChallenge)?,
        )
        .ok_or(ambiguous)?
    } else {
        let Ok(value) = value.to_str() else {
            return Ok(None);
        };
        oauth::parse_bearer_challenge(value)
    };
    Ok((strict || challenge.contains_key("resource_metadata")).then_some(challenge))
}

async fn discover_oauth_resource_metadata(
    client: &reqwest::Client,
    url: &str,
    challenge: &mut HashMap<String, String>,
    retained: Option<&RetainedOAuthRequest>,
    bound_legacy_proxy: bool,
) -> Result<oauth::ProtectedResourceMetadata, oauth::OAuthRequestError> {
    use oauth::ResourceMetadataDiscovery::{AdvertisedOnly, AllowOriginFallback, BoundLegacyProxy};
    let strict = retained
        .is_some_and(|request| matches!(request.scope_request, RetainedScopeRequest::Discover));
    let issuer_retained = retained.is_some_and(|request| request.issuer.is_some());
    let discovery = if bound_legacy_proxy {
        BoundLegacyProxy
    } else if issuer_retained || strict {
        AdvertisedOnly
    } else {
        AllowOriginFallback
    };
    match oauth::discover_protected_resource_metadata(client, url, challenge, discovery).await {
        Err(error) if retained.is_some() => {
            if bound_legacy_proxy && matches!(error, oauth::OAuthRequestError::Rejected(_)) {
                return Err(error);
            }
            match ready_resource_metadata_challenge(url, strict).await? {
                Some(discovered) if discovered.contains_key("resource_metadata") => {
                    let prm = oauth::discover_protected_resource_metadata(
                        client,
                        url,
                        &discovered,
                        discovery,
                    )
                    .await?;
                    if strict {
                        *challenge = discovered;
                    }
                    Ok(prm)
                }
                discovered if strict && !bound_legacy_proxy && !issuer_retained => {
                    if let Some(discovered) = discovered {
                        *challenge = discovered;
                    }
                    oauth::discover_protected_resource_metadata(
                        client,
                        url,
                        challenge,
                        AllowOriginFallback,
                    )
                    .await
                }
                Some(_) | None => Err(error),
            }
        }
        result => result,
    }
}

fn observe_effective_consent_scope(url: &str, intended: &[String]) -> EffectiveScopeV1 {
    let Ok(url) = reqwest::Url::parse(url) else {
        return EffectiveScopeV1::Unproven;
    };
    let mut scopes = url
        .query_pairs()
        .filter(|(key, _)| key.eq_ignore_ascii_case("scope"));
    match (scopes.next(), scopes.next()) {
        (None, None) if intended.is_empty() => EffectiveScopeV1::Omitted,
        (Some((key, value)), None)
            if key == "scope"
                && !intended.is_empty()
                && oauth::exact_scope_evidence(&value)
                && value.split(' ').eq(intended.iter().map(String::as_str)) =>
        {
            EffectiveScopeV1::Explicit(value.into_owned())
        }
        _ => EffectiveScopeV1::Unproven,
    }
}

#[allow(clippy::too_many_lines)]
async fn prepare_oauth_flow(
    oauth_rt: &OAuthRuntime,
    name: &str,
    entry: &McpServerConfig,
    www_authenticate: Option<&str>,
    extra_scopes: Vec<String>,
    retained: Option<RetainedOAuthRequest>,
) -> Result<(PendingAuthFlow, String), oauth::OAuthRequestError> {
    let Some(url) = oauth_resource_url(entry) else {
        return Err(oauth::OAuthRequestError::Permanent(
            "server is not OAuth-eligible".into(),
        ));
    };
    let configured_oauth = oauth_config(entry);
    let loopback_callback = configured_oauth.and_then(|oauth| oauth.callback.as_ref());
    let redirect_uri = match loopback_callback {
        Some(callback) => callback.0.clone(),
        None => oauth_rt.redirect_uri().ok_or_else(|| {
            oauth::OAuthRequestError::Permanent(
                "OAuth redirect base not configured (server address unknown)".into(),
            )
        })?,
    };
    let desktop = gmail_desktop_mode(entry) != GmailDesktopMode::Off;
    let legacy_proxy = retained
        .as_ref()
        .filter(|request| matches!(request.scope_request, RetainedScopeRequest::Discover))
        .and(configured_oauth)
        .and_then(|config| config.legacy_google_identity_proxy.as_deref());
    let client = if desktop {
        oauth::gmail_desktop_token_client()?
    } else if legacy_proxy.is_some() {
        oauth::pinned_oauth_http_client().map_err(oauth::OAuthRequestError::Permanent)?
    } else {
        oauth::oauth_http_client().map_err(oauth::OAuthRequestError::Permanent)?
    };
    let mut challenge = www_authenticate
        .map(oauth::parse_bearer_challenge)
        .unwrap_or_default();
    let (metadata, registration, scopes, consent_source) = if desktop {
        let unavailable = || {
            oauth::OAuthRequestError::Permanent("Gmail Desktop client is unavailable; check the protected user configuration and reload".into())
        };
        let (id, _, scopes) = configured_gmail_desktop(entry).ok_or_else(unavailable)?;
        if !oauth_rt
            .gmail_desktop_dispatch(name, entry)
            .is_some_and(|guard| guard.is_current())
        {
            return Err(unavailable());
        }
        oauth::fetch_gmail_desktop_resource_metadata(&client, &challenge).await?;
        let metadata = oauth::fetch_gmail_desktop_auth_metadata(&client).await?;
        let registration = Registration::GmailDesktop(OAuthRegistrationRecord {
            auth_server: gmail_desktop::ISSUER.into(),
            client_id: id.into(),
            client_secret: None,
            token_endpoint_auth_method: "client_secret_post".into(),
            redirect_uri: None,
        });
        (
            metadata,
            registration,
            match retained.as_ref().map(|request| &request.scope_request) {
                Some(RetainedScopeRequest::Explicit { scopes, .. }) => scopes.clone(),
                Some(RetainedScopeRequest::Discover) | None => scopes.to_vec(),
            },
            match retained.as_ref().map(|request| &request.scope_request) {
                Some(RetainedScopeRequest::Explicit { source, .. }) => *source,
                Some(RetainedScopeRequest::Discover) | None => ConsentSource::DesktopConfiguration,
            },
        )
    } else {
        let prm = discover_oauth_resource_metadata(
            &client,
            url,
            &mut challenge,
            retained.as_ref(),
            legacy_proxy.is_some(),
        )
        .await?;
        if legacy_proxy.is_some_and(|proxy| !prm.authorization_servers.contains(&proxy.issuer)) {
            return Err(oauth::OAuthRequestError::Rejected(
                "The configured legacy OAuth proxy is not advertised for the resource".into(),
            ));
        }
        let bound = if let Some(id) = retained
            .as_ref()
            .and_then(|request| request.loopback_registration_id)
        {
            Some(
                oauth_rt
                    .store()
                    .loopback_registration_by_id(id)
                    .await
                    .map_err(oauth::OAuthRequestError::Permanent)?,
            )
        } else {
            None
        };
        let lookup = if let Some(bound) = &bound {
            RegistrationLookup::Bound(bound)
        } else {
            match configured_oauth {
                Some(config) if config.client_id.is_none() && config.callback.is_some() => {
                    RegistrationLookup::Loopback(&redirect_uri)
                }
                _ => RegistrationLookup::Shared,
            }
        };
        let (metadata, cached_registration) = resolve_authorization_server(
            oauth_rt,
            &client,
            &prm,
            lookup,
            retained
                .as_ref()
                .and_then(|request| request.issuer.as_deref())
                .map(|issuer| (issuer, oauth::IssuerTrust::Strict))
                .or_else(|| {
                    legacy_proxy.map(|proxy| (proxy.issuer.as_str(), oauth::IssuerTrust::Exact))
                }),
            |cached| {
                retained.as_ref().is_none_or(|retained| {
                    matches_retained_oauth_registration(
                        cached,
                        retained,
                        configured_oauth,
                        &redirect_uri,
                    )
                })
            },
        )
        .await?;

        let registration = if retained.is_some() {
            cached_registration.ok_or_else(|| {
                oauth::OAuthRequestError::Permanent(
                    "No existing OAuth client registration matches this connection".into(),
                )
            })?
        } else {
            acquire_client_registration(
                oauth_rt,
                &client,
                name,
                &metadata,
                cached_registration,
                configured_oauth,
                &redirect_uri,
            )
            .await
            .map_err(oauth::OAuthRequestError::Permanent)?
        };
        if legacy_proxy.is_some_and(|proxy| !proxy.matches(&metadata, registration.credentials())) {
            return Err(oauth::OAuthRequestError::Rejected(
                "The configured legacy OAuth proxy does not match discovery and registration"
                    .into(),
            ));
        }
        let (scopes, consent_source) = match retained.as_ref().map(|request| &request.scope_request)
        {
            Some(RetainedScopeRequest::Explicit { scopes, source }) => (scopes.clone(), *source),
            Some(RetainedScopeRequest::Discover) | None => ordinary_oauth_scopes(
                configured_oauth,
                &challenge,
                prm.scopes_supported,
                &extra_scopes,
            ),
        };
        (metadata, registration, scopes, consent_source)
    };

    let pkce = oauth::generate_pkce();
    let state_nonce = oauth::generate_state_nonce();
    let resource = oauth::canonical_resource(url);
    let mut auth_url = oauth::build_authorization_url(
        &metadata,
        registration.credentials(),
        &redirect_uri,
        &state_nonce,
        &pkce.challenge,
        &resource,
        &scopes,
    )
    .map_err(oauth::OAuthRequestError::Permanent)?;

    if desktop && retained.is_some() {
        let mut url = reqwest::Url::parse(&auth_url).map_err(|_| {
            oauth::OAuthRequestError::Permanent("Invalid Desktop authorization URL".into())
        })?;
        url.query_pairs_mut()
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent select_account");
        auth_url = url.to_string();
    }
    let scope = if retained
        .as_ref()
        .is_some_and(|request| matches!(request.scope_request, RetainedScopeRequest::Discover))
        && challenge
            .get("scope")
            .is_some_and(|raw| !oauth::exact_scope_evidence(raw))
    {
        EffectiveScopeV1::Unproven
    } else {
        observe_effective_consent_scope(&auth_url, &scopes)
    };
    let flow = PendingAuthFlow {
        consent_request: Some(ConsentRequestV1 {
            source: consent_source,
            scope,
        }),
        www_authenticate: www_authenticate.map(str::to_owned),
        owner: None,
        ready_reauthorization: None,
        config: entry.clone(),
        state_nonce,
        pkce_verifier: pkce.verifier,
        redirect_uri,
        token_endpoint: metadata.token_endpoint.clone(),
        issuer: metadata.issuer.clone(),
        iss_required: metadata.iss_parameter_supported,
        registration,
        resource,
        scopes,
    };
    Ok((flow, auth_url))
}

async fn publish_oauth_flow(
    oauth_rt: &OAuthRuntime,
    name: &str,
    flow: PendingAuthFlow,
) -> Result<(), oauth::OAuthRequestError> {
    let loopback_callback = oauth_config(&flow.config).and_then(|oauth| oauth.callback.as_ref());
    // Bind the loopback listener BEFORE anything is published, so a bind
    // failure (port in use) fails the flow with a clear error instead of
    // surfacing a sign-in URL whose callback can never be received. The
    // listener bounces the fixed-port callback to Phoenix's real route; the
    // server-route case needs no listener.
    if let Some(callback) = loopback_callback {
        let port = callback.port();
        let Some(base) = oauth_rt.redirect_base() else {
            return Err(oauth::OAuthRequestError::Permanent(format!(
                "MCP server '{name}': loopback OAuth callback needs Phoenix's own address to \
                 bounce to, but none is configured"
            )));
        };
        // Abort and await any prior listener for this server so the port is
        // released before we rebind it (a re-prompt during an active flow).
        let prior = oauth_rt.loopback_listeners.lock().unwrap().remove(name);
        if let Some(prior) = prior {
            prior.abort();
            let _ = prior.await;
        }
        let listeners = bind_loopback_listeners(callback).await.map_err(|e| {
            oauth::OAuthRequestError::Permanent(format!(
                "MCP server '{name}': cannot bind OAuth callback port {port} on loopback \
                 (already in use?): {e}"
            ))
        })?;
        let handle = tokio::spawn(run_loopback_redirect(
            name.to_string(),
            listeners,
            base,
            flow.state_nonce.clone(),
        ));
        oauth_rt
            .loopback_listeners
            .lock()
            .unwrap()
            .insert(name.to_string(), handle);
    }

    let attempt = flow
        .ready_reauthorization
        .as_ref()
        .map(reauthorize::ReadyReauthorization::return_id);
    let mut pending = oauth_rt.pending.lock().unwrap();
    let mut returns = oauth_rt.ready_returns.lock().unwrap();
    let previous = pending.insert(name.to_string(), flow);
    if let Some(previous) = previous.and_then(|flow| flow.ready_reauthorization) {
        returns.finish(
            name,
            previous.return_id(),
            reauthorize::ReadyReturnOutcome::Superseded,
        );
    }
    if let Some(attempt) = attempt {
        returns.publish(name, attempt);
    }
    Ok(())
}

/// An OAuth re-authorization condition on an authorized server, classified
/// from a failed call (REQ-MCP-012).
#[derive(Debug, Clone)]
pub(crate) enum OAuthRecoveryKind {
    /// 401: the access token expired or was revoked (`TokenRefreshNeeded`).
    Refresh { www_authenticate: Option<String> },
    /// 403 with an explicit `error="insufficient_scope"` challenge
    /// (`InsufficientScopeStepUp`). A plain 403 is not a step-up.
    StepUp { www_authenticate: String },
}

fn oauth_recovery_kind_parts(
    config: &McpServerConfig,
    bearer: &SharedBearer,
    error: &McpRequestError,
) -> Option<OAuthRecoveryKind> {
    let McpRequestError::Transport(transport_error) = error else {
        return None;
    };
    if !oauth_active(config, bearer) {
        return None;
    }
    match transport_error {
        TransportError::Unauthorized { www_authenticate } => Some(OAuthRecoveryKind::Refresh {
            www_authenticate: www_authenticate.clone(),
        }),
        TransportError::InsufficientScope {
            www_authenticate: Some(challenge),
        } if oauth::is_insufficient_scope_challenge(challenge) => Some(OAuthRecoveryKind::StepUp {
            www_authenticate: challenge.clone(),
        }),
        TransportError::InsufficientScope { .. }
        | TransportError::SessionExpired
        | TransportError::RetryableHttp { .. }
        | TransportError::Disconnected(_)
        | TransportError::Timeout(_)
        | TransportError::Rpc { .. }
        | TransportError::Quiescence(_)
        | TransportError::NotDispatched(_)
        | TransportError::NativeEligibilityStoreUnavailable
        | TransportError::Protocol(_) => None,
    }
}

/// Outcome of refreshing an authorized server's token mid-recovery.
enum RefreshServerOutcome {
    Refreshed(OAuthRetryPlan),
    Failed(String),
    Superseded,
    /// The refresh could not be attempted/completed for a reason that says
    /// nothing about the token (network failure to the authorization
    /// server); the token and server are kept.
    Transient(String, Duration),
    /// The grant was definitively rejected: the token was discarded and a
    /// fresh authorization flow was surfaced (`TokenRefreshFailed`).
    Reprompt(String),
}

// ---------------------------------------------------------------------------
// McpClientManager
// ---------------------------------------------------------------------------

/// Redirect fixed Gmail Desktop requests to numeric loopback in an isolated test executable.
#[cfg(feature = "gmail-desktop-test-support")]
#[doc(hidden)]
pub fn install_gmail_desktop_fixture_origin(addr: std::net::SocketAddrV4) {
    gmail_desktop::install_fixture_origin(addr);
}

/// Derive a synthetic fixture grant's binding using the real Desktop trust loader.
#[cfg(feature = "gmail-desktop-test-support")]
#[doc(hidden)]
#[must_use]
pub fn gmail_desktop_fixture_binding(path: &Path, name: &str) -> GmailDesktopBinding {
    let config = McpClientManager::read_native_mcp_config(path)
        .expect("valid fixture config")
        .remove(name)
        .expect("fixture slot");
    read_gmail_desktop(path, name, &config)
        .expect("protected Desktop fixture")
        .expect("admitted Desktop sidecar")
        .0
}

/// An operator-owned selection for one exact native OAuth login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeOAuthToolPin {
    pub endpoint: String,
    pub grant_id: McpOAuthGrantId,
    pub tools: BTreeSet<String>,
}

impl NativeOAuthToolPin {
    #[must_use]
    pub fn allows_tool(&self, tool: &str) -> bool {
        self.tools.contains(tool)
    }
}

/// Reopens the trusted policy for the provisioned Ember identity.
pub type SharedEmberPinReader = Arc<dyn Fn(&str) -> Option<Arc<NativeOAuthToolPin>> + Send + Sync>;

const SHARED_EMBER_UNAVAILABLE: &str = "EUNAVAIL: shared Ember MCP tool or grant is not available";

/// Opaque identity of one serving connection; credentials are never exposed.
#[derive(Clone)]
pub struct McpConnectionBinding {
    server_name: String,
    handle: SupervisorHandle,
    epoch: u64,
    config: McpServerConfig,
    native_grant: Option<NativeGrantPin>,
}

impl McpConnectionBinding {
    /// Identifies the connection generation behind an advertised native tool schema.
    #[must_use]
    pub fn catalog_generation(&self) -> String {
        format!("{}:{}", self.handle.incarnation, self.epoch)
    }
}

/// Owner-facing result of inspecting a native OAuth slot for Ember.
#[derive(Debug, PartialEq, Eq)]
pub enum NativeOAuthGrantReview {
    ReviewRequired(McpOAuthGrantId),
    SavedManagementIneligible(McpOAuthGrantId),
    ReauthorizationRequired,
    Unavailable,
}

/// Outcome of a completed OAuth callback, without credentials.
pub struct CompletedOAuthAuthorization {
    pub server_name: String,
    native_grant_id: Option<McpOAuthGrantId>,
    connection: OAuthCompletionConnection,
}

#[derive(Clone, Copy)]
enum OAuthCompletionConnection {
    Normal,
    ReadyReconnect,
    SavedManagement,
}

impl CompletedOAuthAuthorization {
    #[must_use]
    pub fn saved_management(&self) -> bool {
        matches!(self.connection, OAuthCompletionConnection::SavedManagement)
    }

    #[must_use]
    pub fn needs_ready_reconnect(&self) -> bool {
        matches!(self.connection, OAuthCompletionConnection::ReadyReconnect)
    }
}

/// Owns all MCP server connections.
#[derive(Clone)]
pub struct McpClientManager {
    servers: Arc<RwLock<ServerMap>>,
    /// Server names whose tools should be excluded from conversations.
    /// The servers remain connected for instant re-enable.
    disabled_servers: Arc<RwLock<std::collections::HashSet<String>>>,
    /// Serializes reload reconciliations. Two interleaved reconciliations
    /// can each classify a server against state the other is mutating
    /// (e.g. both seeing the old config of a changed server, one revoking
    /// the other's restart without replacing it); reconciliation is only
    /// meaningful against a stable target, so reloads run one at a time.
    reload_serial: Arc<tokio::sync::Mutex<()>>,
    /// Servers currently blocked on an OAuth flow: name → auth URL. Written
    /// by the native OAuth flow and by the stdio (`mcp-remote`) stderr drain;
    /// cleared when the server connects or its flow is cancelled. This is the
    /// structured `pending_auth_url` the status API serves (REQ-MCP-013).
    pending_oauth_urls: Arc<RwLock<HashMap<String, String>>>,
    removal_errors: Arc<RwLock<HashMap<String, String>>>,
    native_oauth_config_reader: Arc<std::sync::RwLock<Option<NativeOAuthConfigReader>>>,
    shared_ember_pins: Arc<OnceLock<BTreeMap<String, Arc<NativeOAuthToolPin>>>>,
    shared_ember_pin_reader: Arc<OnceLock<SharedEmberPinReader>>,
    #[cfg(test)]
    background_tasks: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    /// OAuth lifecycle state: the token/registration store, the local
    /// callback's base URL, and the pending authorization flows
    /// (REQ-MCP-009..012).
    oauth: Arc<OAuthRuntime>,
}

/// Read-side native slot authority. The stream guard must not keep its owning actor alive.
#[derive(Clone)]
struct NativeSlotAccess {
    servers: std::sync::Weak<RwLock<ServerMap>>,
    oauth: std::sync::Weak<OAuthRuntime>,
    pending_urls: Arc<RwLock<HashMap<String, String>>>,
    config_reader: Arc<std::sync::RwLock<Option<NativeOAuthConfigReader>>>,
    shared_ember_pins: Arc<OnceLock<BTreeMap<String, Arc<NativeOAuthToolPin>>>>,
    shared_ember_pin_reader: Arc<OnceLock<SharedEmberPinReader>>,
}

#[derive(Debug, Clone, Copy)]
enum NativeGrantAudience {
    Ember,
    Named,
    OwnerReplacement,
}

#[derive(Debug, Clone, Copy)]
struct NativeGrantPin {
    id: McpOAuthGrantId,
    audience: NativeGrantAudience,
}

#[derive(Clone, Copy)]
enum NativeSlotPurpose {
    Dispatch,
    Maintenance,
}

impl NativeSlotAccess {
    async fn current_slot(
        &self,
        name: &str,
        config: &McpServerConfig,
        pin: NativeGrantPin,
        incarnation: uuid::Uuid,
        epoch: u64,
        purpose: NativeSlotPurpose,
    ) -> Option<supervisor::Snapshot> {
        let (candidate, snapshot) = self
            .current_candidate_checked(name, config, incarnation, epoch, purpose, pin.audience)
            .await
            .ok()??;
        (candidate == NativeOAuthGrantCandidate::RefreshBound(pin.id)).then_some(snapshot)
    }

    async fn current_candidate_checked(
        &self,
        name: &str,
        config: &McpServerConfig,
        incarnation: uuid::Uuid,
        epoch: u64,
        purpose: NativeSlotPurpose,
        audience: NativeGrantAudience,
    ) -> Result<
        Option<(NativeOAuthGrantCandidate, supervisor::Snapshot)>,
        NativeEligibilityStoreUnavailable,
    > {
        let McpServerConfig::Http {
            url,
            auth: HttpAuth::OAuth(_),
            ..
        } = config
        else {
            return Ok(None);
        };
        let Some(oauth) = self.oauth.upgrade() else {
            return Ok(None);
        };
        let store = oauth.store();
        let resource = oauth::canonical_resource(url);
        let candidate = match (gmail_desktop_mode(config), audience) {
            (GmailDesktopMode::Off, _) => match purpose {
                NativeSlotPurpose::Dispatch => store.native_grant_candidate(name, &resource).await,
                NativeSlotPurpose::Maintenance => {
                    store.native_maintenance_candidate(name, &resource).await
                }
            },
            (
                GmailDesktopMode::Bound(binding),
                NativeGrantAudience::Ember | NativeGrantAudience::OwnerReplacement,
            ) => {
                let Some((client_id, _, scopes)) = configured_gmail_desktop(config) else {
                    return Ok(None);
                };
                if matches!(audience, NativeGrantAudience::Ember)
                    && !ember_desktop_read_only_scopes(scopes)
                {
                    return Ok(None);
                }
                let target = McpOAuthRefreshTarget {
                    issuer: gmail_desktop::ISSUER.to_owned(),
                    token_endpoint: gmail_desktop::TOKEN_ENDPOINT.to_owned(),
                    client_id: client_id.to_owned(),
                };
                let configured = store
                    .ember_desktop_candidate(name, &resource, binding, &target, scopes)
                    .await;
                match configured {
                    Ok(None) if matches!(audience, NativeGrantAudience::Ember) => {
                        match self.management_pin(name, url, config).await {
                            Some((upgrade, pin)) => store
                                .ember_desktop_candidate(
                                    name,
                                    &resource,
                                    upgrade.target(),
                                    &target,
                                    &management_scopes(),
                                )
                                .await
                                .map(|candidate| {
                                    candidate.filter(|candidate| {
                                        *candidate
                                            == NativeOAuthGrantCandidate::RefreshBound(pin.grant_id)
                                    })
                                }),
                            _ => Ok(None),
                        }
                    }
                    result => result,
                }
            }
            (GmailDesktopMode::Unavailable | GmailDesktopMode::Bound(_), _) => return Ok(None),
        };
        let snapshot = self
            .current_native_snapshot(&oauth, name, config, incarnation, epoch)
            .await;
        let Some(snapshot) = snapshot else {
            return Ok(None);
        };
        Ok(candidate
            .map_err(|_| NativeEligibilityStoreUnavailable)?
            .map(|candidate| (candidate, snapshot)))
    }

    async fn management_pin(
        &self,
        name: &str,
        url: &str,
        config: &McpServerConfig,
    ) -> Option<(
        phoenix_core::mcp_oauth_grant::GmailDesktopManagementUpgrade,
        Arc<NativeOAuthToolPin>,
    )> {
        let upgrade = gmail_desktop_management_upgrade(config)?;
        let pin = self.read_ember_pin(name)?;
        if pin.endpoint != url
            || pin.tools.is_empty()
            || !pin.tools.iter().all(|name| {
                matches!(
                    name.as_str(),
                    "search_threads"
                        | "get_thread"
                        | "get_message"
                        | "list_labels"
                        | "update_message_labels"
                        | "list_filters"
                )
            })
        {
            return None;
        }
        let reader = self.shared_ember_pin_reader.get()?.clone();
        let name = name.to_owned();
        let live = tokio::task::spawn_blocking(move || reader(&name))
            .await
            .ok()??;
        (live == pin).then_some((upgrade, pin))
    }

    fn read_ember_pin(&self, name: &str) -> Option<Arc<NativeOAuthToolPin>> {
        self.shared_ember_pins.get()?.get(name).cloned()
    }

    fn native_source_matches(
        &self,
        oauth: &OAuthRuntime,
        name: &str,
        config: &McpServerConfig,
    ) -> Option<impl Fn() -> bool + Send + Sync + 'static> {
        let reader = self.config_reader.read().unwrap().clone()?;
        let desktop_path = if matches!(gmail_desktop_mode(config), GmailDesktopMode::Bound(_)) {
            Some(oauth.gmail_desktop_config_path.get()?.clone())
        } else {
            None
        };
        let name = name.to_owned();
        let config = config.clone();
        Some(move || {
            let Some(mut current) = reader().and_then(|mut entries| entries.remove(&name)) else {
                return false;
            };
            if let Some(path) = &desktop_path {
                if gmail_desktop_mode(&current) != GmailDesktopMode::Unavailable {
                    return false;
                }
                bind_native_gmail_desktop_slot(path, &name, &mut current);
            }
            current == config
        })
    }

    async fn current_native_snapshot(
        &self,
        oauth: &OAuthRuntime,
        name: &str,
        config: &McpServerConfig,
        incarnation: uuid::Uuid,
        epoch: u64,
    ) -> Option<supervisor::Snapshot> {
        let matches_source = self.native_source_matches(oauth, name, config)?;
        if !tokio::task::spawn_blocking(matches_source)
            .await
            .unwrap_or(false)
        {
            return None;
        }
        if self.pending_urls.read().await.contains_key(name)
            || oauth
                .pending
                .lock()
                .unwrap()
                .get(name)
                .is_some_and(|flow| flow.ready_reauthorization.is_none())
        {
            return None;
        }
        let Some(servers) = self.servers.upgrade() else {
            return None;
        };
        let Some(handle) = servers.read().await.get(name).cloned() else {
            return None;
        };
        let snapshot = handle.snapshot();
        if handle.incarnation != incarnation
            || snapshot.epoch != epoch
            || !snapshot.source.trusted_native()
            || snapshot.pending_oauth_url.is_some()
            || snapshot.config != *config
        {
            return None;
        }
        Some(snapshot)
    }

    fn maintenance_guard(
        self,
        name: &str,
        config: &McpServerConfig,
        pin: NativeGrantPin,
        incarnation: uuid::Uuid,
        epoch: u64,
    ) -> NativeDispatchGuard {
        let name = Arc::<str>::from(name);
        let config = Arc::new(config.clone());
        NativeDispatchGuard {
            grant: pin.id,
            verify: Arc::new(move || {
                let access = self.clone();
                let name = Arc::clone(&name);
                let config = Arc::clone(&config);
                Box::pin(async move {
                    Ok(access
                        .current_candidate_checked(
                            &name,
                            &config,
                            incarnation,
                            epoch,
                            NativeSlotPurpose::Maintenance,
                            pin.audience,
                        )
                        .await?
                        .is_some_and(|(candidate, snapshot)| {
                            candidate == NativeOAuthGrantCandidate::RefreshBound(pin.id)
                                && matches!(
                                    snapshot.state,
                                    SupervisorState::Connecting
                                        | SupervisorState::Recovering
                                        | SupervisorState::Ready(_)
                                )
                        }))
                })
            }),
        }
    }
}

pub type NativeOAuthConfigReader =
    Arc<dyn Fn() -> Option<HashMap<String, McpServerConfig>> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum McpConfigSource {
    TrustedNativeUser,
    User,
    Other,
}

impl McpConfigSource {
    fn trusted_native(self) -> bool {
        self == Self::TrustedNativeUser
    }
}

type McpConfigEntries = Vec<(String, McpServerConfig, McpConfigSource)>;

#[derive(Clone, Copy)]
enum McpCatalog {
    Ordinary,
    User,
}

impl McpCatalog {
    fn includes(self, snapshot: &supervisor::Snapshot) -> bool {
        match self {
            Self::Ordinary => true,
            Self::User => {
                snapshot.source != McpConfigSource::Other && !snapshot.config.shares_ember_tools()
            }
        }
    }
}

const USER_CATALOG_UNAVAILABLE: &str = "EUNAVAIL: MCP server is not in the user catalog";

impl Default for McpClientManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpClientManager {
    /// Create an empty manager. Servers are connected asynchronously via
    /// `start_background_discovery`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            servers: Arc::new(RwLock::new(HashMap::new())),
            disabled_servers: Arc::new(RwLock::new(std::collections::HashSet::new())),
            reload_serial: Arc::new(tokio::sync::Mutex::new(())),
            pending_oauth_urls: Arc::new(RwLock::new(HashMap::new())),
            removal_errors: Arc::default(),
            native_oauth_config_reader: Arc::new(std::sync::RwLock::new(None)),
            shared_ember_pins: Arc::new(OnceLock::new()),
            shared_ember_pin_reader: Arc::default(),
            #[cfg(test)]
            background_tasks: Arc::new(std::sync::Mutex::new(Vec::new())),
            oauth: Arc::new(OAuthRuntime::default()),
        }
    }

    /// Configure a read-only reader for trusted native MCP server definitions.
    /// A returned config is provenance, not permission to read or expose credentials.
    ///
    /// # Panics
    /// Panics if the reader lock is poisoned.
    pub fn set_native_oauth_config_reader(&self, reader: NativeOAuthConfigReader) {
        *self.native_oauth_config_reader.write().unwrap() = Some(reader);
    }

    /// Install the startup policy of the provisioned Ember identity.
    /// Subsequent attachments keep the first projection, even if it was empty.
    pub fn install_shared_ember_pins(&self, pins: BTreeMap<String, Arc<NativeOAuthToolPin>>) {
        if self.shared_ember_pins.set(pins).is_err() {
            tracing::debug!("retaining installed shared Ember policy on manager attachment");
        }
    }

    /// Install the read-only authority check for management use; without it, a
    /// startup pin alone cannot authorize a management grant.
    pub fn install_shared_ember_pin_reader(&self, reader: SharedEmberPinReader) {
        let _ = self.shared_ember_pin_reader.set(reader);
    }

    /// Install the user config path resolved at application startup. This does not
    /// read it or confer trust; Desktop admission reopens and verifies the files.
    pub fn set_gmail_desktop_config_path(&self, path: PathBuf) {
        let _ = self.oauth.gmail_desktop_config_path.set(path);
    }

    #[cfg(test)]
    fn spawn_background(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        self.background_tasks
            .lock()
            .unwrap()
            .push(tokio::spawn(future));
    }

    #[allow(clippy::unused_self)]
    #[cfg(not(test))]
    fn spawn_background(&self, future: impl std::future::Future<Output = ()> + Send + 'static) {
        std::mem::drop(tokio::spawn(future));
    }

    #[cfg(test)]
    async fn await_background_tasks(&self) {
        loop {
            let tasks = std::mem::take(&mut *self.background_tasks.lock().unwrap());
            if tasks.is_empty() {
                return;
            }
            for task in tasks {
                task.await.expect("background MCP task");
            }
        }
    }

    #[cfg(test)]
    fn track_background_task(&self, task: tokio::task::JoinHandle<()>) {
        self.background_tasks.lock().unwrap().push(task);
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self)]
    fn track_background_task(&self, task: tokio::task::JoinHandle<()>) {
        drop(task);
    }

    /// Swap in the persistent OAuth store (the default is in-memory). Called
    /// once at startup, before discovery, so stored tokens restore silently
    /// (REQ-MCP-012).
    ///
    /// # Panics
    /// Panics if the internal lock is poisoned (a prior panic is already fatal).
    pub fn set_oauth_store(&self, store: Arc<dyn OAuthStore>) {
        *self.oauth.store.write().unwrap() = store;
    }

    /// Set the externally reachable base URL (scheme://host:port) the OAuth
    /// callback route is served under. Flows refuse to start until this is
    /// known — an authorization URL with an unreachable redirect would strand
    /// the operator in the browser.
    ///
    /// # Panics
    /// Panics if the internal lock is poisoned (a prior panic is already fatal).
    pub fn set_oauth_redirect_base(&self, base: String) {
        *self.oauth.redirect_base.lock().unwrap() = Some(base);
    }

    /// Set (or clear) the redirect-unreachable diagnostic surfaced on
    /// `unauthorized` status entries (REQ-MCP-020).
    ///
    /// # Panics
    /// Panics if the internal lock is poisoned (a prior panic is already fatal).
    pub fn set_oauth_redirect_warning(&self, warning: Option<String>) {
        *self.oauth.redirect_warning.lock().unwrap() = warning;
    }

    /// Drop a pending authorization flow, releasing any held claim and the
    /// surfaced URL (`PendingAuthorizationCancelled`). Returns the cancelled
    /// flow's config when one existed.
    async fn cancel_pending_oauth_flow(&self, name: &str) -> Option<McpServerConfig> {
        self.clear_pending_oauth_flow(name, PendingOAuthEnd::Canceled)
            .await
    }

    async fn clear_pending_oauth_flow(
        &self,
        name: &str,
        end: PendingOAuthEnd,
    ) -> Option<McpServerConfig> {
        let flow = {
            let mut pending = self.oauth.pending.lock().unwrap();
            if let PendingOAuthEnd::Canceled = end {
                self.record_pending_ready_return(
                    name,
                    pending.get(name),
                    reauthorize::ReadyReturnOutcome::Canceled,
                );
            }
            pending.remove(name)
        };
        if let Some(listener) = self.oauth.loopback_listeners.lock().unwrap().remove(name) {
            listener.abort();
        }
        let config = flow.as_ref().map(|flow| flow.config.clone());
        drop(flow);
        if config.is_some() {
            self.pending_oauth_urls.write().await.remove(name);
            tracing::info!(server = %name, "Cancelled pending MCP OAuth authorization");
        }
        config
    }

    fn record_pending_ready_return(
        &self,
        name: &str,
        flow: Option<&PendingAuthFlow>,
        outcome: reauthorize::ReadyReturnOutcome,
    ) {
        if let Some(attempt) = flow.and_then(|flow| flow.ready_reauthorization.as_ref()) {
            self.oauth
                .ready_returns
                .lock()
                .unwrap()
                .finish(name, attempt.return_id(), outcome);
        }
    }

    /// Discard a stored token the reloaded config can no longer use: the
    /// resource was repointed, auth moved away from OAuth, or the pre-configured
    /// client identity changed — a token minted under the old client must not
    /// restore against the new one (`ReloadInvalidatesOAuth`, REQ-MCP-012).
    async fn invalidate_oauth_on_config_change(
        &self,
        name: &str,
        old_config: &McpServerConfig,
        new_config: &McpServerConfig,
    ) -> Result<(), String> {
        let client_id_changed =
            preconfigured_client_id(old_config) != preconfigured_client_id(new_config);
        let desktop_changed = gmail_desktop_mode(old_config) != gmail_desktop_mode(new_config);
        let configured_scopes_changed =
            configured_oauth_scopes(old_config) != configured_oauth_scopes(new_config);
        {
            let mut unpersisted = self.oauth.unpersisted_refresh_tokens.lock().unwrap();
            if client_id_changed
                || desktop_changed
                || configured_scopes_changed
                || unpersisted.get(name).is_some_and(|refresh| {
                    oauth_resource_url(new_config)
                        .is_none_or(|url| oauth::canonical_resource(url) != refresh.token.resource)
                })
            {
                unpersisted.remove(name);
            }
        }
        let token = match self.oauth.store().token(name).await {
            Ok(Some(token)) => token,
            Ok(None) => return Ok(()),
            Err(e) => {
                tracing::warn!(server = %name, "OAuth token lookup failed during reload: {e}");
                return Err(format!(
                    "MCP server '{name}': OAuth invalidation lookup failed: {e}"
                ));
            }
        };
        let resource_matches = oauth_resource_url(new_config)
            .is_some_and(|url| oauth::canonical_resource(url) == token.token.resource);
        // The token row records neither its issuer nor its client, so a client
        // identity change is detected from the config delta: a token minted
        // under the old pre-configured client_id must not restore under a new
        // one. A dynamically discovered issuer that changed server-side is
        // caught at use instead: the resource 401s, the refresh fails, and the
        // failure path discards the token and re-prompts.
        if !resource_matches || client_id_changed || configured_scopes_changed || desktop_changed {
            tracing::info!(
                server = %name,
                "Reload repointed, de-OAuthed, re-keyed, or changed configured scopes; discarding its stored token"
            );
            if let Err(e) = self.oauth.delete_token(name).await {
                tracing::warn!(server = %name, "Failed to delete invalidated OAuth token: {e}");
                return Err(format!(
                    "MCP server '{name}': OAuth invalidation failed: {e}"
                ));
            }
        }
        Ok(())
    }

    /// Handle the OAuth redirect: validate `state` against the pending flow
    /// and `iss` against the discovered authorization server, exchange the
    /// code (with the PKCE verifier and resource indicator), persist the
    /// token, and reconnect the server in the background (REQ-MCP-011,
    /// REQ-MCP-012). Returns the server name on success.
    ///
    /// # Errors
    /// Returns a redacted diagnostic for the stage that failed. The flow
    /// stays pending on exchange failure so the operator can retry from the
    /// same authorization URL.
    ///
    /// # Panics
    /// Panics if the internal lock is poisoned (a prior panic is already fatal).
    pub async fn complete_oauth_authorization(
        self: &Arc<Self>,
        state_nonce: &str,
        code: &str,
        iss: Option<&str>,
    ) -> Result<String, OAuthCallbackError> {
        self.complete_oauth_authorization_with_grant(state_nonce, code, iss)
            .await
            .and_then(|completed| {
                if completed.needs_ready_reconnect() {
                    Err(OAuthCallbackError::ReadyReconnect)
                } else {
                    Ok(completed.server_name)
                }
            })
    }

    /// Keep an exact native completion result briefly for the owner to review.
    ///
    /// # Panics
    /// Panics if an internal lock is poisoned.
    #[must_use]
    pub fn remember_native_oauth_completion(
        &self,
        completed: &CompletedOAuthAuthorization,
    ) -> Option<uuid::Uuid> {
        let grant_id = completed.native_grant_id?;
        let now = oauth::now_unix();
        let mut receipts = self.oauth.completed_native_grants.lock().unwrap();
        receipts.retain(|_, (_, expires_at)| *expires_at > now);
        if receipts.len() >= 128 {
            return None;
        }
        let receipt_id = uuid::Uuid::new_v4();
        receipts.insert(receipt_id, (grant_id, now + 600));
        Some(receipt_id)
    }

    /// # Panics
    /// Panics if an internal lock is poisoned.
    #[must_use]
    pub fn native_oauth_completion(&self, receipt_id: uuid::Uuid) -> Option<McpOAuthGrantId> {
        let receipts = self.oauth.completed_native_grants.lock().unwrap();
        let &(grant_id, expires_at) = receipts.get(&receipt_id)?;
        (expires_at > oauth::now_unix()).then_some(grant_id)
    }

    /// Complete the callback and retain the identity of the exact saved native grant.
    ///
    /// # Errors
    /// Returns the same redacted diagnostic as [`Self::complete_oauth_authorization`].
    ///
    /// # Panics
    /// Panics if an internal lock is poisoned.
    #[allow(clippy::too_many_lines)]
    pub async fn complete_oauth_authorization_with_grant(
        self: &Arc<Self>,
        state_nonce: &str,
        code: &str,
        iss: Option<&str>,
    ) -> Result<CompletedOAuthAuthorization, OAuthCallbackError> {
        self.expire_finished_oauth_listeners().await;
        if let Some(result) = self
            .complete_ready_reauthorization(state_nonce, code, iss)
            .await
        {
            return result;
        }
        // The state nonce binds the callback to exactly one pending flow
        // (callback_state_matches): a code injected by another tab, server,
        // or a cancelled flow matches nothing and is rejected before any
        // exchange (REQ-MCP-011).
        let (name, flow) = {
            let pending = self.oauth.pending.lock().unwrap();
            let Some((name, flow)) = pending.iter().find(|(_, flow)| {
                flow.state_nonce == state_nonce && flow.ready_reauthorization.is_none()
            }) else {
                return Err(OAuthCallbackError::StateMismatch);
            };
            flow.validate_callback_issuer(iss)?;
            (name.clone(), flow.snapshot())
        };

        let (response, desktop) = flow
            .exchange_for_slot(&self.oauth, &name, code, false)
            .await?;

        // Resolve the flow BEFORE persisting -- and only if it is still the
        // one this callback authorized. A reload may have cancelled/replaced
        // it during the exchange (a stale flow's token must not survive under
        // the new config), or a newer flow may already have persisted its own
        // token (which a stale exchange must not overwrite or delete). A dead
        // flow's exchange result is simply discarded.
        let gate = self.oauth.mutation_gate(&name);
        let _serial = gate.lock().await;
        let owner = self.servers.read().await.get(&name).cloned();
        let resolved = {
            let mut pending = self.oauth.pending.lock().unwrap();
            let current = pending.get(&name).is_some_and(|flow| {
                flow.state_nonce == state_nonce
                    && flow.owner.as_ref().is_none_or(|(handle, epoch)| {
                        owner
                            .as_ref()
                            .is_some_and(|current| current.same_actor(handle))
                            && handle.snapshot().epoch == *epoch
                    })
            });
            current.then(|| pending.remove(&name)).flatten()
        };
        let Some(resolved) = resolved else {
            return Err(OAuthCallbackError::Superseded);
        };
        self.pending_oauth_urls.write().await.remove(&name);

        let record = OAuthTokenWrite {
            consent_request: flow.consent_request,
            scope_observation: response.scope_observation,
            gmail_desktop_binding: desktop.as_ref().map(|guard| guard.binding),
            refresh_target: Some(McpOAuthRefreshTarget {
                issuer: resolved.issuer,
                token_endpoint: flow.token_endpoint.clone(),
                client_id: flow.registration.credentials().client_id.clone(),
            }),
            loopback_registration_id: flow.registration.loopback_id(),
            server_name: name.clone(),
            resource: flow.resource.clone(),
            scopes: response.scopes.unwrap_or_else(|| flow.scopes.clone()),
            access_token: response.access_token,
            refresh_token: response.refresh_token,
            expires_at: response.expires_at,
        };
        let native_user_source = resolved
            .owner
            .as_ref()
            .is_some_and(|(handle, _)| handle.snapshot().source.trusted_native());
        let reconnect_owner = resolved.owner;
        let stored = if desktop.as_ref().is_some_and(|guard| !guard.is_current()) {
            Err(OAuthCallbackError::Superseded)
        } else if (desktop.is_some() && !response.exact_scope_encoding)
            || required_sign_in(&resolved.config).is_some_and(|config| {
                !oauth_resource_url(&resolved.config)
                    .is_some_and(|url| matches_required_grant(config, url, &record))
                    || record.expires_at <= oauth::now_unix()
            })
        {
            Err(OAuthCallbackError::GrantValidation)
        } else {
            self.oauth
                .store()
                .replace_token(&record)
                .await
                .map_err(|_| OAuthCallbackError::Persistence)
        };
        let grant_id = match stored {
            Ok(grant_id) => grant_id,
            Err(error) => {
                self.retire_resolved_oauth_listener(&name);
                if let Some((handle, epoch)) = reconnect_owner {
                    handle
                        .deny_oauth(
                            epoch,
                            error.to_string(),
                            OAuthRetryPlan {
                                scopes: resolved.scopes,
                                www_authenticate: resolved.www_authenticate,
                            },
                        )
                        .await;
                }
                return Err(error);
            }
        };
        self.oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .remove(&name);

        let old_config = resolved.config;
        let config = old_config.clone();
        let owner = self
            .restart_oauth_owner(
                &name,
                &old_config,
                reconnect_owner,
                OAuthBearer {
                    desktop,
                    ..OAuthBearer::expiring(record.access_token, grant_id, record.expires_at)
                },
            )
            .await
            .map_err(|_| OAuthCallbackError::Reconnect)?;
        let (handle, epoch) = if let Some((handle, epoch)) = owner {
            (handle, epoch)
        } else {
            let handle = {
                let mut servers = self.servers.write().await;
                servers
                    .entry(name.clone())
                    .or_insert_with(|| SupervisorHandle::connecting(config.clone()))
                    .clone()
            };
            let epoch = handle
                .reconfigure(config.clone())
                .await
                .map_err(|_| OAuthCallbackError::Reconnect)?;
            (handle, epoch)
        };
        self.track_background_task(self.begin_actor_connect_at_epoch(
            name.clone(),
            &config,
            handle,
            epoch,
            OAuthHandshakeAction::Authorize,
            Some(OAuthRetryPlan {
                scopes: flow.scopes,
                www_authenticate: resolved.www_authenticate,
            }),
        ));

        Ok(CompletedOAuthAuthorization {
            server_name: name,
            native_grant_id: native_user_source.then_some(grant_id),
            connection: OAuthCompletionConnection::Normal,
        })
    }

    fn retire_resolved_oauth_listener(&self, name: &str) {
        if let Some(listener) = self.oauth.loopback_listeners.lock().unwrap().remove(name) {
            listener.abort();
        }
    }

    async fn restart_oauth_owner(
        &self,
        name: &str,
        config: &McpServerConfig,
        owner: Option<(SupervisorHandle, u64)>,
        bearer: OAuthBearer,
    ) -> Result<Option<(SupervisorHandle, u64)>, String> {
        self.retire_resolved_oauth_listener(name);
        let Some((handle, epoch)) = owner else {
            return Ok(None);
        };
        let new_epoch = handle
            .restart_after_oauth(epoch, bearer, config.clone())
            .await
            .map_err(|error| {
                format!("MCP server '{name}': failed to restart after authorization: {error}")
            })?
            .ok_or_else(|| {
                format!("MCP server '{name}': authorization was superseded before restart")
            })?;
        Ok(Some((handle, new_epoch)))
    }

    /// Handle an error redirect from the authorization server by cancelling
    /// the matching flow (`OAuthFlowFailed`).
    ///
    /// # Errors
    /// Returns a fixed diagnostic if the pending state or callback issuer is invalid.
    pub async fn fail_oauth_authorization(
        &self,
        state_nonce: &str,
        issuer: Option<&str>,
    ) -> Result<(), OAuthCallbackError> {
        self.expire_finished_oauth_listeners().await;
        self.cancel_oauth_authorization(state_nonce, OAuthCancellation::ProviderDenied { issuer })
            .await
    }

    async fn cancel_oauth_authorization(
        &self,
        state_nonce: &str,
        cancellation: OAuthCancellation<'_>,
    ) -> Result<(), OAuthCallbackError> {
        let name = {
            let pending = self.oauth.pending.lock().unwrap();
            pending
                .iter()
                .find(|(_, flow)| flow.state_nonce == state_nonce)
                .map(|(name, _)| name.clone())
        }
        .ok_or(OAuthCallbackError::StateMismatch)?;
        let gate = self.oauth.mutation_gate(&name);
        let _mutations = gate.lock().await;
        let (flow, reason) = {
            let mut pending = self.oauth.pending.lock().unwrap();
            let flow = pending
                .get(&name)
                .filter(|flow| flow.state_nonce == state_nonce)
                .ok_or(OAuthCallbackError::StateMismatch)?;
            let reason = match cancellation {
                OAuthCancellation::ProviderDenied { issuer } => {
                    flow.validate_callback_issuer(issuer)?;
                    if flow.ready_reauthorization.as_ref().is_some_and(reauthorize::ReadyReauthorization::is_claimed) {
                        return Err(OAuthCallbackError::Superseded);
                    }
                    "The authorization server denied sign-in. Reload MCP to try again."
                }
                OAuthCancellation::ReadyAttemptEnded if flow.ready_reauthorization.is_some() => {
                    "Ready MCP sign-in did not complete."
                }
                OAuthCancellation::ReadyAttemptEnded => {
                    return Err(OAuthCallbackError::StateMismatch);
                }
                OAuthCancellation::ListenerExpired
                    if flow
                        .ready_reauthorization
                        .as_ref()
                        .is_some_and(reauthorize::ReadyReauthorization::is_claimed) =>
                {
                    return Ok(());
                }
                OAuthCancellation::ListenerExpired => {
                    "Local OAuth callback window expired after 25 minutes or its listener stopped. Reload MCP to start a new sign-in."
                }
            };
            let outcome = match cancellation {
                OAuthCancellation::ProviderDenied { .. } => reauthorize::ReadyReturnOutcome::Failed,
                OAuthCancellation::ReadyAttemptEnded | OAuthCancellation::ListenerExpired => {
                    reauthorize::ReadyReturnOutcome::Canceled
                }
            };
            self.record_pending_ready_return(&name, Some(flow), outcome);
            (
                pending
                    .remove(&name)
                    .ok_or(OAuthCallbackError::StateMismatch)?,
                reason,
            )
        };
        if let Some(handle) = self.oauth.loopback_listeners.lock().unwrap().remove(&name) {
            handle.abort();
        }
        self.pending_oauth_urls.write().await.remove(&name);
        tracing::warn!(
            server = %name,
            "MCP OAuth authorization did not complete"
        );
        let plan = OAuthRetryPlan {
            scopes: flow.scopes.clone(),
            www_authenticate: flow.www_authenticate.clone(),
        };
        if let Some((handle, epoch)) = flow.owner {
            handle
                .deny_oauth(epoch, format!("authorization failed: {reason}"), plan)
                .await;
        }
        Ok(())
    }

    /// Refresh the token of an authorized server whose call just 401'd
    /// (`TokenRefreshNeeded` → `TokenRefreshed` / `TokenRefreshFailed`). On a
    /// definitive rejection the token is discarded and a fresh authorization
    /// flow is surfaced before returning `Reprompt`.
    async fn refresh_authorized_server(
        &self,
        name: &str,
        handle: &SupervisorHandle,
        permit: &RecoveryPermit,
        www_authenticate: Option<&str>,
    ) -> RefreshServerOutcome {
        let gate = self.oauth.mutation_gate(name);
        let _serial = gate.lock().await;
        self.refresh_authorized_server_owned(name, handle, permit, www_authenticate)
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn refresh_authorized_server_owned(
        &self,
        name: &str,
        handle: &SupervisorHandle,
        permit: &RecoveryPermit,
        www_authenticate: Option<&str>,
    ) -> RefreshServerOutcome {
        let snapshot = handle.snapshot();
        if snapshot.epoch != permit.epoch || !matches!(snapshot.state, SupervisorState::Recovering)
        {
            return RefreshServerOutcome::Superseded;
        }
        let config = &permit.config;
        let Some(url) = oauth_resource_url(config).map(str::to_string) else {
            return RefreshServerOutcome::Failed(format!(
                "MCP server '{name}': not OAuth-eligible"
            ));
        };
        let token = match self.oauth.store().token(name).await {
            Ok(Some(token)) => token,
            Ok(None) => {
                // The bearer cell is set but no row backs it (e.g. deleted by
                // a concurrent reload): nothing to refresh, re-prompt.
                return self
                    .reprompt_after_refresh_failure(
                        name,
                        handle,
                        permit,
                        www_authenticate,
                        "no stored token",
                    )
                    .await;
            }
            Err(e) => {
                return RefreshServerOutcome::Transient(
                    format!("MCP server '{name}': OAuth token lookup failed: {e}"),
                    Duration::ZERO,
                );
            }
        };
        let mut scopes = configured_oauth_scopes(config).to_vec();
        extend_unique(&mut scopes, token.token.scopes.iter().map(String::as_str));
        if let Some(scope) = www_authenticate
            .and_then(|challenge| oauth::parse_bearer_challenge(challenge).remove("scope"))
        {
            extend_unique(&mut scopes, scope.split_whitespace());
        }
        if !handle
            .retain_oauth_plan(
                permit.epoch,
                &permit.config,
                OAuthRetryPlan {
                    scopes,
                    www_authenticate: www_authenticate.map(str::to_owned),
                },
            )
            .await
        {
            return RefreshServerOutcome::Superseded;
        }
        let Some(plan) = handle.oauth_retry_plan(permit.epoch).await else {
            return RefreshServerOutcome::Superseded;
        };
        if plan
            .www_authenticate
            .as_deref()
            .is_some_and(oauth::is_insufficient_scope_challenge)
        {
            return self
                .reprompt_after_refresh_failure(
                    name,
                    handle,
                    permit,
                    plan.www_authenticate.as_deref(),
                    "additional OAuth scopes required",
                )
                .await;
        }
        match oauth_refresh(
            &self.oauth,
            name,
            &url,
            plan.www_authenticate.as_deref(),
            &token,
            Some(config),
        )
        .await
        {
            Ok(access_token) => match handle
                .finish_oauth_recovery(permit.epoch, access_token)
                .await
            {
                Ok(true) => RefreshServerOutcome::Refreshed(plan),
                Ok(false) => RefreshServerOutcome::Superseded,
                Err(error) => RefreshServerOutcome::Failed(error),
            },
            Err(RefreshFailure::Transient(e, minimum)) => RefreshServerOutcome::Transient(
                format!("MCP server '{name}': OAuth token refresh failed: {e}"),
                minimum,
            ),
            Err(RefreshFailure::Permanent(error)) => {
                handle.fail(permit.epoch, error.clone()).await;
                RefreshServerOutcome::Failed(error)
            }
            Err(RefreshFailure::Rejected(e)) => {
                self.reprompt_after_refresh_failure(name, handle, permit, www_authenticate, &e)
                    .await
            }
        }
    }

    fn bind_pending_flow_owner(
        &self,
        name: &str,
        handle: &SupervisorHandle,
        epoch: u64,
    ) -> Result<(), String> {
        if handle.snapshot().epoch != epoch {
            return Err("MCP OAuth flow was superseded before publication".to_string());
        }
        let mut pending = self.oauth.pending.lock().unwrap();
        let Some(flow) = pending.get_mut(name) else {
            return Err("MCP OAuth flow disappeared before publication".to_string());
        };
        flow.owner = Some((handle.clone(), epoch));
        Ok(())
    }

    async fn await_owned_oauth_flow(
        &self,
        name: &str,
        handle: &SupervisorHandle,
        epoch: u64,
        error: String,
    ) -> Result<(), String> {
        self.bind_pending_flow_owner(name, handle, epoch)?;
        let url = self
            .pending_oauth_urls
            .read()
            .await
            .get(name)
            .cloned()
            .ok_or_else(|| "MCP OAuth URL disappeared before publication".to_string())?;
        if handle.await_oauth(epoch, url, error).await {
            Ok(())
        } else {
            Err("MCP OAuth recovery was superseded".to_string())
        }
    }

    /// `TokenRefreshFailed`: discard the dead token and surface a fresh
    /// authorization flow so the operator re-authorizes (REQ-MCP-012).
    async fn reprompt_after_refresh_failure(
        &self,
        name: &str,
        handle: &SupervisorHandle,
        permit: &RecoveryPermit,
        www_authenticate: Option<&str>,
        reason: &str,
    ) -> RefreshServerOutcome {
        let config = &permit.config;
        let mut prior_scopes = configured_oauth_scopes(config).to_vec();
        let retained_plan = handle.oauth_retry_plan(permit.epoch).await;
        if let Some(plan) = retained_plan.as_ref() {
            extend_unique(&mut prior_scopes, plan.scopes.iter().map(String::as_str));
        }
        let challenge = merge_oauth_challenges(
            [
                www_authenticate,
                retained_plan
                    .as_ref()
                    .and_then(|plan| plan.www_authenticate.as_deref()),
            ]
            .into_iter()
            .flatten(),
        );
        let www_authenticate = challenge.as_deref();
        if let Ok(Some(token)) = self.oauth.store().token(name).await {
            extend_unique(
                &mut prior_scopes,
                token.token.scopes.iter().map(String::as_str),
            );
        }
        if let Some(challenge) = www_authenticate {
            if let Some(scope) = oauth::parse_bearer_challenge(challenge).get("scope") {
                extend_unique(&mut prior_scopes, scope.split_whitespace());
            }
        }
        tracing::warn!(
            server = %name,
            "OAuth refresh rejected ({reason}); discarding token and re-prompting"
        );
        if let Err(e) = self.oauth.delete_token(name).await {
            tracing::warn!(server = %name, "Failed to delete rejected OAuth token: {e}");
            if required_sign_in(config).is_some() {
                return RefreshServerOutcome::Transient(
                    format!("MCP server '{name}': OAuth token removal failed: {e}"),
                    Duration::ZERO,
                );
            }
        }
        match begin_oauth_flow(
            &self.oauth,
            &self.pending_oauth_urls,
            name,
            config,
            www_authenticate,
            prior_scopes.clone(),
        )
        .await
        {
            Ok(_) => {
                let error = format!(
                    "MCP server '{name}': authorization expired; re-authorize from MCP status"
                );
                match self
                    .await_owned_oauth_flow(name, handle, permit.epoch, error.clone())
                    .await
                {
                    Ok(()) => RefreshServerOutcome::Reprompt(error),
                    Err(error) => {
                        handle
                            .deny_oauth(
                                permit.epoch,
                                error.clone(),
                                OAuthRetryPlan {
                                    scopes: prior_scopes.clone(),
                                    www_authenticate: www_authenticate.map(str::to_owned),
                                },
                            )
                            .await;
                        RefreshServerOutcome::Failed(error)
                    }
                }
            }
            Err(flow_error) => {
                let error = format!(
                    "MCP server '{name}': OAuth refresh rejected ({reason}) and re-authorization could not start: {flow_error}"
                );
                handle
                    .deny_oauth(
                        permit.epoch,
                        error.clone(),
                        OAuthRetryPlan {
                            scopes: prior_scopes.clone(),
                            www_authenticate: www_authenticate.map(str::to_owned),
                        },
                    )
                    .await;
                RefreshServerOutcome::Failed(error)
            }
        }
    }

    async fn step_up_authorization(
        &self,
        name: &str,
        handle: &SupervisorHandle,
        permit: &RecoveryPermit,
        www_authenticate: &str,
    ) -> Result<(), String> {
        let gate = self.oauth.mutation_gate(name);
        let _mutation = gate.lock().await;
        self.step_up_authorization_locked(name, handle, permit, www_authenticate, None)
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn step_up_authorization_locked(
        &self,
        name: &str,
        handle: &SupervisorHandle,
        permit: &RecoveryPermit,
        www_authenticate: &str,
        retry_plan: Option<OAuthRetryPlan>,
    ) -> Result<(), String> {
        let snapshot = handle.snapshot();
        if snapshot.epoch != permit.epoch || !matches!(snapshot.state, SupervisorState::Recovering)
        {
            return Err("MCP OAuth recovery was superseded".to_string());
        }
        let config = &permit.config;
        // Prior grants are read BEFORE the token is discarded; persisting
        // scopes on the token makes them available even across a restart.
        let stored = self.oauth.store().token(name).await;
        let mut prior_scopes = match &stored {
            Ok(Some(token)) => token.token.scopes.clone(),
            Ok(None) => Vec::new(),
            Err(e) => {
                tracing::warn!(server = %name, "OAuth token lookup failed during step-up: {e}");
                Vec::new()
            }
        };
        extend_unique(
            &mut prior_scopes,
            configured_oauth_scopes(config).iter().map(String::as_str),
        );
        let retained = match retry_plan {
            Some(plan) => Some(plan),
            None => handle.oauth_retry_plan(permit.epoch).await,
        };
        if let Some(plan) = &retained {
            extend_unique(&mut prior_scopes, plan.scopes.iter().map(String::as_str));
        }
        let challenge_union = merge_oauth_challenges(
            [
                retained
                    .as_ref()
                    .and_then(|plan| plan.www_authenticate.as_deref()),
                Some(www_authenticate),
            ]
            .into_iter()
            .flatten(),
        );
        let www_authenticate = challenge_union.as_deref().unwrap_or(www_authenticate);
        let challenge = oauth::parse_bearer_challenge(www_authenticate);
        if let Some(scopes) = challenge.get("scope") {
            extend_unique(&mut prior_scopes, scopes.split_whitespace());
        }
        if !handle
            .retain_oauth_plan(
                permit.epoch,
                config,
                OAuthRetryPlan {
                    scopes: prior_scopes.clone(),
                    www_authenticate: Some(www_authenticate.to_owned()),
                },
            )
            .await
        {
            return Err("MCP OAuth recovery was superseded".to_owned());
        }
        let removal = if required_sign_in(config).is_some() && stored.is_err() {
            stored.map(|_| ())
        } else {
            self.oauth.delete_token(name).await
        };
        if let Err(e) = removal {
            if required_sign_in(config).is_some() {
                let error = format!("MCP server '{name}': OAuth grant could not be retired: {e}");
                handle
                    .deny_oauth(
                        permit.epoch,
                        error.clone(),
                        OAuthRetryPlan {
                            scopes: prior_scopes,
                            www_authenticate: Some(www_authenticate.to_owned()),
                        },
                    )
                    .await;
                return Err(error);
            }
            tracing::warn!(server = %name, "Failed to delete narrow OAuth token: {e}");
        }
        match begin_oauth_flow(
            &self.oauth,
            &self.pending_oauth_urls,
            name,
            config,
            Some(www_authenticate),
            prior_scopes.clone(),
        )
        .await
        {
            Ok(_) => {
                tracing::info!(
                    server = %name,
                    "Tool call needs additional scopes; awaiting re-authorization"
                );
                let result = self
                    .await_owned_oauth_flow(
                        name,
                        handle,
                        permit.epoch,
                        "additional OAuth scopes required".to_string(),
                    )
                    .await;
                if let Err(error) = &result {
                    handle
                        .deny_oauth(
                            permit.epoch,
                            error.clone(),
                            OAuthRetryPlan {
                                scopes: prior_scopes,
                                www_authenticate: Some(www_authenticate.to_owned()),
                            },
                        )
                        .await;
                }
                result
            }
            Err(e) => {
                let error = format!(
                    "MCP server '{name}': insufficient scope and re-authorization could not start: {e}"
                );
                handle
                    .deny_oauth(
                        permit.epoch,
                        error.clone(),
                        OAuthRetryPlan {
                            scopes: prior_scopes,
                            www_authenticate: Some(www_authenticate.to_owned()),
                        },
                    )
                    .await;
                Err(error)
            }
        }
    }

    /// Replace the disabled server set (called at startup with persisted state).
    pub async fn set_disabled_servers(&self, disabled: std::collections::HashSet<String>) {
        *self.disabled_servers.write().await = disabled;
    }

    /// Check whether a server is currently disabled.
    #[allow(dead_code)] // Public API for future use by health checks / diagnostics
    pub async fn is_disabled(&self, name: &str) -> bool {
        self.disabled_servers.read().await.contains(name)
    }

    /// Change local tool availability and invalidate a pending ready sign-in on disable.
    ///
    /// # Errors
    /// Returns the persistence error without changing the in-memory state.
    ///
    /// # Panics
    /// Panics if the pending OAuth flow lock is poisoned.
    pub async fn set_server_enabled<E>(
        &self,
        name: &str,
        enabled: bool,
        persist: impl std::future::Future<Output = Result<(), E>>,
    ) -> Result<(), E> {
        let gate = self.oauth.ready_availability_gate(name);
        let _availability = gate.lock().await;
        persist.await?;
        if enabled {
            self.disabled_servers.write().await.remove(name);
        } else {
            let mut disabled = self.disabled_servers.write().await;
            if let Some(attempt) = self
                .oauth
                .pending
                .lock()
                .unwrap()
                .get(name)
                .and_then(|flow| flow.ready_reauthorization.as_ref())
            {
                self.oauth.ready_returns.lock().unwrap().finish(
                    name,
                    attempt.return_id(),
                    reauthorize::ReadyReturnOutcome::Canceled,
                );
                attempt.invalidate();
            }
            disabled.insert(name.to_owned());
        }
        Ok(())
    }

    pub async fn disable_server(&self, name: &str) {
        let Ok(()) = self
            .set_server_enabled(
                name,
                false,
                std::future::ready(Ok::<_, std::convert::Infallible>(())),
            )
            .await;
    }

    pub async fn enable_server(&self, name: &str) {
        let Ok(()) = self
            .set_server_enabled(
                name,
                true,
                std::future::ready(Ok::<_, std::convert::Infallible>(())),
            )
            .await;
    }

    fn begin_actor_connect_at_epoch(
        &self,
        name: String,
        config: &McpServerConfig,
        handle: SupervisorHandle,
        epoch: u64,
        action: OAuthHandshakeAction,
        plan: Option<OAuthRetryPlan>,
    ) -> tokio::task::JoinHandle<()> {
        let connect_name = name;
        let connect_config = config.clone();
        let manager = self.clone();
        tokio::spawn(async move {
            let _ = manager
                .connect_actor_owned(
                    &connect_name,
                    &connect_config,
                    &handle,
                    epoch,
                    action,
                    plan.as_ref(),
                )
                .await;
        })
    }

    #[allow(clippy::too_many_lines)] // One fenced connect/publish transition; splitting hides ownership boundaries.
    fn connect_actor_owned<'a>(
        &'a self,
        name: &'a str,
        config: &'a McpServerConfig,
        handle: &'a SupervisorHandle,
        epoch: u64,
        action: OAuthHandshakeAction,
        prior_plan: Option<&'a OAuthRetryPlan>,
    ) -> futures::future::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let pending = &self.pending_oauth_urls;
            let oauth = &self.oauth;
            let mut fence =
                ConnectionFence::new(oauth.mutation_gate(name), Some((handle.clone(), epoch)))
                    .await;
            if !fence.is_current() {
                return Err("MCP connection was superseded".to_owned());
            }
            let result = if let OAuthHandshakeAction::Pinned(pin, step) = action {
                self.connect_pinned(name, config, pin, step, &mut fence)
                    .await
            } else {
                Self::connect_one_fenced(
                    name,
                    config,
                    Arc::clone(pending),
                    Arc::clone(oauth),
                    action,
                    prior_plan,
                    &mut fence,
                )
                .await
            };
            if !fence.is_current() {
                Self::discard_stale_connection(handle, epoch, result).await;
                return Err("MCP connection was superseded".to_owned());
            }
            match result {
                Ok(server) => {
                    let session_reset = Arc::clone(&server.session_reset);
                    if handle.publish(epoch, server).await {
                        pending.write().await.remove(name);
                        if matches!(config, McpServerConfig::Http { .. }) {
                            self.observe_session_reset(
                                name.to_owned(),
                                handle,
                                session_reset,
                                match action {
                                    OAuthHandshakeAction::Pinned(pin, _) => Some(pin),
                                    OAuthHandshakeAction::Authorize
                                    | OAuthHandshakeAction::Refresh => None,
                                },
                            );
                        }
                        Ok(())
                    } else {
                        Err("MCP connection was superseded".to_owned())
                    }
                }
                Err(failure) => {
                    let error = failure.message.clone();
                    if matches!(config, McpServerConfig::Http { .. })
                        && failure.teardown_retry.is_none()
                    {
                        if let Some(retry) = failure.retry {
                            if let Some(delay) = handle
                                .schedule_retry(epoch, error.clone(), retry.minimum)
                                .await
                            {
                                self.spawn_connect_retry(
                                    name.to_owned(),
                                    config.clone(),
                                    handle.clone(),
                                    epoch,
                                    delay,
                                    retry,
                                );
                            }
                            return Err(error);
                        }
                    }
                    let teardown_retry = match failure.teardown_retry {
                        Some(ConnectTeardown::Refresh(cleanup)) => {
                            return self
                                .resume_oauth_refresh_owned(
                                    name, config, handle, epoch, error, cleanup, fence,
                                )
                                .await;
                        }
                        Some(ConnectTeardown::Other(server)) => Some(server),
                        Some(ConnectTeardown::Quiescence {
                            server,
                            mut oauth_plan,
                        }) => {
                            if let Some(plan) = &mut oauth_plan {
                                self.extend_oauth_plan(
                                    name,
                                    config,
                                    plan,
                                    server.legacy_without_bearer,
                                )
                                .await;
                            }
                            handle
                                .retain_quiescence_failure(epoch, error.clone(), server, oauth_plan)
                                .await;
                            return Err(error);
                        }
                        None => None,
                    };
                    if let Some(url) = pending.read().await.get(name).cloned() {
                        {
                            let mut flows = oauth.pending.lock().unwrap();
                            if let Some(flow) = flows.get_mut(name) {
                                flow.owner = Some((handle.clone(), epoch));
                            }
                        }
                        handle
                            .unauthorized_with_teardown_retry(
                                epoch,
                                url,
                                failure.message,
                                teardown_retry,
                            )
                            .await;
                    } else {
                        tracing::warn!(server = %name, "MCP connection failed");
                        handle
                            .fail_with_teardown_retry(epoch, failure.message, teardown_retry)
                            .await;
                    }
                    Err(error)
                }
            }
        })
    }

    #[allow(clippy::too_many_lines)] // The refresh, retirement and publication share one actor fence.
    async fn connect_pinned(
        &self,
        name: &str,
        config: &McpServerConfig,
        pin: NativeGrantPin,
        step: PinnedRecoveryStep,
        fence: &mut ConnectionFence,
    ) -> Result<McpServer, ConnectFailure> {
        let grant = pin.id;
        let unavailable = || "Verified native MCP OAuth grant is no longer eligible".to_owned();
        let (handle, epoch) = fence.owner.as_ref().ok_or_else(unavailable)?;
        let guard = self.native_slot_access().maintenance_guard(
            name,
            config,
            pin,
            handle.incarnation,
            *epoch,
        );
        let url = oauth_resource_url(config).ok_or_else(unavailable)?;
        let retry = |minimum, action_step| ConnectFailure {
            message: "Pinned native MCP OAuth recovery is temporarily unavailable".into(),
            teardown_retry: None,
            retry: Some(ConnectRetry {
                minimum,
                action: OAuthHandshakeAction::Pinned(pin, action_step),
                plan: None,
            }),
        };
        match guard.check_current().await {
            Ok(true) => {}
            Ok(false) => return Err(unavailable().into()),
            Err(NativeEligibilityStoreUnavailable) => return Err(retry(Duration::ZERO, step)),
        }
        if matches!(step, PinnedRecoveryStep::RetireRejected) {
            return Err(self.retire_pinned_grant(name, pin).await);
        }
        let desktop = match gmail_desktop_mode(config) {
            GmailDesktopMode::Off => None,
            GmailDesktopMode::Unavailable => return Err(unavailable().into()),
            GmailDesktopMode::Bound(_) => Some(
                self.oauth
                    .gmail_desktop_dispatch(name, config)
                    .ok_or_else(unavailable)?,
            ),
        };
        let token = match self.oauth.store().token(name).await {
            Err(_) => return Err(retry(Duration::ZERO, step)),
            Ok(Some(stored))
                if stored.grant_id == grant
                    && (stored.token.gmail_desktop_binding
                        == desktop.as_ref().map(|d| d.binding)
                        || stored
                            .token
                            .gmail_desktop_binding
                            .is_some_and(GmailDesktopBinding::is_management))
                    && stored.token.resource == oauth::canonical_resource(url) =>
            {
                stored
            }
            _ => return Err(unavailable().into()),
        };
        let required = required_sign_in(config);
        if required
            .is_some_and(|required| !matches_pinned_required_grant(required, url, &token.token))
        {
            return Err(unavailable().into());
        }
        let routing = if is_management_grant(&token.token) {
            HttpRouting::GmailManagement(guard.clone())
        } else {
            HttpRouting::Pinned(guard.clone())
        };
        let step = if token.is_expired() && token.token.refresh_token.is_some() {
            PinnedRecoveryStep::Refresh
        } else {
            step
        };
        let (bearer, expires_at, refreshable, handshake_step) =
            if matches!(step, PinnedRecoveryStep::Refresh) {
                let retained = self
                    .oauth
                    .unpersisted_refresh_tokens
                    .lock()
                    .unwrap()
                    .get(name)
                    .filter(|refresh| refresh.predecessor == grant)
                    .cloned();
                let allow_expired_rotation = retained
                    .as_ref()
                    .is_some_and(|refresh| refresh.token.refresh_token.is_some());
                let refreshed = if let Some(refresh) = retained {
                    if refresh.token.refresh_target != token.token.refresh_target {
                        return Err(unavailable().into());
                    }
                    Ok(refresh)
                } else if let Some(desktop) = &desktop {
                    match guard.check_current().await {
                        Ok(true) => {}
                        Ok(false) => return Err(unavailable().into()),
                        Err(_) => return Err(retry(Duration::ZERO, step)),
                    }
                    let credential = desktop.credential().ok_or_else(unavailable)?;
                    exchange_desktop_refresh(&token, &credential).await
                } else {
                    // The slot mutation lock also covers the rotating token exchange.
                    exchange_refresh(
                        &self.oauth,
                        &token,
                        RefreshRoute::Pinned {
                            guard: &guard,
                            require_public_client: required.is_some(),
                            broker_registration: None,
                        },
                    )
                    .await
                };
                let result = match refreshed {
                    Ok(refresh)
                        if required.is_some_and(|required| {
                            !matches_pinned_required_grant(required, url, &refresh.token)
                                || (refresh.token.expires_at <= oauth::now_unix()
                                    && !allow_expired_rotation)
                        }) =>
                    {
                        Err(RefreshFailure::Rejected(
                            "refreshed grant does not match configured OAuth".into(),
                        ))
                    }
                    Ok(refresh) => {
                        let expires_at = refresh.token.expires_at;
                        let refreshable = refresh.token.refresh_token.is_some();
                        // Rotation can consume the predecessor. Retain the validated response
                        // before any fallible or cancellable recheck. Persistence and dispatch
                        // still require eligibility and the exact predecessor.
                        self.oauth.retain_refresh(name, &refresh);
                        if desktop.is_some() {
                            match guard.check_current().await {
                                Ok(true) => {}
                                Ok(false) => return Err(unavailable().into()),
                                Err(_) => return Err(retry(Duration::ZERO, step)),
                            }
                        }
                        self.oauth
                            .persist_refreshed_token(refresh, desktop.clone())
                            .await
                            .map(|bearer| (bearer, expires_at, refreshable))
                    }
                    Err(error) => Err(error),
                };
                match (guard.check_current().await, &result) {
                    (Ok(false), _) => return Err(unavailable().into()),
                    (Err(NativeEligibilityStoreUnavailable), Ok(_)) => {
                        return Err(retry(Duration::ZERO, PinnedRecoveryStep::VerifyRefreshed));
                    }
                    (Err(NativeEligibilityStoreUnavailable), Err(RefreshFailure::Rejected(_))) => {
                        return Err(retry(Duration::ZERO, PinnedRecoveryStep::RetireRejected));
                    }
                    (Err(NativeEligibilityStoreUnavailable), Err(RefreshFailure::Permanent(_))) => {
                        return Err(unavailable().into());
                    }
                    _ => {}
                }
                let (bearer, expires_at, refreshable) = match result {
                    Ok(bearer) => bearer,
                    Err(RefreshFailure::Rejected(_)) => {
                        return Err(self.retire_pinned_grant(name, pin).await);
                    }
                    Err(RefreshFailure::Permanent(_)) => {
                        return Err("Pinned native MCP OAuth refresh failed".to_owned().into());
                    }
                    Err(RefreshFailure::Transient(_, minimum)) => {
                        return Err(retry(minimum, step));
                    }
                };
                if expires_at <= oauth::now_unix() {
                    if refreshable {
                        return Err(retry(Duration::ZERO, PinnedRecoveryStep::Refresh));
                    }
                    return Err(self.retire_pinned_grant(name, pin).await);
                }
                (
                    bearer,
                    expires_at,
                    refreshable,
                    PinnedRecoveryStep::VerifyRefreshed,
                )
            } else {
                (
                    OAuthBearer {
                        desktop,
                        ..OAuthBearer::expiring(
                            token.token.access_token,
                            grant,
                            token.token.expires_at,
                        )
                    },
                    token.token.expires_at,
                    token.token.refresh_token.is_some(),
                    step,
                )
            };
        let server = McpServer::connect_with_routing(
            name,
            config.clone(),
            Arc::clone(&self.pending_oauth_urls),
            Arc::new(std::sync::RwLock::new(Some(bearer))),
            routing,
        )
        .await?;
        let handshake = fence.network(server.handshake_guarded(Some(&guard))).await;
        let eligibility_unavailable = || HandshakeFailure::Temporary {
            message: TransportError::NativeEligibilityStoreUnavailable.to_string(),
            retry_after: None,
        };
        let failure = match handshake {
            ConnectionIo::Current(Ok(())) if server.installed_grant() == Some(grant) => {
                match guard.check_current().await {
                    Ok(true) => return Ok(server),
                    Ok(false) => HandshakeFailure::Other(unavailable()),
                    Err(NativeEligibilityStoreUnavailable) => eligibility_unavailable(),
                }
            }
            ConnectionIo::Current(Err(McpRequestError::Transport(
                TransportError::NativeEligibilityStoreUnavailable,
            ))) => eligibility_unavailable(),
            ConnectionIo::Current(Ok(())) | ConnectionIo::Superseded(_) => {
                HandshakeFailure::Other(unavailable())
            }
            ConnectionIo::Current(Err(error)) => HandshakeFailure::classify(error, name),
        };
        let cleanup = fence.network(server.transport.shutdown_pinned()).await;
        match cleanup {
            ConnectionIo::Current(Err(_)) | ConnectionIo::Superseded(Err(_)) => {
                return Err(ConnectFailure {
                    message: "Pinned native MCP session could not be quiesced".into(),
                    teardown_retry: Some(ConnectTeardown::Other(server)),
                    retry: None,
                });
            }
            ConnectionIo::Superseded(Ok(())) => return Err(unavailable().into()),
            ConnectionIo::Current(Ok(())) => {}
        }
        let current = guard.check_current().await;
        if matches!(current, Ok(false)) {
            return Err(unavailable().into());
        }
        if let HandshakeFailure::Unauthorized { message, .. } = &failure {
            if matches!(handshake_step, PinnedRecoveryStep::Reconnect)
                || (refreshable && phoenix_time::utc_now().timestamp() >= expires_at)
            {
                return Err(ConnectFailure {
                    message: message.clone(),
                    teardown_retry: None,
                    retry: Some(ConnectRetry {
                        minimum: Duration::ZERO,
                        action: OAuthHandshakeAction::Pinned(pin, PinnedRecoveryStep::Refresh),
                        plan: None,
                    }),
                });
            }
            if current.is_err() {
                return Err(retry(Duration::ZERO, PinnedRecoveryStep::RetireRejected));
            }
            return Err(self.retire_pinned_grant(name, pin).await);
        }
        Err(failure.into_connect_failure(
            None,
            OAuthHandshakeAction::Pinned(pin, handshake_step),
            None,
        ))
    }

    fn clear_unpersisted_refresh_for(&self, name: &str, grant: McpOAuthGrantId) {
        self.oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .retain(|slot, refresh| slot != name || refresh.predecessor != grant);
    }

    async fn retire_pinned_grant(&self, name: &str, pin: NativeGrantPin) -> ConnectFailure {
        let store = self.oauth.store();
        let retirement = match store.token(name).await {
            Ok(Some(saved)) if saved.grant_id == pin.id && is_management_grant(&saved.token) => {
                self.clear_unpersisted_refresh_for(name, pin.id);
                return "Pinned Gmail Desktop management grant was rejected; the local grant was retained".to_owned().into();
            }
            Ok(_) => store.delete_grant(name, pin.id).await,
            Err(error) => Err(error),
        };
        match retirement {
            Ok(()) => {
                self.clear_unpersisted_refresh_for(name, pin.id);
                "Pinned native MCP OAuth grant was rejected"
                    .to_owned()
                    .into()
            }
            Err(_) => ConnectFailure {
                message: "Could not discard rejected native MCP OAuth grant".into(),
                teardown_retry: None,
                retry: Some(ConnectRetry {
                    minimum: Duration::ZERO,
                    action: OAuthHandshakeAction::Pinned(pin, PinnedRecoveryStep::RetireRejected),
                    plan: None,
                }),
            },
        }
    }

    fn observe_session_reset(
        &self,
        name: String,
        handle: &SupervisorHandle,
        reset: Arc<SessionReset>,
        pin: Option<NativeGrantPin>,
    ) {
        let mut snapshots = handle.subscribe();
        // Idle observation must not keep the manager or supervisor mailbox alive.
        let servers = Arc::downgrade(&self.servers);
        let disabled_servers = Arc::clone(&self.disabled_servers);
        let reload_serial = Arc::clone(&self.reload_serial);
        let pending_oauth_urls = Arc::clone(&self.pending_oauth_urls);
        let removal_errors = Arc::clone(&self.removal_errors);
        let native_oauth_config_reader = Arc::clone(&self.native_oauth_config_reader);
        let shared_ember_pins = Arc::clone(&self.shared_ember_pins);
        let shared_ember_pin_reader = Arc::clone(&self.shared_ember_pin_reader);
        let oauth = Arc::clone(&self.oauth);
        #[cfg(test)]
        let background_tasks = Arc::clone(&self.background_tasks);
        tokio::spawn(async move {
            loop {
                if !ready_reset_transport(&snapshots.borrow(), &reset) {
                    return;
                }
                tokio::select! {
                    () = reset.notify.notified() => {},
                    result = snapshots.changed() => {
                        if result.is_err() { return; }
                        continue;
                    }
                }
                let Some(cause) = reset.pending.lock().unwrap().take() else {
                    continue;
                };
                let Some(servers) = servers.upgrade() else {
                    return;
                };
                let Some(handle) = servers.read().await.get(&name).cloned() else {
                    return;
                };
                let current = handle.snapshot();
                if !ready_reset_transport(&current, &reset) {
                    return;
                }
                if !current_reset_evidence(&current, cause) {
                    continue;
                }
                let manager = Self {
                    servers,
                    disabled_servers: disabled_servers.clone(),
                    reload_serial: reload_serial.clone(),
                    pending_oauth_urls: pending_oauth_urls.clone(),
                    removal_errors: removal_errors.clone(),
                    native_oauth_config_reader: native_oauth_config_reader.clone(),
                    shared_ember_pins: shared_ember_pins.clone(),
                    shared_ember_pin_reader: shared_ember_pin_reader.clone(),
                    #[cfg(test)]
                    background_tasks: background_tasks.clone(),
                    oauth: oauth.clone(),
                };
                if let Some(pin) = pin {
                    manager
                        .recover_pinned_binding(
                            &McpConnectionBinding {
                                server_name: name.clone(),
                                handle: handle.clone(),
                                epoch: current.epoch,
                                config: current.config,
                                native_grant: Some(pin),
                            },
                            PinnedRecoveryStep::Reconnect,
                        )
                        .await;
                } else {
                    let _ = manager
                        .recover_actor(&name, &handle, current.epoch, None)
                        .await;
                }
                let after = handle.snapshot();
                if cause == ResetCause::Session
                    && after.epoch != current.epoch
                    && ready_reset_transport(&after, &reset)
                {
                    reset.signal(ResetCause::Session);
                }
            }
        });
    }

    fn spawn_connect_retry(
        &self,
        name: String,
        config: McpServerConfig,
        handle: SupervisorHandle,
        epoch: u64,
        delay: Duration,
        retry: ConnectRetry,
    ) {
        let manager = self.clone();
        self.spawn_background(async move {
            if Self::wait_scheduled_retry(&handle, epoch, delay).await {
                let _ = manager
                    .connect_actor_owned(
                        &name,
                        &config,
                        &handle,
                        epoch,
                        retry.action,
                        retry.plan.as_ref(),
                    )
                    .await;
            }
        });
    }

    async fn wait_scheduled_retry(handle: &SupervisorHandle, epoch: u64, delay: Duration) -> bool {
        let mut snapshots = handle.subscribe();
        let timer = async {
            match phoenix_time::timer::Instant::now().checked_add(delay) {
                Some(deadline) => phoenix_time::timer::sleep_until(deadline).await,
                // A valid but unrepresentable Retry-After must not panic or retry early.
                None => futures::future::pending::<()>().await,
            }
        };
        tokio::pin!(timer);
        loop {
            let snapshot = snapshots.borrow().clone();
            if snapshot.epoch != epoch || snapshot.next_retry_at.is_none() {
                return false;
            }
            tokio::select! {
                () = &mut timer => break,
                changed = snapshots.changed() => { if changed.is_err() { return false; } }
            }
        }
        handle.begin_retry(epoch).await
    }

    async fn discard_stale_connection(
        handle: &SupervisorHandle,
        epoch: u64,
        result: Result<McpServer, ConnectFailure>,
    ) {
        match result {
            Ok(server) => {
                handle.publish(epoch, server).await;
            }
            Err(failure) => {
                let retry = match failure.teardown_retry {
                    Some(ConnectTeardown::Refresh(cleanup)) => Some(cleanup.server),
                    Some(ConnectTeardown::Other(server)) => Some(server),
                    Some(ConnectTeardown::Quiescence { server, .. }) => {
                        handle
                            .retain_quiescence_failure(epoch, failure.message, server, None)
                            .await;
                        return;
                    }
                    None => None,
                };
                handle
                    .fail_with_teardown_retry(epoch, failure.message, retry)
                    .await;
            }
        }
    }

    async fn extend_oauth_plan(
        &self,
        name: &str,
        config: &McpServerConfig,
        plan: &mut OAuthRetryPlan,
        retained_without_bearer: Option<McpOAuthGrantId>,
    ) {
        extend_unique(
            &mut plan.scopes,
            configured_oauth_scopes(config).iter().map(String::as_str),
        );
        if let Ok(Some(token)) = self.oauth.store().token(name).await {
            if retained_without_bearer != Some(token.grant_id) {
                extend_unique(
                    &mut plan.scopes,
                    token.token.scopes.iter().map(String::as_str),
                );
            }
        }
        if let Some(scope) = plan
            .www_authenticate
            .as_deref()
            .and_then(|challenge| oauth::parse_bearer_challenge(challenge).remove("scope"))
        {
            extend_unique(&mut plan.scopes, scope.split_whitespace());
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn resume_oauth_refresh_owned(
        &self,
        name: &str,
        config: &McpServerConfig,
        handle: &SupervisorHandle,
        epoch: u64,
        error: String,
        cleanup: OAuthRefreshContinuation,
        fence: ConnectionFence,
    ) -> Result<(), String> {
        let OAuthRefreshContinuation {
            server,
            mut plan,
            minimum,
        } = cleanup;
        self.extend_oauth_plan(name, config, &mut plan, server.legacy_without_bearer)
            .await;
        if !handle
            .retain_oauth_handshake_failure(epoch, error.clone(), server, plan.clone())
            .await
        {
            return Err("MCP connection was superseded".to_owned());
        }
        let permit = RecoveryPermit {
            epoch,
            config: config.clone(),
        };
        drop(fence);
        self.spawn_refresh_retry(
            name.to_owned(),
            handle.clone(),
            permit,
            plan.www_authenticate,
            error.clone(),
            minimum,
        );
        Err(error)
    }

    async fn reviewed_management_restore(
        &self,
        name: &str,
        config: &McpServerConfig,
    ) -> Option<NativeGrantPin> {
        let url = oauth_resource_url(config)?;
        let (_, pin) = self
            .native_slot_access()
            .management_pin(name, url, config)
            .await?;
        let saved = self.oauth.store().token(name).await.ok()??;
        (saved.grant_id == pin.grant_id && is_management_grant(&saved.token)).then_some(
            NativeGrantPin {
                id: pin.grant_id,
                audience: NativeGrantAudience::Ember,
            },
        )
    }

    async fn begin_actor_connect(
        &self,
        name: String,
        config: McpServerConfig,
        handle: SupervisorHandle,
    ) -> Result<tokio::task::JoinHandle<()>, String> {
        if handle.snapshot().config == config {
            if let Some((permit, plan)) = handle.retry_oauth().await {
                if let Some(challenge) = plan.www_authenticate.as_deref().filter(|challenge| {
                    required_sign_in(&config).is_some()
                        && oauth::is_insufficient_scope_challenge(challenge)
                }) {
                    self.step_up_authorization_locked(
                        &name,
                        &handle,
                        &permit,
                        challenge,
                        Some(plan.clone()),
                    )
                    .await?;
                    return Err("authorization required; open MCP status to sign in".to_owned());
                }
                let result = begin_oauth_flow(
                    &self.oauth,
                    &self.pending_oauth_urls,
                    &name,
                    &config,
                    plan.www_authenticate.as_deref(),
                    plan.scopes.clone(),
                )
                .await;
                let error = match result {
                    Ok(_) => {
                        let error = "authorization required; open MCP status to sign in".to_owned();
                        match self
                            .await_owned_oauth_flow(&name, &handle, permit.epoch, error.clone())
                            .await
                        {
                            Ok(()) => error,
                            Err(error) => {
                                handle.deny_oauth(permit.epoch, error.clone(), plan).await;
                                error
                            }
                        }
                    }
                    Err(error) => {
                        let error = error.to_string();
                        handle.deny_oauth(permit.epoch, error.clone(), plan).await;
                        error
                    }
                };
                return Err(error);
            }
        }
        let epoch = handle.reconfigure(config.clone()).await?;
        let action = self
            .reviewed_management_restore(&name, &config)
            .await
            .map_or(OAuthHandshakeAction::Refresh, |pin| {
                OAuthHandshakeAction::Pinned(pin, PinnedRecoveryStep::Reconnect)
            });
        Ok(self.begin_actor_connect_at_epoch(name, &config, handle, epoch, action, None))
    }

    #[must_use = "await the handle when MCP tools must be ready before continuing"]
    pub fn start_background_discovery(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(error) = manager.reload().await {
                tracing::warn!(%error, "MCP configuration could not be loaded");
                return;
            }
            let handles: Vec<SupervisorHandle> =
                manager.servers.read().await.values().cloned().collect();
            let settles =
                futures::future::join_all(handles.iter().map(SupervisorHandle::wait_for_settled));
            let _ = phoenix_time::timer::timeout(CONNECT_TIMEOUT, settles).await;
        })
    }

    async fn expire_finished_oauth_listeners(&self) {
        let expired: Vec<String> = {
            let listeners = self.oauth.loopback_listeners.lock().unwrap();
            let pending = self.oauth.pending.lock().unwrap();
            listeners
                .iter()
                .filter(|(_, handle)| handle.is_finished())
                .filter_map(|(name, _)| pending.get(name).map(|flow| flow.state_nonce.clone()))
                .collect()
        };
        for nonce in expired {
            let _ = self
                .cancel_oauth_authorization(&nonce, OAuthCancellation::ListenerExpired)
                .await;
        }
    }

    /// Classify one configured server from the current supervisor snapshot, without I/O
    /// to the server or changing any OAuth state. Used only for operator inspection.
    pub async fn broker_review_source(&self, name: &str) -> BrokerReviewSource {
        let Some(handle) = self.servers.read().await.get(name).cloned() else {
            return BrokerReviewSource::Unknown;
        };
        let snapshot = handle.snapshot();
        if matches!(snapshot.state, SupervisorState::Removed) {
            return BrokerReviewSource::Unknown;
        }
        match snapshot.config {
            McpServerConfig::Stdio { .. } => BrokerReviewSource::Stdio,
            McpServerConfig::Http {
                auth: HttpAuth::Static(_),
                ..
            } => BrokerReviewSource::Static,
            McpServerConfig::Http { url, .. } => BrokerReviewSource::Http(url),
        }
    }

    pub async fn status(&self) -> Vec<McpServerStatus> {
        self.status_with_owner_replacement(false).await
    }

    /// Include refresh-bound confirmation data only for a verified direct local owner.
    #[allow(clippy::too_many_lines)]
    pub async fn status_with_owner_replacement(&self, direct_owner: bool) -> Vec<McpServerStatus> {
        self.expire_finished_oauth_listeners().await;
        let handles: Vec<(String, SupervisorHandle)> = self
            .servers
            .read()
            .await
            .iter()
            .map(|(name, handle)| (name.clone(), handle.clone()))
            .collect();
        let disabled = self.disabled_servers.read().await.clone();
        let redirect_warning = self.oauth.redirect_warning();
        let pending_urls = self.pending_oauth_urls.read().await.clone();
        let mut saved_desktop: std::collections::BTreeMap<_, _> = if direct_owner {
            match self.oauth.store().removable_gmail_desktop_grants().await {
                Ok(entries) => entries.into_iter().collect(),
                Err(error) => {
                    tracing::warn!(%error, "Could not read saved Gmail Desktop grant inventory");
                    BTreeMap::new()
                }
            }
        } else {
            BTreeMap::new()
        };
        let mut statuses = Vec::new();
        for (name, handle) in handles {
            let Some(snapshot) = handle.status().await else {
                continue;
            };
            let pending_url = snapshot
                .pending_oauth_url
                .clone()
                .or_else(|| pending_urls.get(&name).cloned());
            let tools = match &snapshot.state {
                SupervisorState::Ready(_) if snapshot.config.shares_ember_tools() => self
                    .cached_shared_ember_tools(&name)
                    .await
                    .unwrap_or_default(),
                SupervisorState::Ready(server) if !server.transport.requires_reviewed_pin() => {
                    server.tools()
                }
                SupervisorState::Ready(_)
                | SupervisorState::Connecting
                | SupervisorState::Recovering
                | SupervisorState::Failed
                | SupervisorState::Removed => Vec::new(),
            };
            let (state, last_error) = match &snapshot.state {
                SupervisorState::Ready(_) if pending_url.is_some() => {
                    (McpConnState::Unauthorized, None)
                }
                SupervisorState::Ready(_) => (McpConnState::Ready, None),
                SupervisorState::Recovering if snapshot.pending_oauth_url.is_some() => {
                    (McpConnState::Unauthorized, None)
                }
                SupervisorState::Failed => (McpConnState::Failed, snapshot.last_error.clone()),
                SupervisorState::Connecting | SupervisorState::Recovering
                    if pending_url.is_some() =>
                {
                    (McpConnState::Unauthorized, None)
                }
                SupervisorState::Connecting => {
                    (McpConnState::Connecting, snapshot.last_error.clone())
                }
                SupervisorState::Recovering => {
                    (McpConnState::Recovering, snapshot.last_error.clone())
                }
                SupervisorState::Removed => continue,
            };
            let saved_desktop_grant = saved_desktop.remove(&name);
            let (state, pending_url) = if saved_desktop_grant.is_some() && tools.is_empty() {
                (McpConnState::Dormant, None)
            } else {
                (state, pending_url)
            };
            let ready_reauthorization = if state == McpConnState::Ready {
                self.ready_reauthorization_status(&name, &handle, snapshot.epoch)
                    .await
            } else {
                ReadyReauthorizationStatus::NoPendingAttempt
            };
            let repair = if state == McpConnState::Ready
                && matches!(
                    ready_reauthorization,
                    ReadyReauthorizationStatus::NoPendingAttempt
                ) {
                self.ready_reauthorization_target(&name, direct_owner).await
            } else {
                None
            };
            let fresh_permissions_predecessor = if let Some(grant) = repair
                .as_ref()
                .filter(|_| direct_owner)
                .and_then(reauthorize::ReadyReauthorization::fresh_predecessor)
            {
                self.fresh_legacy_target(&name, grant).await.map(|_| grant)
            } else {
                None
            };
            statuses.push(McpServerStatus {
                name: name.clone(),
                state,
                transport: snapshot.config.transport_kind(),
                auth: if pending_url.is_some() {
                    McpAuthKind::Oauth
                } else {
                    snapshot.config.auth_kind()
                },
                tool_count: tools.len(),
                tools: tools.iter().map(|tool| tool.name.clone()).collect(),
                enabled: !disabled.contains(&name),
                can_reauthorize: repair.is_some(),
                fresh_permissions_predecessor,
                reauthorization_adds_gmail_permissions: repair
                    .as_ref()
                    .is_some_and(|attempt| attempt.management_upgrade().is_some()),
                replacement_predecessor: repair
                    .as_ref()
                    .and_then(reauthorize::ReadyReauthorization::replacement_predecessor),
                saved_desktop_grant,
                reauthorization_login_expired: repair.is_some_and(|attempt| attempt.login_expired),
                ready_reauthorization,
                pending_oauth_url: pending_url,
                last_error,
                next_retry_at: snapshot.next_retry_at,
                auth_redirect_warning: matches!(state, McpConnState::Unauthorized)
                    .then(|| redirect_warning.clone())
                    .flatten(),
            });
        }
        let removal_errors = self.removal_errors.read().await;
        let names: std::collections::BTreeSet<_> = removal_errors
            .keys()
            .chain(saved_desktop.keys())
            .cloned()
            .collect();
        for name in names {
            let grant = saved_desktop.remove(&name);
            let error = removal_errors.get(&name).cloned();
            if let Some(status) = statuses.iter_mut().find(|status| status.name == name) {
                if status.last_error.is_none() {
                    status.last_error = error;
                }
                continue;
            }
            statuses.push(McpServerStatus {
                enabled: grant.is_none() && !disabled.contains(&name),
                name,
                state: if grant.is_some() {
                    McpConnState::Dormant
                } else {
                    McpConnState::Failed
                },
                transport: McpTransportKind::Http,
                auth: McpAuthKind::Oauth,
                tool_count: 0,
                tools: vec![],
                can_reauthorize: false,
                fresh_permissions_predecessor: None,
                reauthorization_adds_gmail_permissions: false,
                replacement_predecessor: None,
                reauthorization_login_expired: false,
                saved_desktop_grant: grant,
                ready_reauthorization: ReadyReauthorizationStatus::NoPendingAttempt,
                pending_oauth_url: None,
                last_error: error,
                next_retry_at: None,
                auth_redirect_warning: None,
            });
        }
        statuses
    }

    /// Read cached catalogs without I/O. None means unverified, including a
    /// ready connection whose catalog has been invalidated by a notification.
    pub async fn cached_tool_catalogs(&self) -> Vec<(String, Option<Vec<McpToolDef>>)> {
        let handles = self.servers.read().await.clone();
        let mut catalogs = Vec::with_capacity(handles.len());
        for (name, handle) in handles {
            let snapshot = handle.snapshot();
            let tools = match snapshot.state {
                SupervisorState::Ready(_) if snapshot.config.shares_ember_tools() => {
                    self.cached_shared_ember_tools(&name).await
                }
                SupervisorState::Ready(server) if !server.transport.requires_reviewed_pin() => {
                    let tools = server.tools();
                    (!server.tools_changed.load(Ordering::Acquire)).then_some(tools)
                }
                SupervisorState::Ready(_)
                | SupervisorState::Connecting
                | SupervisorState::Recovering
                | SupervisorState::Failed
                | SupervisorState::Removed => None,
            };
            catalogs.push((name, tools));
        }
        catalogs
    }

    pub async fn tool_definitions(self: &Arc<Self>) -> Vec<(String, McpToolDef)> {
        self.tool_definitions_in_catalog(McpCatalog::Ordinary).await
    }

    /// Discover live tools from global user configuration, excluding Ember-shared grants.
    pub async fn user_catalog_tool_definitions(self: &Arc<Self>) -> Vec<(String, McpToolDef)> {
        self.tool_definitions_in_catalog(McpCatalog::User).await
    }

    async fn tool_definitions_in_catalog(
        self: &Arc<Self>,
        catalog: McpCatalog,
    ) -> Vec<(String, McpToolDef)> {
        let handles: Vec<(String, SupervisorHandle)> = self
            .servers
            .read()
            .await
            .iter()
            .map(|(name, handle)| (name.clone(), handle.clone()))
            .collect();
        let mut definitions = Vec::new();
        for (name, handle) in handles {
            if self.disabled_servers.read().await.contains(&name) {
                continue;
            }
            let snapshot = handle.snapshot();
            if !catalog.includes(&snapshot) {
                continue;
            }
            if snapshot.config.shares_ember_tools() {
                if let Some(tools) = self.shared_ember_definitions(&name).await {
                    definitions.extend(tools.into_iter().map(|tool| (name.clone(), tool)));
                }
                continue;
            }
            let Ok(mut outcome) = handle.inspect_in_catalog(catalog).await else {
                continue;
            };
            if outcome.epoch != handle.snapshot().epoch {
                let Ok(current) = handle.inspect_in_catalog(catalog).await else {
                    continue;
                };
                outcome = current;
            }
            if outcome.result.is_err()
                && outcome.recoverable
                && self
                    .recover_actor_in_catalog(&name, &handle, outcome.epoch, None, catalog)
                    .await
                    .is_ok()
            {
                let Ok(retry) = handle.inspect_in_catalog(catalog).await else {
                    continue;
                };
                outcome = retry;
            }
            if self.disabled_servers.read().await.contains(&name) {
                continue;
            }
            let handles = self.servers.read().await;
            if !handles
                .get(&name)
                .is_some_and(|current| current.same_actor(&handle))
            {
                continue;
            }
            let snapshot = handle.snapshot();
            if !matches!(snapshot.state, SupervisorState::Ready(_))
                || snapshot.epoch != outcome.epoch
                || !catalog.includes(&snapshot)
                || snapshot.config.shares_ember_tools()
            {
                continue;
            }
            let tools = outcome.result.ok();
            if let Some(tools) = tools {
                definitions.extend(
                    tools
                        .into_iter()
                        .map(|definition| (name.clone(), definition)),
                );
            }
        }
        definitions
    }

    /// # Errors
    /// Returns an error when the server is unavailable or the tool call fails.
    pub async fn call_tool(
        self: &Arc<Self>,
        server_name: &str,
        tool_name: &str,
        arguments: Value,
    ) -> Result<String, String> {
        self.call_tool_cancellable(server_name, tool_name, arguments, CancellationToken::new())
            .await
            .map_err(|error| match error {
                McpToolCallError::Cancelled => {
                    format!("MCP server '{server_name}': tool call cancelled")
                }
                McpToolCallError::Failed(message) => message,
            })
    }

    /// Call at most once, preserving whether local readiness prevented dispatch.
    /// A dispatched call is never replayed after transport or authentication failure.
    /// # Errors
    /// Returns `NotDispatched` for local setup refusal, otherwise `Uncertain`.
    pub async fn call_tool_once(
        self: &Arc<Self>,
        server_name: &str,
        tool_name: &str,
        arguments: Value,
        expected_schema: Value,
    ) -> Result<String, McpOneShotError> {
        let binding = self.bind_slot(server_name).await?;
        self.call_tool_once_bound(&binding, tool_name, arguments, expected_schema)
            .await
    }

    /// Remove an explicitly identified local protected Gmail Desktop grant. A connected actor
    /// is not required; deleting the row fences every management dispatch.
    ///
    /// # Errors
    /// Returns an error if the credential store cannot read or delete the grant.
    pub async fn remove_saved_gmail_desktop_grant(
        &self,
        name: &str,
        expected: RemovableGmailDesktopGrant,
    ) -> Result<bool, String> {
        let gate = self.oauth.mutation_gate(name);
        let _serial = gate.lock().await;
        if !self
            .oauth
            .store()
            .remove_protected_gmail_desktop_grant(name, expected)
            .await?
        {
            return Ok(false);
        }
        if expected.kind == RemovableGmailDesktopGrantKind::BlockedLegacy {
            return Ok(true);
        }
        self.clear_unpersisted_refresh_for(name, expected.grant_id);
        let handle = self.servers.read().await.get(name).cloned();
        if let Some(handle) = handle {
            let snapshot = handle.snapshot();
            if matches!(snapshot.state, SupervisorState::Ready(server)
                if server.transport.requires_reviewed_pin()
                    && server.installed_grant() == Some(expected.grant_id))
            {
                handle
                    .fail(
                        snapshot.epoch,
                        "Saved Gmail Desktop management login removed".into(),
                    )
                    .await;
            }
        }
        Ok(true)
    }

    /// Identify the grant currently saved for a trusted, native HTTP OAuth server.
    pub async fn review_native_oauth_grant(&self, server: &str) -> NativeOAuthGrantReview {
        if let Ok(Some(saved)) = self.oauth.store().token(server).await {
            if is_management_grant(&saved.token) {
                if self.disabled_servers.read().await.contains(server)
                    || !self
                        .oauth
                        .store()
                        .pending_removals()
                        .await
                        .is_ok_and(|names| !names.iter().any(|name| name == server))
                {
                    return NativeOAuthGrantReview::SavedManagementIneligible(saved.grant_id);
                }
                let Some(config) = self
                    .read_trusted_native_config()
                    .and_then(|mut configs| configs.remove(server))
                else {
                    return NativeOAuthGrantReview::SavedManagementIneligible(saved.grant_id);
                };
                let (Some(required), Some(url)) =
                    (required_sign_in(&config), oauth_resource_url(&config))
                else {
                    return NativeOAuthGrantReview::SavedManagementIneligible(saved.grant_id);
                };
                if matches_pinned_required_grant(required, url, &saved.token)
                    && self
                        .oauth
                        .gmail_desktop_dispatch(server, &config)
                        .is_some_and(|desktop| desktop.is_current())
                {
                    return NativeOAuthGrantReview::ReviewRequired(saved.grant_id);
                }
                return NativeOAuthGrantReview::SavedManagementIneligible(saved.grant_id);
            }
        }
        let Ok(binding) = self.bind_connection(server).await else {
            return NativeOAuthGrantReview::Unavailable;
        };
        let Ok(Some((candidate, snapshot))) = self
            .native_slot_access()
            .current_candidate_checked(
                server,
                &binding.config,
                binding.handle.incarnation,
                binding.epoch,
                NativeSlotPurpose::Dispatch,
                NativeGrantAudience::Ember,
            )
            .await
        else {
            return NativeOAuthGrantReview::Unavailable;
        };
        let SupervisorState::Ready(transport) = snapshot.state else {
            return NativeOAuthGrantReview::Unavailable;
        };
        let (id, review) = match candidate {
            NativeOAuthGrantCandidate::RefreshBound(id) => {
                (id, NativeOAuthGrantReview::ReviewRequired(id))
            }
            NativeOAuthGrantCandidate::Legacy(id) => {
                (id, NativeOAuthGrantReview::ReauthorizationRequired)
            }
        };
        if transport.is_alive()
            && transport.installed_grant() == Some(id)
            && !self.disabled_servers.read().await.contains(server)
        {
            review
        } else {
            NativeOAuthGrantReview::Unavailable
        }
    }

    /// Bind an eligible trusted native OAuth grant to one ready endpoint.
    pub async fn bind_native_oauth(
        &self,
        server: &str,
        endpoint: &str,
        grant: McpOAuthGrantId,
    ) -> Option<McpConnectionBinding> {
        let binding = self.bind_connection(server).await.ok()?;
        self.pin_native_oauth(binding, endpoint, grant, NativeGrantAudience::Named)
            .await
    }

    /// Bind Ember's reviewed pin. The caller must have matched Ember's persisted
    /// identity and trusted per-tool activation before using this entry point.
    pub async fn bind_ember_native_oauth(
        &self,
        server: &str,
        endpoint: &str,
        grant: McpOAuthGrantId,
    ) -> Option<McpConnectionBinding> {
        let binding = self.bind_slot(server).await.ok()?;
        self.pin_native_oauth(binding, endpoint, grant, NativeGrantAudience::Ember)
            .await
    }

    fn shared_ember_pin(&self, binding: &McpConnectionBinding) -> Option<Arc<NativeOAuthToolPin>> {
        if !binding.config.shares_ember_tools() {
            return None;
        }
        self.native_slot_access()
            .read_ember_pin(&binding.server_name)
    }

    /// Passive ordinary tool observation. Never fetches a catalog or starts recovery.
    ///
    /// # Panics
    /// Panics if the internal tool catalog lock is poisoned.
    pub async fn observe_cached_ordinary_tool(
        &self,
        slot: &str,
        tool: &str,
        saved: Option<(McpOAuthGrantId, &str)>,
    ) -> CachedOrdinaryAccess {
        use CachedOrdinaryAccess::{Selected, SharedReviewRequired, Unavailable};
        let Ok(binding) = self.bind_connection(slot).await else {
            return Unavailable;
        };
        if binding.config.shares_ember_tools() {
            let Some(pin) = self.shared_ember_pin(&binding) else {
                return SharedReviewRequired;
            };
            let endpoint_matches = matches!(&binding.config, McpServerConfig::Http { url, .. } if url == &pin.endpoint);
            if !endpoint_matches
                || !pin.allows_tool(tool)
                || saved.is_some_and(|(id, _)| id != pin.grant_id)
            {
                return SharedReviewRequired;
            }
            return if self
                .cached_shared_ember_tools(slot)
                .await
                .is_some_and(|tools| tools.iter().any(|candidate| candidate.name == tool))
            {
                Selected {
                    saved_grant_matches: saved.is_some_and(|(id, resource)| {
                        id == pin.grant_id && oauth::canonical_resource(&pin.endpoint) == resource
                    }),
                }
            } else {
                Unavailable
            };
        }
        if self.pending_oauth_urls.read().await.contains_key(slot) {
            return Unavailable;
        }
        let snapshot = binding.handle.snapshot();
        let SupervisorState::Ready(server) = &snapshot.state else {
            return Unavailable;
        };
        let catalog = server.tools.read().unwrap();
        if snapshot.epoch == binding.epoch
            && server.is_alive()
            && !server.transport.requires_reviewed_pin()
            && catalog
                .current(catalog.listing.as_ref())
                .is_some_and(|tools| tools.iter().any(|candidate| candidate.name == tool))
        {
            Selected {
                saved_grant_matches: saved.is_some_and(|(id, resource)| {
                    server.matches_ordinary_saved_status(id, resource)
                }),
            }
        } else {
            Unavailable
        }
    }

    /// Check whether an expired saved grant still belongs to the current native slot.
    /// No recovery, catalog fetch, or provider call is performed.
    pub async fn observe_expired_named_binding(
        &self,
        slot: &str,
        pin: &NativeOAuthToolPin,
    ) -> bool {
        let Ok(binding) = self.bind_connection(slot).await else {
            return false;
        };
        if !matches!(&binding.config, McpServerConfig::Http {
            url, auth: HttpAuth::OAuth(_), ..
        } if url == &pin.endpoint)
        {
            return false;
        }
        let snapshot = self
            .native_slot_access()
            .current_native_snapshot(
                &self.oauth,
                slot,
                &binding.config,
                binding.handle.incarnation,
                binding.epoch,
            )
            .await;
        matches!(snapshot.as_ref().map(|snapshot| &snapshot.state),
            Some(SupervisorState::Ready(server)) if server.matches_replacement_predecessor(pin.grant_id))
    }

    /// Observe a named tool's exact configured reference and cached serving
    /// catalog. Unlike bind/dispatch, this cannot start provider recovery.
    ///
    /// # Panics
    /// Panics if the internal bearer lock is poisoned.
    pub async fn observe_cached_named_tool(
        &self,
        slot: &str,
        tool: &str,
        pin: &NativeOAuthToolPin,
    ) -> bool {
        if !pin.allows_tool(tool) {
            return false;
        }
        let Ok(mut binding) = self.bind_connection(slot).await else {
            return false;
        };
        let McpServerConfig::Http {
            url,
            auth: HttpAuth::OAuth(_),
            ..
        } = &binding.config
        else {
            return false;
        };
        if *url != pin.endpoint {
            return false;
        }
        binding.native_grant = Some(NativeGrantPin {
            id: pin.grant_id,
            audience: NativeGrantAudience::Named,
        });
        let Ok(server) = self.verify_native_binding(&binding).await else {
            return false;
        };
        let usable = server
            .oauth_bearer
            .read()
            .unwrap()
            .as_ref()
            .is_some_and(|bearer| {
                bearer.grant_id == pin.grant_id
                    && bearer.is_unexpired()
                    && !bearer.suspended
                    && !bearer.rejected
                    && bearer.can_dispatch()
            });
        usable
            && server
                .current_native_tools()
                .is_some_and(|tools| tools.iter().any(|candidate| candidate.name == tool))
    }

    async fn shared_ember_binding(
        &self,
        binding: McpConnectionBinding,
        tool: Option<&str>,
    ) -> Option<McpConnectionBinding> {
        let pin = self.shared_ember_pin(&binding)?;
        if tool.is_some_and(|name| !pin.allows_tool(name)) {
            return None;
        }
        self.pin_native_oauth(
            binding,
            &pin.endpoint,
            pin.grant_id,
            NativeGrantAudience::Ember,
        )
        .await
    }

    async fn shared_ember_definitions(self: &Arc<Self>, name: &str) -> Option<Vec<McpToolDef>> {
        let binding = self
            .shared_ember_binding(self.bind_slot(name).await.ok()?, None)
            .await?;
        let mut tools = self.bound_tool_definitions(&binding).await.ok()?;
        let pin = self.shared_ember_pin(&binding)?;
        tools.retain(|tool| pin.allows_tool(&tool.name));
        Some(tools)
    }

    async fn cached_shared_ember_tools(&self, name: &str) -> Option<Vec<McpToolDef>> {
        let binding = self.bind_connection(name).await.ok()?;
        let pin = self.shared_ember_pin(&binding)?;
        // Status inspection cannot initiate provider recovery.
        let McpServerConfig::Http { url, .. } = &binding.config else {
            return None;
        };
        if *url != pin.endpoint {
            return None;
        }
        let binding = McpConnectionBinding {
            native_grant: Some(NativeGrantPin {
                id: pin.grant_id,
                audience: NativeGrantAudience::Ember,
            }),
            ..binding
        };
        let mut tools = self
            .verify_native_binding(&binding)
            .await
            .ok()?
            .current_native_tools()?;
        tools.retain(|tool| pin.allows_tool(&tool.name));
        Some(tools)
    }

    async fn pin_native_oauth(
        &self,
        mut binding: McpConnectionBinding,
        endpoint: &str,
        grant: McpOAuthGrantId,
        audience: NativeGrantAudience,
    ) -> Option<McpConnectionBinding> {
        let McpServerConfig::Http {
            url,
            auth: HttpAuth::OAuth(_),
            ..
        } = &binding.config
        else {
            return None;
        };
        if url != endpoint {
            return None;
        }
        binding.native_grant = Some(NativeGrantPin {
            id: grant,
            audience,
        });
        if matches!(binding.handle.snapshot().state, SupervisorState::Failed)
            && matches!(audience, NativeGrantAudience::Ember)
            && self
                .native_slot_access()
                .management_pin(&binding.server_name, endpoint, &binding.config)
                .await
                .is_some_and(|(_, pin)| pin.grant_id == grant)
        {
            self.recover_pinned_binding(&binding, PinnedRecoveryStep::Reconnect)
                .await;
            let current = self.bind_connection(&binding.server_name).await.ok()?;
            if current.handle.incarnation != binding.handle.incarnation
                || current.config != binding.config
            {
                return None;
            }
            binding = McpConnectionBinding {
                native_grant: binding.native_grant,
                ..current
            };
        }
        let actor = self.visible_native_binding_server(&binding).await.ok()?;
        if actor.installed_grant() != Some(grant) {
            self.recover_pinned_binding(&binding, PinnedRecoveryStep::Refresh)
                .await;
            return None;
        }
        Some(binding)
    }

    /// Inspect tool definitions through a still-current native OAuth pin.
    ///
    /// # Errors
    /// Returns an error if the grant or connection is no longer eligible, or
    /// if the server rejects or cannot complete the listing request.
    ///
    /// # Panics
    /// Panics if an internal authorization lock is poisoned or the verified
    /// binding cannot produce its dispatch guard.
    pub async fn bound_tool_definitions(
        self: &Arc<Self>,
        binding: &McpConnectionBinding,
    ) -> Result<Vec<McpToolDef>, McpOneShotError> {
        self.verify_native_binding(binding).await?;
        let guard = self
            .native_dispatch_guard(binding, None)
            .expect("verified native grant");
        let outcome = binding
            .handle
            .inspect_guarded(binding.epoch, guard)
            .await
            .map_err(McpOneShotError::NotDispatched)?;
        if outcome.epoch != binding.epoch || outcome.epoch != binding.handle.snapshot().epoch {
            return Err(McpOneShotError::NotDispatched(
                "Verified MCP connection was replaced".into(),
            ));
        }
        if matches!(
            &outcome.result,
            Err(McpRequestError::Transport(
                TransportError::Unauthorized { .. }
            ))
        ) {
            self.recover_pinned_binding(binding, PinnedRecoveryStep::Refresh)
                .await;
        } else if outcome.recoverable {
            self.recover_pinned_binding(binding, PinnedRecoveryStep::Reconnect)
                .await;
        }
        outcome.result.map_err(|error| match error {
            McpRequestError::Transport(TransportError::NotDispatched(message))
            | McpRequestError::NotDispatched(message) => McpOneShotError::NotDispatched(message),
            other @ (McpRequestError::Transport(_)
            | McpRequestError::Cancelled
            | McpRequestError::ToolRejected(_)
            | McpRequestError::Other(_)) => {
                McpOneShotError::Uncertain(other.into_message(&binding.server_name))
            }
        })?;
        let server = self.verify_native_binding(binding).await?;
        let mut tools = server.current_native_tools().ok_or_else(|| {
            McpOneShotError::NotDispatched("Verified MCP catalog is not current".into())
        })?;
        let selection = self
            .native_slot_access()
            .read_ember_pin(&binding.server_name);
        tools.retain(|tool| Self::allows_bound_tool(binding, selection.as_deref(), &tool.name));
        Ok(tools)
    }

    async fn verify_native_binding(
        &self,
        binding: &McpConnectionBinding,
    ) -> Result<Arc<McpServer>, McpOneShotError> {
        let server = self.visible_native_binding_server(binding).await?;
        if server.installed_grant() == binding.native_grant.map(|pin| pin.id) {
            Ok(server)
        } else {
            Err(McpOneShotError::NotDispatched(
                "Verified native MCP OAuth bearer is not installed".into(),
            ))
        }
    }

    async fn visible_native_binding_server(
        &self,
        binding: &McpConnectionBinding,
    ) -> Result<Arc<McpServer>, McpOneShotError> {
        let server = self
            .native_binding_server(binding, NativeSlotPurpose::Dispatch)
            .await?;
        if !server.is_alive()
            || self
                .disabled_servers
                .read()
                .await
                .contains(&binding.server_name)
        {
            return Err(McpOneShotError::NotDispatched(
                "Verified native MCP connection is retired or disabled".into(),
            ));
        }
        Ok(server)
    }

    async fn native_binding_server(
        &self,
        binding: &McpConnectionBinding,
        purpose: NativeSlotPurpose,
    ) -> Result<Arc<McpServer>, McpOneShotError> {
        let unavailable = || {
            McpOneShotError::NotDispatched(
                "Verified native MCP OAuth grant is no longer eligible".into(),
            )
        };
        let pin = binding.native_grant.ok_or_else(unavailable)?;
        let snapshot = self
            .native_slot_access()
            .current_slot(
                &binding.server_name,
                &binding.config,
                pin,
                binding.handle.incarnation,
                binding.epoch,
                purpose,
            )
            .await
            .ok_or_else(unavailable)?;
        if let SupervisorState::Ready(server) = snapshot.state {
            Ok(server)
        } else {
            Err(unavailable())
        }
    }

    fn native_slot_access(&self) -> NativeSlotAccess {
        NativeSlotAccess {
            servers: Arc::downgrade(&self.servers),
            oauth: Arc::downgrade(&self.oauth),
            pending_urls: Arc::clone(&self.pending_oauth_urls),
            config_reader: Arc::clone(&self.native_oauth_config_reader),
            shared_ember_pins: Arc::clone(&self.shared_ember_pins),
            shared_ember_pin_reader: Arc::clone(&self.shared_ember_pin_reader),
        }
    }

    fn allows_bound_tool(
        binding: &McpConnectionBinding,
        selection: Option<&NativeOAuthToolPin>,
        tool: &str,
    ) -> bool {
        let Some(grant) = binding.native_grant else {
            return false;
        };
        if !matches!(grant.audience, NativeGrantAudience::Ember) {
            return true;
        }
        match selection {
            Some(pin) => {
                oauth_resource_url(&binding.config) == Some(pin.endpoint.as_str())
                    && pin.grant_id == grant.id
                    && pin.allows_tool(tool)
            }
            None => !binding.config.shares_ember_tools(),
        }
    }

    fn native_dispatch_guard(
        self: &Arc<Self>,
        binding: &McpConnectionBinding,
        tool: Option<(&str, &Value)>,
    ) -> Option<NativeDispatchGuard> {
        let grant = binding.native_grant?.id;
        let manager = Arc::clone(self);
        let binding = binding.clone();
        let tool = tool.map(|(name, schema)| Arc::new((name.to_owned(), schema.clone())));
        Some(NativeDispatchGuard {
            grant,
            verify: Arc::new(move || {
                let manager = Arc::clone(&manager);
                let binding = binding.clone();
                let tool = tool.clone();
                Box::pin(async move {
                    let Ok(server) = manager.verify_native_binding(&binding).await else {
                        return Ok(false);
                    };
                    let Some((name, schema)) = tool.as_deref() else {
                        return Ok(true);
                    };
                    let selection = manager
                        .native_slot_access()
                        .read_ember_pin(&binding.server_name);
                    Ok(
                        Self::allows_bound_tool(&binding, selection.as_deref(), name)
                            && server.matches_current_schema(name, schema),
                    )
                })
            }),
        })
    }

    /// Capture one connection for identity verification and subsequent operations.
    /// # Errors
    /// Refuses missing, disabled or unready connections.
    pub async fn bind_connection(
        &self,
        server_name: &str,
    ) -> Result<McpConnectionBinding, McpOneShotError> {
        let binding = self.bind_slot(server_name).await?;
        let snapshot = binding.handle.snapshot();
        if snapshot.epoch != binding.epoch || !snapshot.is_ready() {
            return Err(McpOneShotError::NotDispatched(
                "MCP connection is not ready".into(),
            ));
        }
        Ok(binding)
    }

    async fn bind_slot(&self, server_name: &str) -> Result<McpConnectionBinding, McpOneShotError> {
        if self.disabled_servers.read().await.contains(server_name) {
            return Err(McpOneShotError::NotDispatched(format!(
                "MCP server '{server_name}' is disabled"
            )));
        }
        let handle = self
            .servers
            .read()
            .await
            .get(server_name)
            .cloned()
            .ok_or_else(|| {
                McpOneShotError::NotDispatched(format!(
                    "MCP server '{server_name}' is not connected"
                ))
            })?;
        let snapshot = handle.snapshot();
        Ok(McpConnectionBinding {
            server_name: server_name.into(),
            handle,
            epoch: snapshot.epoch,
            config: snapshot.config,
            native_grant: None,
        })
    }

    /// Dispatch once only on the exact connection previously verified by the caller.
    /// # Errors
    /// Connection replacement refuses dispatch; a dispatched result may be uncertain.
    pub async fn call_tool_once_bound(
        self: &Arc<Self>,
        binding: &McpConnectionBinding,
        tool_name: &str,
        arguments: Value,
        expected_schema: Value,
    ) -> Result<String, McpOneShotError> {
        self.call_tool_once_bound_cancellable(
            binding,
            tool_name,
            arguments,
            expected_schema,
            CancellationToken::new(),
        )
        .await
    }

    /// Dispatch once on the verified binding with cancellation and no replay.
    /// # Errors
    /// Rejects changes to the verified connection and reports rejected or uncertain calls.
    pub async fn call_tool_once_bound_cancellable(
        self: &Arc<Self>,
        binding: &McpConnectionBinding,
        tool_name: &str,
        arguments: Value,
        expected_schema: Value,
        cancel: CancellationToken,
    ) -> Result<String, McpOneShotError> {
        let deadline = binding.config.tool_call_deadline()?;
        self.dispatch_tool_once_bound(
            binding,
            tool_name,
            arguments,
            expected_schema,
            cancel,
            deadline,
            ToolResultMode::ProjectedText,
        )
        .await
    }

    /// Dispatch once on the verified binding and accept one text block of at most 16 KiB.
    /// # Errors
    /// Rejects connection or schema changes and invalid tool results. Errors omit provider details.
    pub async fn call_tool_once_bound_strict_text_cancellable(
        self: &Arc<Self>,
        binding: &McpConnectionBinding,
        tool_name: &str,
        arguments: Value,
        expected_schema: Value,
        cancel: CancellationToken,
    ) -> Result<String, McpOneShotError> {
        let deadline = binding.config.tool_call_deadline()?;
        self.dispatch_tool_once_bound(
            binding,
            tool_name,
            arguments,
            expected_schema,
            cancel,
            deadline,
            ToolResultMode::StrictText,
        )
        .await
        .map_err(|error| match error {
            McpOneShotError::NotDispatched(_) => {
                McpOneShotError::NotDispatched("Strict MCP tool call was not dispatched".into())
            }
            McpOneShotError::ToolRejected(_) => {
                McpOneShotError::ToolRejected("Strict MCP tool call was rejected".into())
            }
            McpOneShotError::Uncertain(_) => {
                McpOneShotError::Uncertain("Strict MCP tool call did not return valid text".into())
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_tool_once_bound(
        self: &Arc<Self>,
        binding: &McpConnectionBinding,
        tool_name: &str,
        arguments: Value,
        expected_schema: Value,
        cancel: CancellationToken,
        deadline: phoenix_time::timer::Instant,
        result_mode: ToolResultMode,
    ) -> Result<String, McpOneShotError> {
        let shared;
        let server_name = binding.server_name.as_str();
        let binding = if binding.config.shares_ember_tools() && binding.native_grant.is_none() {
            shared = tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                () = phoenix_time::timer::sleep_until(deadline) => None,
                result = self.shared_ember_binding(binding.clone(), Some(tool_name)) => result,
            }
            .ok_or_else(|| McpOneShotError::NotDispatched(SHARED_EMBER_UNAVAILABLE.into()))?;
            &shared
        } else {
            binding
        };
        let preflight = async {
            if self.disabled_servers.read().await.contains(server_name)
                || !self
                    .servers
                    .read()
                    .await
                    .get(server_name)
                    .is_some_and(|current| current.same_actor(&binding.handle))
            {
                return Err(McpOneShotError::NotDispatched(
                    "Verified MCP connection was removed or disabled".into(),
                ));
            }
            if binding.native_grant.is_some() {
                self.verify_native_binding(binding).await?;
            }
            Ok(())
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(McpOneShotError::NotDispatched("MCP tool call cancelled during preflight".into())),
            () = phoenix_time::timer::sleep_until(deadline) => return Err(McpOneShotError::NotDispatched("MCP tool call timed out during preflight".into())),
            result = preflight => result?,
        }
        let handle = binding.handle.clone();
        let config = binding.config.clone();
        let dispatch_guard =
            self.native_dispatch_guard(binding, Some((tool_name, &expected_schema)));
        let outcome = match handle
            .call_bound_retaining_completion(
                config,
                DispatchEpoch::Exact(binding.epoch),
                tool_name.to_string(),
                arguments,
                cancel,
                Some(expected_schema),
                dispatch_guard,
                deadline,
                result_mode,
            )
            .await
        {
            Ok(outcome) => outcome,
            Err(failure) => {
                if let Some(completion) = failure.completion {
                    let manager = Arc::clone(self);
                    let binding = binding.clone();
                    self.spawn_background(async move {
                        if let Ok(Ok(outcome)) = completion.await {
                            manager
                                .recover_one_shot_connection(
                                    &binding,
                                    outcome.epoch,
                                    outcome.recovery,
                                )
                                .await;
                        }
                    });
                }
                return Err(failure.error);
            }
        };
        if !matches!(outcome.recovery, CallRecovery::None) {
            let manager = Arc::clone(self);
            let binding = binding.clone();
            let epoch = outcome.epoch;
            let recovery = outcome.recovery;
            self.spawn_background(async move {
                manager
                    .recover_one_shot_connection(&binding, epoch, recovery)
                    .await;
            });
        }
        outcome.result.map_err(|e| match e {
            McpRequestError::NotDispatched(message) => McpOneShotError::NotDispatched(message),
            McpRequestError::ToolRejected(message) => McpOneShotError::ToolRejected(message),
            other @ (McpRequestError::Transport(_)
            | McpRequestError::Cancelled
            | McpRequestError::Other(_)) => {
                McpOneShotError::Uncertain(other.into_message(server_name))
            }
        })
    }

    async fn recover_pinned_binding(
        &self,
        binding: &McpConnectionBinding,
        step: PinnedRecoveryStep,
    ) {
        let Some(pin) = binding.native_grant else {
            return;
        };
        let grant = pin.id;
        let name = &binding.server_name;
        let gate = self.oauth.mutation_gate(name);
        let serial = gate.lock().await;
        let snapshot = match self
            .native_slot_access()
            .current_candidate_checked(
                name,
                &binding.config,
                binding.handle.incarnation,
                binding.epoch,
                NativeSlotPurpose::Maintenance,
                pin.audience,
            )
            .await
        {
            Ok(Some((NativeOAuthGrantCandidate::RefreshBound(id), snapshot))) if id == grant => {
                snapshot
            }
            // Claim local recovery, not dispatch. The owned step rechecks eligibility before I/O.
            Err(NativeEligibilityStoreUnavailable) => binding.handle.snapshot(),
            Ok(_) => return,
        };
        let needs_refresh = match &snapshot.state {
            SupervisorState::Ready(server) => server
                .oauth_bearer
                .read()
                .unwrap()
                .as_ref()
                .filter(|bearer| bearer.grant_id == grant)
                .map(|bearer| {
                    bearer.rejected
                        || (required_sign_in(&binding.config).is_some() && !bearer.is_unexpired())
                }),
            SupervisorState::Failed if matches!(pin.audience, NativeGrantAudience::Ember) => {
                if let Some(url) = oauth_resource_url(&binding.config) {
                    self.native_slot_access()
                        .management_pin(name, url, &binding.config)
                        .await
                        .filter(|(_, expected)| expected.grant_id == grant)
                        .map(|_| false)
                } else {
                    None
                }
            }
            SupervisorState::Connecting
            | SupervisorState::Recovering
            | SupervisorState::Failed
            | SupervisorState::Removed => None,
        };
        let step = match needs_refresh {
            Some(true) => PinnedRecoveryStep::Refresh,
            Some(false) if matches!(step, PinnedRecoveryStep::Reconnect) => step,
            Some(false) | None => return,
        };
        let RecoveryClaim::Leader(permit) =
            binding.handle.claim_pinned_recovery(binding.epoch).await
        else {
            return;
        };
        let task = self.begin_actor_connect_at_epoch(
            name.clone(),
            &permit.config,
            binding.handle.clone(),
            permit.epoch,
            OAuthHandshakeAction::Pinned(pin, step),
            None,
        );
        drop(serial);
        let _ = task.await;
    }

    async fn recover_one_shot_connection(
        self: &Arc<Self>,
        binding: &McpConnectionBinding,
        epoch: u64,
        recovery: CallRecovery,
    ) {
        if binding.native_grant.is_some() {
            if epoch != binding.epoch {
                return;
            }
            match recovery {
                CallRecovery::OAuth(OAuthRecoveryKind::Refresh { .. }) => {
                    self.recover_pinned_binding(binding, PinnedRecoveryStep::Refresh)
                        .await;
                }
                CallRecovery::Transport | CallRecovery::CancelledTransport => {
                    self.recover_pinned_binding(binding, PinnedRecoveryStep::Reconnect)
                        .await;
                }
                CallRecovery::OAuth(OAuthRecoveryKind::StepUp { .. }) | CallRecovery::None => {}
            }
            return;
        }
        match recovery {
            CallRecovery::OAuth(kind) => {
                let _ = self
                    .recover_oauth_for_config(
                        &binding.server_name,
                        &binding.handle,
                        epoch,
                        kind,
                        &binding.config,
                    )
                    .await;
            }
            CallRecovery::Transport | CallRecovery::CancelledTransport => {
                let _ = self
                    .recover_actor(&binding.server_name, &binding.handle, epoch, None)
                    .await;
            }
            CallRecovery::None => {}
        }
    }

    /// # Errors
    /// Returns cancellation or the serving/recovery failure.
    #[allow(clippy::too_many_lines)] // One ordered lifecycle: call, classify, recover, retry.
    pub async fn call_tool_cancellable(
        self: &Arc<Self>,
        server_name: &str,
        tool_name: &str,
        arguments: Value,
        cancel: CancellationToken,
    ) -> Result<String, McpToolCallError> {
        self.call_tool_cancellable_bound(
            server_name,
            tool_name,
            arguments,
            cancel,
            None,
            McpCatalog::Ordinary,
        )
        .await
    }

    /// # Errors
    /// Returns cancellation, transport failure, or EUNAVAIL when the selected
    /// server's discovered input schema no longer matches the originating call.
    pub async fn call_tool_cancellable_with_schema(
        self: &Arc<Self>,
        server_name: &str,
        tool_name: &str,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Value,
    ) -> Result<String, McpToolCallError> {
        self.call_tool_cancellable_bound(
            server_name,
            tool_name,
            arguments,
            cancel,
            Some(expected_schema),
            McpCatalog::Ordinary,
        )
        .await
    }

    /// Call a tool with the ordinary lifecycle, restricted to the live user catalog.
    /// # Errors
    /// Returns cancellation, serving/recovery failure, or a catalog/schema rejection.
    pub async fn call_user_catalog_tool_cancellable_with_schema(
        self: &Arc<Self>,
        server_name: &str,
        tool_name: &str,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Value,
    ) -> Result<String, McpToolCallError> {
        self.call_tool_cancellable_bound(
            server_name,
            tool_name,
            arguments,
            cancel,
            Some(expected_schema),
            McpCatalog::User,
        )
        .await
    }

    async fn call_shared_ember_tool(
        self: &Arc<Self>,
        binding: McpConnectionBinding,
        tool: &str,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Option<Value>,
    ) -> Result<String, McpToolCallError> {
        let deadline = binding
            .config
            .tool_call_deadline()
            .map_err(|e| McpToolCallError::Failed(e.message().into()))?;
        let preflight = async {
            let binding = self.shared_ember_binding(binding, Some(tool)).await?;
            let schema = if let Some(schema) = expected_schema {
                schema
            } else {
                self.bound_tool_definitions(&binding)
                    .await
                    .ok()?
                    .into_iter()
                    .find(|definition| definition.name == tool)?
                    .input_schema
            };
            Some((binding, schema))
        };
        let (binding, schema) = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(McpToolCallError::Cancelled),
            () = phoenix_time::timer::sleep_until(deadline) => None,
            result = preflight => result,
        }
        .ok_or_else(|| McpToolCallError::Failed(SHARED_EMBER_UNAVAILABLE.into()))?;
        self.dispatch_tool_once_bound(
            &binding,
            tool,
            arguments,
            schema,
            cancel,
            deadline,
            ToolResultMode::ProjectedText,
        )
        .await
        .map_err(|e| McpToolCallError::Failed(e.message().into()))
    }

    #[allow(clippy::too_many_lines)]
    async fn call_tool_cancellable_bound(
        self: &Arc<Self>,
        server_name: &str,
        tool_name: &str,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Option<Value>,
        catalog: McpCatalog,
    ) -> Result<String, McpToolCallError> {
        if self.disabled_servers.read().await.contains(server_name) {
            return Err(McpToolCallError::Failed(format!(
                "MCP server '{server_name}' is disabled"
            )));
        }
        let handle = self
            .servers
            .read()
            .await
            .get(server_name)
            .cloned()
            .ok_or_else(|| {
                McpToolCallError::Failed(format!("MCP server '{server_name}' is not connected"))
            })?;
        let snapshot = handle.snapshot();
        if !catalog.includes(&snapshot) {
            return Err(McpToolCallError::Failed(USER_CATALOG_UNAVAILABLE.into()));
        }
        if snapshot.config.shares_ember_tools() {
            let binding = McpConnectionBinding {
                server_name: server_name.into(),
                handle,
                epoch: snapshot.epoch,
                config: snapshot.config,
                native_grant: None,
            };
            return self
                .call_shared_ember_tool(binding, tool_name, arguments, cancel, expected_schema)
                .await;
        }
        let invocation_config = snapshot.config;
        let dispatch_epoch =
            DispatchEpoch::OwnerGrant(catalog, snapshot.owner_reauthorization_epoch);
        let budget = invocation_config.tool_call_timeout();
        let call_cancel = cancel.child_token();
        let worker_cancel = call_cancel.clone();
        let manager = Arc::clone(self);
        let name = server_name.to_owned();
        let tool = tool_name.to_owned();
        let mut call = Box::pin(async move {
            manager
                .call_tool_on_connection(
                    &name,
                    handle,
                    invocation_config,
                    dispatch_epoch,
                    &tool,
                    arguments,
                    worker_cancel,
                    expected_schema,
                )
                .await
        });
        tokio::select! {
            biased;
            result = &mut call => result,
            () = phoenix_time::timer::sleep(budget) => {
                call_cancel.cancel();
                self.spawn_background(async move { let _ = call.await; });
                Err(McpToolCallError::Failed(format!("MCP server '{server_name}': tool call deadline exceeded")))
            }
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn call_tool_on_connection(
        self: &Arc<Self>,
        server_name: &str,
        handle: SupervisorHandle,
        invocation_config: McpServerConfig,
        dispatch_epoch: DispatchEpoch,
        tool_name: &str,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Option<Value>,
    ) -> Result<String, McpToolCallError> {
        let catalog = dispatch_epoch.catalog();
        let first = self
            .call_actor_when_ready(
                &handle,
                &invocation_config,
                dispatch_epoch,
                tool_name,
                arguments.clone(),
                cancel.clone(),
                expected_schema.clone(),
            )
            .await?;
        let recovery = first.recovery;
        match first.result {
            Ok(value) => return Ok(value),
            Err(McpRequestError::Cancelled) if matches!(recovery, CallRecovery::None) => {
                return Err(McpToolCallError::Cancelled);
            }
            Err(error) if matches!(recovery, CallRecovery::None) => {
                return Err(McpToolCallError::Failed(error.into_message(server_name)));
            }
            Err(McpRequestError::Cancelled) => {
                let manager = Arc::clone(self);
                let name = server_name.to_string();
                let recovery_handle = handle.clone();
                self.spawn_background(async move {
                    let _ = manager
                        .recover_actor_in_catalog(
                            &name,
                            &recovery_handle,
                            first.epoch,
                            None,
                            catalog,
                        )
                        .await;
                });
                return Err(McpToolCallError::Cancelled);
            }
            Err(error) => {
                let no_replay = required_sign_in(&invocation_config).is_some();
                let recovery_result = match recovery {
                    CallRecovery::OAuth(kind) => {
                        let manager = Arc::clone(self);
                        let name = server_name.to_string();
                        let recovery_handle = handle.clone();
                        let recovery_config = invocation_config.clone();
                        let mut recovery = tokio::spawn(async move {
                            manager
                                .recover_oauth_for_config_in_catalog(
                                    &name,
                                    &recovery_handle,
                                    first.epoch,
                                    kind,
                                    &recovery_config,
                                    catalog,
                                )
                                .await
                        });
                        tokio::select! {
                            biased;
                            () = cancel.cancelled() => {
                                self.track_background_task(tokio::spawn(async move {
                                    let _ = recovery.await;
                                }));
                                return Err(McpToolCallError::Cancelled);
                            }
                            result = &mut recovery => {
                                result.unwrap_or_else(|error| Err(McpToolCallError::Failed(
                                    format!("MCP OAuth recovery task failed: {error}"),
                                )))
                            }
                        }
                    }
                    CallRecovery::Transport | CallRecovery::CancelledTransport => self
                        .recover_actor_in_catalog(
                            server_name,
                            &handle,
                            first.epoch,
                            Some(&cancel),
                            catalog,
                        )
                        .await
                        .map_err(|error| {
                            if cancel.is_cancelled() {
                                McpToolCallError::Cancelled
                            } else {
                                McpToolCallError::Failed(error)
                            }
                        }),
                    CallRecovery::None => unreachable!("handled above"),
                };
                if no_replay && !matches!(&recovery_result, Err(McpToolCallError::Cancelled)) {
                    if recovery_result.is_err() {
                        tracing::debug!(server = %server_name, "MCP call recovery failed");
                    }
                    return Err(McpToolCallError::Failed(error.into_message(server_name)));
                }
                recovery_result?;
            }
        }
        let retry_handle = if expected_schema.is_some()
            || oauth_config(&invocation_config).is_some()
        {
            handle
        } else {
            self.servers
                .read()
                .await
                .get(server_name)
                .cloned()
                .ok_or_else(|| {
                    McpToolCallError::Failed(format!("MCP server '{server_name}' is not connected"))
                })?
        };
        let retry = self
            .call_actor_when_ready(
                &retry_handle,
                &invocation_config,
                dispatch_epoch,
                tool_name,
                arguments,
                cancel,
                expected_schema,
            )
            .await?;
        let retry_recovery = retry.recovery;
        match retry.result {
            Ok(value) => Ok(value),
            Err(McpRequestError::Cancelled) => {
                if matches!(retry_recovery, CallRecovery::CancelledTransport) {
                    self.recover_actor_in_catalog(
                        server_name,
                        &retry_handle,
                        retry.epoch,
                        None,
                        catalog,
                    )
                    .await
                    .map_err(McpToolCallError::Failed)?;
                }
                Err(McpToolCallError::Cancelled)
            }
            Err(error) => {
                if matches!(retry_recovery, CallRecovery::Transport) {
                    let manager = Arc::clone(self);
                    let name = server_name.to_string();
                    let recovery_handle = retry_handle.clone();
                    self.spawn_background(async move {
                        let _ = manager
                            .recover_actor_in_catalog(
                                &name,
                                &recovery_handle,
                                retry.epoch,
                                None,
                                catalog,
                            )
                            .await;
                    });
                }
                Err(McpToolCallError::Failed(error.into_message(server_name)))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_actor_when_ready(
        &self,
        handle: &SupervisorHandle,
        invocation_config: &McpServerConfig,
        dispatch_epoch: DispatchEpoch,
        tool_name: &str,
        arguments: Value,
        cancel: CancellationToken,
        expected_schema: Option<Value>,
    ) -> Result<supervisor::CallOutcome, McpToolCallError> {
        let catalog = dispatch_epoch.catalog();
        loop {
            let snapshot = handle.snapshot();
            if !catalog.includes(&snapshot) {
                return Err(McpToolCallError::Failed(USER_CATALOG_UNAVAILABLE.into()));
            }
            match snapshot.state {
                SupervisorState::Ready(_) => {
                    match handle
                        .call_bound(
                            invocation_config.clone(),
                            dispatch_epoch,
                            tool_name.to_string(),
                            arguments.clone(),
                            cancel.clone(),
                            expected_schema.clone(),
                        )
                        .await
                    {
                        Ok(outcome) => return Ok(outcome),
                        Err(_)
                            if matches!(
                                handle.snapshot().state,
                                SupervisorState::Connecting | SupervisorState::Recovering
                            ) =>
                        {
                            self.wait_for_ready(handle, &cancel, catalog).await?;
                        }
                        Err(error) if error.message() == "MCP tool call cancelled" => {
                            return Err(McpToolCallError::Cancelled);
                        }
                        Err(error) => return Err(McpToolCallError::Failed(error.message().into())),
                    }
                }
                SupervisorState::Connecting | SupervisorState::Recovering => {
                    self.wait_for_ready(handle, &cancel, catalog).await?;
                }
                SupervisorState::Failed | SupervisorState::Removed => {
                    return Err(McpToolCallError::Failed(
                        snapshot.last_error.unwrap_or_else(|| {
                            format!("MCP server is {:?}", snapshot.state).to_lowercase()
                        }),
                    ));
                }
            }
        }
    }

    async fn recover_actor(
        &self,
        server_name: &str,
        handle: &SupervisorHandle,
        observed_epoch: u64,
        cancel: Option<&CancellationToken>,
    ) -> Result<(), String> {
        self.recover_actor_in_catalog(
            server_name,
            handle,
            observed_epoch,
            cancel,
            McpCatalog::Ordinary,
        )
        .await
    }

    async fn recover_actor_in_catalog(
        &self,
        server_name: &str,
        handle: &SupervisorHandle,
        observed_epoch: u64,
        cancel: Option<&CancellationToken>,
        catalog: McpCatalog,
    ) -> Result<(), String> {
        if self
            .servers
            .read()
            .await
            .get(server_name)
            .is_some_and(|current| !current.same_actor(handle))
        {
            return Ok(());
        }
        match handle
            .claim_recovery_in_catalog(observed_epoch, catalog)
            .await
        {
            RecoveryClaim::Leader(permit) => {
                let mut task = self.begin_actor_connect_at_epoch(
                    server_name.to_string(),
                    &permit.config,
                    handle.clone(),
                    permit.epoch,
                    OAuthHandshakeAction::Refresh,
                    None,
                );
                if let Some(cancel) = cancel {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => {
                            self.track_background_task(task);
                            Err(format!("MCP server '{server_name}': tool call cancelled"))
                        }
                        result = &mut task => result
                            .map_err(|error| format!("MCP recovery task failed: {error}")),
                    }
                } else {
                    task.await
                        .map_err(|error| format!("MCP recovery task failed: {error}"))
                }
            }
            RecoveryClaim::Follow(mut snapshots) => loop {
                let snapshot = snapshots.borrow().clone();
                if !catalog.includes(&snapshot) {
                    return Err(USER_CATALOG_UNAVAILABLE.into());
                }
                if let Some(error) = pending_sign_in_error(&snapshot) {
                    return Err(error);
                }
                if snapshot.next_retry_at.is_some() {
                    return Err(snapshot.last_error.unwrap_or_else(|| {
                        "MCP connection recovery is continuing in the background".into()
                    }));
                }
                if !matches!(
                    snapshot.state,
                    SupervisorState::Recovering | SupervisorState::Connecting
                ) {
                    return if snapshot.is_ready() {
                        Ok(())
                    } else {
                        Err(snapshot
                            .last_error
                            .unwrap_or_else(|| "MCP recovery failed".to_string()))
                    };
                }
                if let Some(cancel) = cancel {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(
                            format!("MCP server '{server_name}': tool call cancelled")
                        ),
                        changed = snapshots.changed() => {
                            changed.map_err(|_| "MCP supervisor stopped".to_string())?;
                        }
                    }
                } else {
                    snapshots
                        .changed()
                        .await
                        .map_err(|_| "MCP supervisor stopped".to_string())?;
                }
            },
            RecoveryClaim::Stale => Ok(()),
            RecoveryClaim::Unavailable(error) => Err(error),
        }
    }

    #[cfg(test)]
    async fn recover_oauth(
        self: &Arc<Self>,
        server_name: &str,
        handle: &SupervisorHandle,
        observed_epoch: u64,
        kind: OAuthRecoveryKind,
    ) -> Result<(), McpToolCallError> {
        let config = handle.snapshot().config;
        self.recover_oauth_for_config(server_name, handle, observed_epoch, kind, &config)
            .await
    }

    async fn recover_oauth_for_config(
        self: &Arc<Self>,
        server_name: &str,
        handle: &SupervisorHandle,
        observed_epoch: u64,
        kind: OAuthRecoveryKind,
        invocation_config: &McpServerConfig,
    ) -> Result<(), McpToolCallError> {
        self.recover_oauth_for_config_in_catalog(
            server_name,
            handle,
            observed_epoch,
            kind,
            invocation_config,
            McpCatalog::Ordinary,
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn recover_oauth_for_config_in_catalog(
        self: &Arc<Self>,
        server_name: &str,
        handle: &SupervisorHandle,
        observed_epoch: u64,
        kind: OAuthRecoveryKind,
        invocation_config: &McpServerConfig,
        catalog: McpCatalog,
    ) -> Result<(), McpToolCallError> {
        let snapshot = handle.snapshot();
        if !catalog.includes(&snapshot) {
            return Err(McpToolCallError::Failed(USER_CATALOG_UNAVAILABLE.into()));
        }
        if snapshot.config != *invocation_config {
            return Err(McpToolCallError::Failed(
                "MCP tool invocation was superseded by a configuration change".to_owned(),
            ));
        }
        let sign_in_required = required_sign_in(invocation_config).is_some();
        let permit = match handle
            .claim_oauth_recovery_in_catalog(observed_epoch, catalog)
            .await
        {
            RecoveryClaim::Leader(permit) => permit,
            RecoveryClaim::Follow(_) | RecoveryClaim::Stale
                if matches!(kind, OAuthRecoveryKind::StepUp { .. }) =>
            {
                let snapshot = handle.snapshot();
                if snapshot
                    .owner_reauthorization_epoch
                    .is_some_and(|epoch| epoch > observed_epoch)
                {
                    return Err(McpToolCallError::Failed("MCP login was replaced".into()));
                }
                let OAuthRecoveryKind::StepUp {
                    ref www_authenticate,
                } = kind
                else {
                    unreachable!()
                };
                let challenged: Vec<String> = oauth::parse_bearer_challenge(www_authenticate)
                    .remove("scope")
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
                handle
                    .retain_oauth_plan_in_catalog(
                        snapshot.epoch,
                        invocation_config,
                        OAuthRetryPlan {
                            scopes: challenged.clone(),
                            www_authenticate: Some(www_authenticate.clone()),
                        },
                        catalog,
                    )
                    .await;
                if sign_in_required {
                    return Ok(());
                }
                self.wait_for_ready(handle, &CancellationToken::new(), catalog)
                    .await?;
                let current = handle.snapshot();
                if !catalog.includes(&current) {
                    return Err(McpToolCallError::Failed(USER_CATALOG_UNAVAILABLE.into()));
                }
                if current.config != *invocation_config
                    || current
                        .owner_reauthorization_epoch
                        .is_some_and(|epoch| epoch > observed_epoch)
                {
                    return Err(McpToolCallError::Failed(
                        "MCP tool invocation was superseded by a configuration change".to_owned(),
                    ));
                }
                let token = self
                    .oauth
                    .store()
                    .token(server_name)
                    .await
                    .map_err(McpToolCallError::Failed)?;
                if !challenged.is_empty()
                    && token.as_ref().is_some_and(|token| {
                        challenged
                            .iter()
                            .all(|scope| token.token.scopes.contains(scope))
                    })
                {
                    return Ok(());
                }
                return Box::pin(self.recover_oauth_for_config_in_catalog(
                    server_name,
                    handle,
                    current.epoch,
                    kind,
                    invocation_config,
                    catalog,
                ))
                .await;
            }
            RecoveryClaim::Follow(_) => {
                if sign_in_required {
                    return Ok(());
                }
                return self
                    .wait_for_ready(handle, &CancellationToken::new(), catalog)
                    .await;
            }
            RecoveryClaim::Stale => return Ok(()),
            RecoveryClaim::Unavailable(error) => return Err(McpToolCallError::Failed(error)),
        };

        match kind {
            OAuthRecoveryKind::Refresh { www_authenticate } => {
                let outcome = self
                    .refresh_authorized_server(
                        server_name,
                        handle,
                        &permit,
                        www_authenticate.as_deref(),
                    )
                    .await;
                if let RefreshServerOutcome::Transient(error, minimum) = outcome {
                    self.spawn_refresh_retry(
                        server_name.to_owned(),
                        handle.clone(),
                        permit,
                        www_authenticate,
                        error.clone(),
                        minimum,
                    );
                    return Err(McpToolCallError::Failed(error));
                }
                if !sign_in_required
                    && matches!(outcome, RefreshServerOutcome::Reprompt(_))
                    && handle
                        .oauth_retry_plan(permit.epoch)
                        .await
                        .is_some_and(|plan| {
                            plan.www_authenticate
                                .as_deref()
                                .is_some_and(oauth::is_insufficient_scope_challenge)
                        })
                {
                    return self
                        .wait_for_ready(handle, &CancellationToken::new(), catalog)
                        .await;
                }
                self.finish_oauth_refresh(server_name, handle, &permit, outcome)
                    .await
            }
            OAuthRecoveryKind::StepUp { www_authenticate } => {
                if let Err(error) = self
                    .step_up_authorization(server_name, handle, &permit, &www_authenticate)
                    .await
                {
                    return Err(McpToolCallError::Failed(error));
                }
                if sign_in_required {
                    return Ok(());
                }
                self.wait_for_ready(handle, &CancellationToken::new(), catalog)
                    .await
            }
        }
    }

    fn spawn_refresh_retry(
        &self,
        name: String,
        handle: SupervisorHandle,
        permit: RecoveryPermit,
        www_authenticate: Option<String>,
        mut error: String,
        mut minimum: Duration,
    ) {
        let manager = self.clone();
        self.spawn_background(async move {
            loop {
                let Some(delay) = handle.schedule_retry(permit.epoch, error, minimum).await else {
                    return;
                };
                if !Self::wait_scheduled_retry(&handle, permit.epoch, delay).await {
                    return;
                }
                let outcome = manager
                    .refresh_authorized_server(&name, &handle, &permit, www_authenticate.as_deref())
                    .await;
                if let RefreshServerOutcome::Transient(cause, delay) = outcome {
                    error = cause;
                    minimum = delay;
                    continue;
                }
                let _ = manager
                    .finish_oauth_refresh(&name, &handle, &permit, outcome)
                    .await;
                return;
            }
        });
    }

    async fn finish_oauth_refresh(
        &self,
        server_name: &str,
        handle: &SupervisorHandle,
        permit: &RecoveryPermit,
        outcome: RefreshServerOutcome,
    ) -> Result<(), McpToolCallError> {
        let gate = self.oauth.mutation_gate(server_name);
        let mutations = gate.lock().await;
        if handle.snapshot().epoch != permit.epoch {
            return Err(McpToolCallError::Failed(
                "MCP OAuth recovery was superseded".into(),
            ));
        }
        match outcome {
            RefreshServerOutcome::Refreshed(plan) => {
                drop(mutations);
                self.connect_actor_owned(
                    server_name,
                    &permit.config,
                    handle,
                    permit.epoch,
                    OAuthHandshakeAction::Authorize,
                    Some(&plan),
                )
                .await
                .map_err(McpToolCallError::Failed)
            }
            RefreshServerOutcome::Reprompt(error)
            | RefreshServerOutcome::Transient(error, _)
            | RefreshServerOutcome::Failed(error) => Err(McpToolCallError::Failed(error)),
            RefreshServerOutcome::Superseded => Err(McpToolCallError::Failed(
                "MCP OAuth recovery was superseded".into(),
            )),
        }
    }

    async fn wait_for_ready(
        &self,
        handle: &SupervisorHandle,
        cancel: &CancellationToken,
        catalog: McpCatalog,
    ) -> Result<(), McpToolCallError> {
        let mut snapshots = handle.subscribe();
        loop {
            let snapshot = snapshots.borrow().clone();
            if !catalog.includes(&snapshot) {
                return Err(McpToolCallError::Failed(USER_CATALOG_UNAVAILABLE.into()));
            }
            if let Some(error) = pending_sign_in_error(&snapshot) {
                return Err(McpToolCallError::Failed(error));
            }
            if snapshot.next_retry_at.is_some() {
                return Err(McpToolCallError::Failed(
                    snapshot.last_error.unwrap_or_else(|| {
                        "MCP connection recovery is continuing in the background".into()
                    }),
                ));
            }
            match snapshot.state {
                SupervisorState::Ready(_) => return Ok(()),
                SupervisorState::Failed | SupervisorState::Removed => {
                    return Err(McpToolCallError::Failed(
                        snapshot
                            .last_error
                            .unwrap_or_else(|| "MCP recovery did not reach ready".to_string()),
                    ));
                }
                SupervisorState::Connecting | SupervisorState::Recovering => {}
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(McpToolCallError::Cancelled),
                changed = snapshots.changed() => {
                    changed.map_err(|_| McpToolCallError::Failed(
                        "MCP supervisor stopped".to_string()
                    ))?;
                }
            }
        }
    }

    async fn complete_server_removal(
        &self,
        name: &str,
        handle: &SupervisorHandle,
    ) -> Result<(), String> {
        if let Err(error) = self.oauth.store().record_removal(name).await {
            handle.fail(handle.snapshot().epoch, error.clone()).await;
            return Err(error);
        }
        let epoch = handle.prepare_removal().await?;
        if let Err(error) = self.oauth.store().complete_removal(name).await {
            handle.fail(epoch, error.clone()).await;
            return Err(error);
        }
        self.oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .remove(name);
        handle.remove().await?;
        self.remove_current_handle(name, handle).await;
        Ok(())
    }

    /// Reload all configured MCP sources.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic if the native user configuration cannot be loaded.
    /// # Panics
    /// Panics if the native OAuth config-reader lock is poisoned.
    pub async fn reload(&self) -> Result<McpReloadResult, String> {
        let _serial = self.reload_serial.lock().await;
        let configs = Self::read_all_configs(self.read_trusted_native_config())?;
        Ok(self.reload_from_actor_configs(configs).await)
    }

    /// Apply synthetic native user config without reading the host's other configurations.
    ///
    /// # Errors
    /// Returns the native config parse error.
    #[cfg(feature = "broker-test-support")]
    pub async fn reload_native_catalog_for_test(
        &self,
        content: &str,
    ) -> Result<McpReloadResult, String> {
        let _serial = self.reload_serial.lock().await;
        let native = Self::parse_native_mcp_config(content, Path::new("fixture.toml"))?;
        let configs = native
            .into_iter()
            .map(|(name, config)| (name, config, McpConfigSource::TrustedNativeUser))
            .collect();
        Ok(self.reload_from_actor_configs(configs).await)
    }

    fn read_trusted_native_config(&self) -> Option<HashMap<String, McpServerConfig>> {
        let reader = self.native_oauth_config_reader.read().unwrap().clone()?;
        let mut native = reader()?;
        self.bind_native_gmail_desktop(&mut native);
        Some(native)
    }

    fn bind_native_gmail_desktop(&self, native: &mut HashMap<String, McpServerConfig>) {
        let Some(path) = self.oauth.gmail_desktop_config_path.get() else {
            return;
        };
        for (name, config) in native {
            bind_native_gmail_desktop_slot(path, name, config);
        }
    }

    /// Reconcile the running set against exactly `configs`, without reading
    /// any configuration file. Used by managers whose definitions come from a
    /// caller-owned, already-validated source rather than the shared MCP
    /// config files.
    pub async fn reload_with_configs(
        &self,
        mut configs: Vec<(String, McpServerConfig)>,
    ) -> McpReloadResult {
        let _serial = self.reload_serial.lock().await;
        for (_, config) in &mut configs {
            if let McpServerConfig::Http {
                auth: HttpAuth::OAuth(oauth),
                ..
            } = config
            {
                if matches!(oauth.gmail_desktop, GmailDesktopMode::Bound(_)) {
                    oauth.gmail_desktop = GmailDesktopMode::Unavailable;
                }
            }
        }
        self.reload_from_actor_configs(
            configs
                .into_iter()
                .map(|(name, config)| (name, config, McpConfigSource::Other))
                .collect(),
        )
        .await
    }

    /// Wait until every currently registered server has settled (connected or
    /// failed), bounded by the connection timeout.
    pub async fn wait_for_servers_settled(&self) {
        let handles: Vec<SupervisorHandle> = self.servers.read().await.values().cloned().collect();
        let settles =
            futures::future::join_all(handles.iter().map(SupervisorHandle::wait_for_settled));
        let _ = phoenix_time::timer::timeout(CONNECT_TIMEOUT, settles).await;
    }

    /// The configuration the named server's live connection was started from.
    pub async fn connected_config(&self, server_name: &str) -> Option<McpServerConfig> {
        let handle = self.servers.read().await.get(server_name).cloned()?;
        Some(handle.snapshot().config)
    }

    /// Classify one `mcpServers`-shaped entry into a transport-tagged config
    /// (REQ-MCP-001). `None` means the entry is unusable.
    #[must_use]
    pub fn parse_server_entry(name: &str, entry: &Value) -> Option<McpServerConfig> {
        Self::classify_config_entry(name, entry)
    }

    #[allow(clippy::too_many_lines)]
    async fn reload_from_actor_configs(&self, configs: McpConfigEntries) -> McpReloadResult {
        let desired: HashMap<_, _> = configs
            .into_iter()
            .map(|(name, config, source)| (name, (config, source)))
            .collect();
        let removed_names: Vec<String> = self
            .servers
            .read()
            .await
            .keys()
            .filter(|name| !desired.contains_key(*name))
            .cloned()
            .collect();
        let mut failed = Vec::new();
        let mut removed = Vec::new();
        match self.oauth.store().pending_removals().await {
            Ok(names) => {
                for name in names {
                    if desired.contains_key(&name) || self.servers.read().await.contains_key(&name)
                    {
                        continue;
                    }
                    let gate = self.oauth.mutation_gate(&name);
                    let _mutations = gate.lock().await;
                    match self.oauth.store().complete_removal(&name).await {
                        Ok(()) => {
                            self.removal_errors.write().await.remove(&name);
                            removed.push(name);
                        }
                        Err(error) => {
                            self.removal_errors
                                .write()
                                .await
                                .insert(name.clone(), error.clone());
                            failed.push(McpReloadFailure {
                                server: name,
                                action: "remove".to_owned(),
                                error,
                            });
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "Cannot read pending MCP credential removals"),
        }
        for name in removed_names {
            let gate = self.oauth.mutation_gate(&name);
            let _mutations = gate.lock().await;
            let handle = { self.servers.read().await.get(&name).cloned() };
            if let Some(handle) = handle {
                if let Err(error) = self.oauth.store().record_removal(&name).await {
                    failed.push(McpReloadFailure {
                        server: name,
                        action: "remove".to_owned(),
                        error,
                    });
                    continue;
                }

                self.cancel_pending_oauth_flow(&name).await;
                self.pending_oauth_urls.write().await.remove(&name);
                let removal = self.complete_server_removal(&name, &handle).await;
                match removal {
                    Ok(()) => {
                        self.remove_current_handle(&name, &handle).await;
                        if let Some(listener) =
                            self.oauth.loopback_listeners.lock().unwrap().remove(&name)
                        {
                            listener.abort();
                        }
                        self.pending_oauth_urls.write().await.remove(&name);
                        removed.push(name);
                    }
                    Err(error) => {
                        tracing::warn!(server = %name, %error, "MCP server removal failed; handle retained for teardown retry");
                        failed.push(McpReloadFailure {
                            server: name,
                            action: "remove".to_string(),
                            error,
                        });
                    }
                }
            }
        }

        let mut added = Vec::new();
        let mut restarted = Vec::new();
        let mut unchanged = Vec::new();
        for (name, (config, source)) in desired {
            let gate = self.oauth.mutation_gate(&name);
            let mutations = if let Ok(guard) = gate.try_lock() {
                guard
            } else {
                tracing::debug!(
                    target: "phoenix_mcp::reload_slot_wait",
                    server = %name,
                    "MCP reload waiting for slot mutation"
                );
                gate.lock().await
            };
            if let Err(error) = self.oauth.store().cancel_removal(&name).await {
                if !self.servers.read().await.contains_key(&name) {
                    self.removal_errors
                        .write()
                        .await
                        .insert(name.clone(), error.clone());
                }
                failed.push(McpReloadFailure {
                    server: name,
                    action: "restart".to_owned(),
                    error,
                });
                continue;
            }
            self.removal_errors.write().await.remove(&name);
            let existing = self.servers.read().await.get(&name).cloned();
            if existing.is_none() {
                let stale_flow = {
                    let mut pending = self.oauth.pending.lock().unwrap();
                    self.record_pending_ready_return(
                        &name,
                        pending.get(&name),
                        reauthorize::ReadyReturnOutcome::Canceled,
                    );
                    pending.remove(&name)
                };
                if stale_flow.is_some() {
                    self.pending_oauth_urls.write().await.remove(&name);
                }
            }
            let (handle, is_restart) = match existing {
                Some(handle)
                    if handle.snapshot().config == config
                        && handle.snapshot().source.trusted_native() == source.trusted_native() =>
                {
                    if handle.snapshot().source != source {
                        if let Err(error) = handle.set_source(source).await {
                            failed.push(McpReloadFailure {
                                server: name,
                                action: "restart".into(),
                                error,
                            });
                            continue;
                        }
                    }
                    handle.retain_configured().await;
                    match handle.snapshot().state {
                        SupervisorState::Failed | SupervisorState::Removed => (handle, true),
                        SupervisorState::Ready(_)
                        | SupervisorState::Connecting
                        | SupervisorState::Recovering => {
                            unchanged.push(name);
                            continue;
                        }
                    }
                }
                Some(handle) => {
                    let old = handle.snapshot().config;

                    self.cancel_pending_oauth_flow(&name).await;
                    self.pending_oauth_urls.write().await.remove(&name);
                    // Fence old timers/handshakes before invalidating credentials.
                    // Keep the old config until invalidation succeeds so a failed
                    // client/resource change is still detected on explicit retry.
                    if let Err(error) = handle
                        .reconfigure_from_source(old.clone(), Some(McpConfigSource::Other))
                        .await
                    {
                        failed.push(McpReloadFailure {
                            server: name,
                            action: "restart".into(),
                            error,
                        });
                        continue;
                    }
                    if let Err(error) = self
                        .invalidate_oauth_on_config_change(&name, &old, &config)
                        .await
                    {
                        handle.fail(handle.snapshot().epoch, error.clone()).await;
                        failed.push(McpReloadFailure {
                            server: name,
                            action: "restart".to_owned(),
                            error,
                        });
                        continue;
                    }
                    (handle, true)
                }
                None => {
                    added.push(name.clone());
                    let handle = SupervisorHandle::connecting_from_source(config.clone(), source);
                    self.servers
                        .write()
                        .await
                        .insert(name.clone(), handle.clone());
                    (handle, false)
                }
            };
            if handle.snapshot().source != source {
                if let Err(error) = handle
                    .reconfigure_from_source(config.clone(), Some(source))
                    .await
                {
                    failed.push(McpReloadFailure {
                        server: name,
                        action: "restart".into(),
                        error,
                    });
                    continue;
                }
            }
            let task = match self
                .begin_actor_connect(name.clone(), config, handle.clone())
                .await
            {
                Ok(task) => task,
                Err(error) => {
                    failed.push(McpReloadFailure {
                        server: name,
                        action: "restart".to_string(),
                        error,
                    });
                    continue;
                }
            };
            drop(mutations);
            if is_restart {
                let mut task = task;
                if phoenix_time::timer::timeout(RELOAD_RESTART_TIMEOUT, &mut task)
                    .await
                    .is_err()
                {
                    let error = format!(
                        "timed out after {}s restarting changed MCP server",
                        RELOAD_RESTART_TIMEOUT.as_secs()
                    );
                    if matches!(handle.snapshot().config, McpServerConfig::Http { .. }) {
                        // The reload response deadline is not the lifecycle's deadline.
                        // Keep its owned operation alive to finish or schedule recovery.
                        self.track_background_task(task);
                    } else {
                        handle.fail(handle.snapshot().epoch, error.clone()).await;
                    }
                    failed.push(McpReloadFailure {
                        server: name,
                        action: "restart".to_string(),
                        error,
                    });
                    continue;
                }
                let snapshot = handle.snapshot();
                match snapshot.state {
                    SupervisorState::Ready(_) => restarted.push(name),
                    SupervisorState::Connecting
                    | SupervisorState::Recovering
                    | SupervisorState::Failed
                    | SupervisorState::Removed => failed.push(McpReloadFailure {
                        server: name,
                        action: "restart".to_string(),
                        error: snapshot
                            .last_error
                            .unwrap_or_else(|| "restart did not reach ready".to_string()),
                    }),
                }
            } else {
                self.track_background_task(task);
            }
        }
        McpReloadResult {
            added,
            removed,
            restarted,
            unchanged,
            failed,
        }
    }

    #[cfg(test)]
    async fn reload_from_configs(
        &self,
        configs: Vec<(String, McpServerConfig)>,
    ) -> McpReloadResult {
        let _serial = self.reload_serial.lock().await;
        self.reload_from_actor_configs(
            configs
                .into_iter()
                .map(|(name, config)| (name, config, McpConfigSource::Other))
                .collect(),
        )
        .await
    }

    async fn remove_current_handle(&self, name: &str, removed: &SupervisorHandle) {
        let mut servers = self.servers.write().await;
        if servers
            .get(name)
            .is_some_and(|current| current.same_actor(removed))
        {
            servers.remove(name);
        }
    }

    /// Stop MCP supervisors and discard pending ready sign-ins.
    ///
    /// # Panics
    /// Panics if the internal pending OAuth flow lock is poisoned.
    pub async fn shutdown(&self) {
        let _serial = self.reload_serial.lock().await;
        let handles: Vec<(String, SupervisorHandle)> = self
            .servers
            .read()
            .await
            .iter()
            .map(|(name, handle)| (name.clone(), handle.clone()))
            .collect();
        for (name, handle) in handles {
            let gate = self.oauth.mutation_gate(&name);
            let _mutations = gate.lock().await;
            let ready = self
                .oauth
                .pending
                .lock()
                .unwrap()
                .get(&name)
                .is_some_and(|flow| flow.ready_reauthorization.is_some());
            if ready {
                self.cancel_pending_oauth_flow(&name).await;
            }
            match handle.shutdown().await {
                Ok(()) => {
                    self.remove_current_handle(&name, &handle).await;
                }
                Err(error) => {
                    tracing::warn!(server = %name, %error, "MCP server shutdown failed; handle retained for teardown retry");
                }
            }
        }
    }
}

impl McpClientManager {
    /// Connect and initialize a single MCP server. A failed handshake shuts
    /// the transport down (ending any session `initialize` created) before
    /// the error is returned.
    ///
    /// For OAuth-eligible HTTP servers this is also where the token
    /// lifecycle's connect-side rules live: a stored, resource-matched token
    /// is restored onto the very first `initialize` (REQ-MCP-012,
    /// `ServerDiscoveredWithStoredToken`); a 401 against a refreshable token
    /// takes the silent refresh path; and a 401 with no usable token starts
    /// the authorization flow, failing the connect with the surfaced URL
    /// (`OAuthRequired`). A 401 against static config credentials stays a hard
    /// failure (`StaticAuthRejected`, REQ-MCP-008).
    #[cfg(test)]
    async fn connect_one(
        name: &str,
        entry: &McpServerConfig,
        pending_oauth_urls: Arc<RwLock<HashMap<String, String>>>,
        oauth_rt: Arc<OAuthRuntime>,
        action: OAuthHandshakeAction,
        prior_plan: Option<&OAuthRetryPlan>,
    ) -> Result<McpServer, ConnectFailure> {
        let mut fence = ConnectionFence::new(oauth_rt.mutation_gate(name), None).await;
        Self::connect_one_fenced(
            name,
            entry,
            pending_oauth_urls,
            oauth_rt,
            action,
            prior_plan,
            &mut fence,
        )
        .await
    }

    #[allow(clippy::too_many_lines)]
    async fn connect_one_fenced(
        name: &str,
        entry: &McpServerConfig,
        pending_oauth_urls: Arc<RwLock<HashMap<String, String>>>,
        oauth_rt: Arc<OAuthRuntime>,
        action: OAuthHandshakeAction,
        prior_plan: Option<&OAuthRetryPlan>,
        fence: &mut ConnectionFence,
    ) -> Result<McpServer, ConnectFailure> {
        // A pre-configured client (Claude Code's `oauth` shape) is seeded only
        // once discovery resolves the authorization server's issuer, since the
        // config does not name it — see `acquire_client_registration`.
        let mut legacy_without_bearer = None;
        let bearer: SharedBearer = Arc::default();
        if oauth_resource_url(entry).is_none() {
            // The config no longer selects OAuth (static credentials or
            // stdio): a token left from an OAuth-era config — e.g. the auth
            // mode changed while Phoenix was stopped, so no reload rule saw
            // the transition — must not linger to be restored if the config
            // later flips back (ReloadInvalidatesOAuth's invariant, applied
            // at connect time).
            match oauth_rt.store().token(name).await {
                Ok(Some(token)) => {
                    if let Some(error) = saved_desktop_blocks_ordinary_restore(&token.token) {
                        return Err(error.to_owned().into());
                    }
                    tracing::info!(
                        server = %name,
                        "Config no longer selects OAuth; discarding the stored token"
                    );
                    if let Err(e) = oauth_rt.delete_token(name).await {
                        tracing::warn!(server = %name, "Failed to delete stale OAuth token: {e}");
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(server = %name, "OAuth token lookup failed: {e}"),
            }
        }
        if required_sign_in(entry).is_some() {
            let Some(restored) =
                Self::required_bearer(&oauth_rt, name, entry, action, prior_plan).await?
            else {
                return Err(Self::connection_sign_in(
                    &oauth_rt,
                    &pending_oauth_urls,
                    name,
                    entry,
                    action,
                    prior_plan.cloned().unwrap_or_else(|| OAuthRetryPlan {
                        scopes: Vec::new(),
                        www_authenticate: None,
                    }),
                )
                .await);
            };
            *bearer.write().unwrap() = Some(restored);
        } else if let Some(url) = oauth_resource_url(entry) {
            match oauth_rt.store().token(name).await {
                Ok(Some(token)) => {
                    if let Some(error) = saved_desktop_blocks_ordinary_restore(&token.token) {
                        return Err(error.to_owned().into());
                    }
                    let resource = oauth::canonical_resource(url);
                    if token.token.gmail_desktop_binding.is_some()
                        || token.token.resource != resource
                    {
                        // The config was repointed; the token's audience is
                        // the old endpoint and must not be sent to the new
                        // one (REQ-MCP-012).
                        tracing::info!(
                            server = %name,
                            "Stored OAuth token is bound to a different resource; discarding"
                        );
                        let _ = oauth_rt.delete_token(name).await;
                    } else if token.is_expired() && token.token.refresh_token.is_none() {
                        if is_retained_expired_legacy(entry, &token) {
                            legacy_without_bearer = Some(token.grant_id);
                        } else {
                            tracing::info!(server = %name, "Stored OAuth token is expired with no refresh token; discarding");
                            let _ = oauth_rt.delete_token(name).await;
                        }
                    } else {
                        // Silent restore: the bearer and its saved grant ride
                        // the first initialize; refresh preserves this identity.
                        *bearer.write().unwrap() = Some(OAuthBearer::expiring(
                            token.token.access_token,
                            token.grant_id,
                            token.token.expires_at,
                        ));
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(server = %name, "OAuth token lookup failed: {e}"),
            }
        }

        let mut server = McpServer::connect(
            name,
            entry.clone(),
            Arc::clone(&pending_oauth_urls),
            Arc::clone(&bearer),
        )
        .await?;
        server.legacy_without_bearer = legacy_without_bearer;
        let handshake = match fence.network(server.handshake()).await {
            ConnectionIo::Current(result) => result,
            ConnectionIo::Superseded(Ok(())) => return Ok(server),
            ConnectionIo::Superseded(Err(failure)) => {
                return Err(failure.into_connect_failure(Some(server), action, prior_plan));
            }
        };
        let Err(failure) = handshake else {
            return Ok(server);
        };
        if matches!(failure, HandshakeFailure::Teardown { .. }) {
            return Err(failure.into_connect_failure(
                Some(server),
                OAuthHandshakeAction::Refresh,
                prior_plan,
            ));
        }
        let HandshakeFailure::Unauthorized {
            mut www_authenticate,
            message,
        } = failure
        else {
            return Err(failure.into_connect_failure(None, action, prior_plan));
        };
        let challenge_changed = oauth_challenge_changed(
            prior_plan.and_then(|plan| plan.www_authenticate.as_deref()),
            www_authenticate.as_deref(),
        );
        www_authenticate = merge_oauth_challenges(
            [
                prior_plan.and_then(|plan| plan.www_authenticate.as_deref()),
                www_authenticate.as_deref(),
            ]
            .into_iter()
            .flatten(),
        );
        // StaticAuthRejected: there is no interactive flow to recover a
        // rejected config credential into (REQ-MCP-008). Stdio cannot 401.
        let Some(url) = oauth_resource_url(entry) else {
            return Err(message.into());
        };

        // Silent refresh before any re-prompt: a restored token whose access
        // half expired offline refreshes on this first 401 (REQ-MCP-012).
        let stored = match oauth_rt.store().token(name).await {
            Ok(token) => token.filter(|row| legacy_without_bearer != Some(row.grant_id)),
            Err(error) if required_sign_in(entry).is_some() => {
                return Err(ConnectFailure {
                    message: format!("MCP server '{name}': OAuth token lookup failed: {error}"),
                    teardown_retry: Some(ConnectTeardown::Refresh(OAuthRefreshContinuation {
                        minimum: Duration::ZERO,
                        server,
                        plan: OAuthRetryPlan {
                            scopes: configured_oauth_scopes(entry).to_vec(),
                            www_authenticate,
                        },
                    })),
                    retry: None,
                });
            }
            Err(_) => None,
        };
        let mut prior_scopes = configured_oauth_scopes(entry).to_vec();
        if let Some(plan) = prior_plan {
            extend_unique(&mut prior_scopes, plan.scopes.iter().map(String::as_str));
        }
        if let Some(token) = stored {
            extend_unique(
                &mut prior_scopes,
                token.token.scopes.iter().map(String::as_str),
            );
            if (matches!(action, OAuthHandshakeAction::Refresh)
                || token.is_expired()
                || challenge_changed)
                && token.token.refresh_token.is_some()
            {
                match oauth_refresh(
                    &oauth_rt,
                    name,
                    url,
                    www_authenticate.as_deref(),
                    &token,
                    Some(entry),
                )
                .await
                {
                    Ok(access_token) => {
                        *bearer.write().unwrap() = Some(access_token);
                        let recovery = match fence.network(server.fresh_recovery()).await {
                            ConnectionIo::Current(result) => result,
                            ConnectionIo::Superseded(Ok(server)) => return Ok(server),
                            ConnectionIo::Superseded(Err(failure)) => {
                                return Err(failure.into_connect_failure(
                                    None,
                                    OAuthHandshakeAction::Authorize,
                                    Some(&OAuthRetryPlan {
                                        scopes: prior_scopes,
                                        www_authenticate,
                                    }),
                                ));
                            }
                        };
                        match recovery {
                            Ok(recovered) => return Ok(recovered),
                            Err(HandshakeFailure::Unauthorized {
                                www_authenticate: challenge,
                                ..
                            }) => {
                                www_authenticate = merge_oauth_challenges(
                                    [www_authenticate.as_deref(), challenge.as_deref()]
                                        .into_iter()
                                        .flatten(),
                                );
                                // The freshly refreshed token was still rejected.
                            }
                            Err(other) => {
                                return Err(other.into_connect_failure(
                                    None,
                                    OAuthHandshakeAction::Authorize,
                                    Some(&OAuthRetryPlan {
                                        scopes: prior_scopes,
                                        www_authenticate,
                                    }),
                                ));
                            }
                        }
                    }
                    Err(RefreshFailure::Transient(e, minimum)) => {
                        return Err(ConnectFailure {
                            retry: None,
                            message: format!(
                                "MCP server '{name}': OAuth token refresh failed: {e}"
                            ),
                            teardown_retry: Some(ConnectTeardown::Refresh(
                                OAuthRefreshContinuation {
                                    minimum,
                                    server,
                                    plan: OAuthRetryPlan {
                                        scopes: prior_scopes,
                                        www_authenticate,
                                    },
                                },
                            )),
                        });
                    }
                    Err(RefreshFailure::Permanent(error)) => {
                        return Err(ConnectFailure {
                            message: error,
                            teardown_retry: None,
                            retry: None,
                        });
                    }
                    Err(RefreshFailure::Rejected(e)) => {
                        tracing::warn!(
                            server = %name,
                            "OAuth refresh rejected ({e}); discarding token and re-prompting"
                        );
                    }
                }
            }
            if let Err(error) = oauth_rt.delete_token(name).await {
                if required_sign_in(entry).is_some() {
                    return Err(format!(
                        "MCP server '{name}': OAuth token removal failed: {error}"
                    )
                    .into());
                }
            }
        }

        Err(Self::connection_sign_in(
            &oauth_rt,
            &pending_oauth_urls,
            name,
            entry,
            action,
            OAuthRetryPlan {
                scopes: prior_scopes,
                www_authenticate,
            },
        )
        .await)
    }

    async fn connection_sign_in(
        oauth_rt: &OAuthRuntime,
        pending_oauth_urls: &Arc<RwLock<HashMap<String, String>>>,
        name: &str,
        entry: &McpServerConfig,
        action: OAuthHandshakeAction,
        plan: OAuthRetryPlan,
    ) -> ConnectFailure {
        match begin_oauth_flow(
            oauth_rt,
            pending_oauth_urls,
            name,
            entry,
            plan.www_authenticate.as_deref(),
            plan.scopes.clone(),
        )
        .await
        {
            Ok(_) => format!(
                "MCP server '{name}' requires OAuth authorization; open MCP status to sign in"
            )
            .into(),
            Err(error) => {
                let minimum = match &error {
                    oauth::OAuthRequestError::Transport(_) => Some(Duration::ZERO),
                    oauth::OAuthRequestError::Retryable { minimum, .. } => Some(*minimum),
                    oauth::OAuthRequestError::Permanent(_)
                    | oauth::OAuthRequestError::Rejected(_)
                    | oauth::OAuthRequestError::AmbiguousLegacyChallenge => None,
                };
                ConnectFailure {
                    message: format!("MCP server '{name}': OAuth authorization failed: {error}"),
                    teardown_retry: None,
                    retry: minimum.map(|minimum| ConnectRetry {
                        minimum,
                        action,
                        plan: Some(plan),
                    }),
                }
            }
        }
    }

    async fn required_bearer(
        oauth_rt: &OAuthRuntime,
        name: &str,
        config: &McpServerConfig,
        action: OAuthHandshakeAction,
        plan: Option<&OAuthRetryPlan>,
    ) -> Result<Option<OAuthBearer>, ConnectFailure> {
        let (Some(required), Some(url)) = (required_sign_in(config), oauth_resource_url(config))
        else {
            return Ok(None);
        };
        let retry = |message: String, minimum| ConnectFailure {
            message,
            teardown_retry: None,
            retry: Some(ConnectRetry {
                minimum,
                action,
                plan: plan.cloned(),
            }),
        };
        let Some(token) = oauth_rt.store().token(name).await.map_err(|e| {
            retry(
                format!("MCP server '{name}': OAuth token lookup failed: {e}"),
                Duration::ZERO,
            )
        })?
        else {
            return Ok(None);
        };
        if let Some(error) = saved_desktop_blocks_ordinary_restore(&token.token) {
            return Err(error.to_owned().into());
        }
        let desktop = oauth_rt.gmail_desktop_dispatch(name, config);
        if token.token.server_name == name
            && matches_required_grant(required, url, &token.token)
            && token.token.gmail_desktop_binding == desktop.as_ref().map(|guard| guard.binding)
            && desktop.as_ref().is_none_or(|guard| guard.is_current())
        {
            if !token.is_expired() {
                return Ok(Some(OAuthBearer {
                    desktop,
                    ..OAuthBearer::expiring(
                        token.token.access_token,
                        token.grant_id,
                        token.token.expires_at,
                    )
                }));
            }
            if token.token.refresh_token.is_some() {
                match oauth_refresh(
                    oauth_rt,
                    name,
                    url,
                    plan.and_then(|p| p.www_authenticate.as_deref()),
                    &token,
                    Some(config),
                )
                .await
                {
                    Ok(bearer) => return Ok(Some(bearer)),
                    Err(RefreshFailure::Transient(error, minimum)) => {
                        return Err(retry(error, minimum));
                    }
                    Err(RefreshFailure::Permanent(error)) => return Err(error.into()),
                    Err(RefreshFailure::Rejected(_)) => {}
                }
            }
        }
        oauth_rt.delete_token(name).await.map_err(|e| {
            retry(
                format!("MCP server '{name}': OAuth token removal failed: {e}"),
                Duration::ZERO,
            )
        })?;
        Ok(None)
    }

    /// Read all MCP config files in priority order, merging by server name
    /// (first-seen wins).
    fn read_all_configs(
        trusted: Option<HashMap<String, McpServerConfig>>,
    ) -> Result<McpConfigEntries, String> {
        let environment = phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect();
        let home = environment.home();
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut native_slots = trusted
            .as_ref()
            .map(|configs| configs.keys().cloned().collect())
            .unwrap_or_default();
        let native = match trusted {
            Some(configs) => configs,
            None => Self::read_native_mcp_config(&environment.user_config_path()?)?,
        };
        Ok(Self::merge_config_sources(
            native,
            &[
                (home.join(".claude.json"), McpConfigSource::User),
                (home.join(".cursor/mcp.json"), McpConfigSource::User),
                (cwd.join(".mcp.json"), McpConfigSource::Other),
                (home.join(".config/mcp/mcp.json"), McpConfigSource::User),
            ],
            &mut native_slots,
        ))
    }

    #[cfg(test)]
    fn read_config_sources(
        native_path: &Path,
        json_paths: &[PathBuf],
    ) -> Result<Vec<(String, McpServerConfig)>, String> {
        let native = Self::read_native_mcp_config(native_path)?;
        let json_paths: Vec<_> = json_paths
            .iter()
            .cloned()
            .map(|path| (path, McpConfigSource::User))
            .collect();
        Ok(
            Self::merge_config_sources(native, &json_paths, &mut HashSet::new())
                .into_iter()
                .map(|(name, config, _)| (name, config))
                .collect(),
        )
    }

    fn merge_config_sources(
        native: HashMap<String, McpServerConfig>,
        json_paths: &[(PathBuf, McpConfigSource)],
        native_slots: &mut HashSet<String>,
    ) -> McpConfigEntries {
        let mut seen: HashMap<_, _> = native
            .into_iter()
            .map(|(name, config)| (name, (config, McpConfigSource::User)))
            .collect();
        for (path, source) in json_paths {
            if !path.exists() {
                continue;
            }

            let content = match std::fs::read_to_string(path) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        "Failed to read MCP config: {e}"
                    );
                    continue;
                }
            };

            let parsed: Value = match serde_json::from_str(&content) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(
                        path = %path.display(),
                        "Failed to parse MCP config: {e}"
                    );
                    continue;
                }
            };

            let Some(servers) = parsed.get("mcpServers").and_then(|v| v.as_object()) else {
                continue;
            };

            for (name, cfg) in servers {
                native_slots.remove(name);
                if seen.contains_key(name) {
                    continue; // first-seen wins
                }

                if let Some(config) = Self::classify_config_entry(name, cfg) {
                    tracing::debug!(
                        server = %name,
                        path = %path.display(),
                        "Found MCP server config"
                    );
                    seen.insert(name.clone(), (config, *source));
                } else {
                    tracing::debug!(
                        server = %name,
                        path = %path.display(),
                        "Skipping unusable MCP server config"
                    );
                }
            }
        }

        seen.into_iter()
            .map(|(name, (config, source))| {
                let source = if native_slots.contains(&name) {
                    McpConfigSource::TrustedNativeUser
                } else {
                    source
                };
                (name, config, source)
            })
            .collect()
    }

    /// Validate the native MCP section without connecting to any servers.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic if the native user configuration is unreadable or invalid.
    pub fn validate_native_config(path: &Path) -> Result<(), String> {
        Self::read_native_mcp_config(path).map(|_| ())
    }

    fn read_native_mcp_config(path: &Path) -> Result<HashMap<String, McpServerConfig>, String> {
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && native_config_is_absent(path) =>
            {
                return Ok(HashMap::new());
            }
            Err(error) => {
                return Err(format!(
                    "Cannot read Phoenix config at {}: {}",
                    path.display(),
                    error.kind()
                ));
            }
        };
        Self::parse_native_mcp_config(&content, path)
    }

    /// Parse native MCP entries from bytes already admitted by the caller's path policy.
    /// # Errors
    /// Rejects malformed native MCP configuration without including file contents.
    pub fn parse_native_mcp_config(
        content: &str,
        path: &Path,
    ) -> Result<HashMap<String, McpServerConfig>, String> {
        let file: NativeMcpConfig = toml::from_str(content).map_err(|error: toml::de::Error| {
            let line = error
                .span()
                .and_then(|span| content.as_bytes().get(..span.start))
                .map_or(1, |prefix| prefix.split(|byte| *byte == b'\n').count());
            format!(
                "Invalid Phoenix TOML or mcp_servers table at {}:{line}",
                path.display()
            )
        })?;
        if file.version != 1 {
            return Err(format!(
                "Phoenix MCP configuration at {} requires version = 1",
                path.display()
            ));
        }
        file.mcp_servers.unwrap_or_default().into_iter().map(|(name, entry)| {
            let config = Self::classify_native_config_entry(&name, &entry)
                .ok_or_else(|| format!("Invalid Phoenix MCP server {name:?} in {}", path.display()))?;
            tracing::debug!(server = %name, path = %path.display(), "Found native MCP server config");
            Ok((name, config))
        }).collect()
    }

    fn apply_native_ember_sharing(entry: &Value, config: &mut McpServerConfig) -> Option<()> {
        if ["oauth", "auth"].iter().any(|key| {
            entry
                .get(*key)
                .and_then(|value| value.get("share_ember_tools"))
                .is_some()
        }) {
            return None;
        }
        if let Some(value) = entry.get("share_ember_tools") {
            let McpServerConfig::Http {
                auth: HttpAuth::OAuth(oauth),
                ..
            } = config
            else {
                return None;
            };
            oauth.share_ember_tools = value.as_bool()?;
        }
        Some(())
    }

    fn apply_native_required_sign_in(entry: &Value, config: &mut McpServerConfig) -> Option<()> {
        if let Some(value) = entry
            .get("oauth")
            .and_then(|oauth| oauth.get("requireSignIn"))
        {
            if value.as_bool()? {
                let McpServerConfig::Http {
                    auth: HttpAuth::OAuth(oauth),
                    ..
                } = config
                else {
                    return None;
                };
                oauth
                    .client_id
                    .as_deref()
                    .filter(|id| !id.trim().is_empty())?;
                oauth.require_sign_in = true;
            }
        }
        Some(())
    }

    fn apply_native_legacy_google_identity_proxy(
        entry: &Value,
        config: &mut McpServerConfig,
    ) -> Option<()> {
        if let Some(value) = entry
            .get("oauth")
            .and_then(|oauth| oauth.get("legacyGoogleIdentityScopes"))
        {
            let McpServerConfig::Http {
                auth: HttpAuth::OAuth(oauth),
                url,
                ..
            } = config
            else {
                return None;
            };
            let proxy: LegacyGoogleIdentityProxy = serde_json::from_value(value.clone()).ok()?;
            if oauth.gmail_desktop != GmailDesktopMode::Off
                || proxy.client_id.trim().is_empty()
                || oauth
                    .client_id
                    .as_ref()
                    .is_some_and(|id| id != &proxy.client_id)
                || ![
                    url.as_str(),
                    &proxy.issuer,
                    &proxy.authorization_endpoint,
                    &proxy.token_endpoint,
                ]
                .into_iter()
                .all(valid_legacy_proxy_url)
            {
                return None;
            }
            oauth.legacy_google_identity_proxy = Some(Box::new(proxy));
        }
        Some(())
    }

    fn classify_native_config_entry(name: &str, entry: &Value) -> Option<McpServerConfig> {
        let mut config = Self::classify_config_entry_inner(name, entry, true)?;
        Self::apply_native_ember_sharing(entry, &mut config)?;
        Self::apply_native_required_sign_in(entry, &mut config)?;
        if let Some(value) = entry
            .get("oauth")
            .and_then(|oauth| oauth.get("gmailDesktop"))
        {
            if value.as_bool()? {
                let McpServerConfig::Http {
                    auth: HttpAuth::OAuth(oauth),
                    url,
                    headers,
                    ..
                } = &mut config
                else {
                    return None;
                };
                if url != gmail_desktop::RESOURCE
                    || !oauth.require_sign_in
                    || oauth.callback.is_none()
                    || entry.get("auth").is_some()
                    || !ember_desktop_read_only_scopes(&oauth.scopes)
                    || entry.get("command").is_some()
                    || !headers.is_empty()
                    || entry
                        .get("oauth")
                        .and_then(Value::as_object)?
                        .keys()
                        .any(|key| {
                            !matches!(
                                key.as_str(),
                                "clientId"
                                    | "callback"
                                    | "callbackUrl"
                                    | "callbackPort"
                                    | "scopes"
                                    | "requireSignIn"
                                    | "gmailDesktop"
                                    | "gmailDesktopManagement"
                            )
                        })
                {
                    return None;
                }
                oauth.gmail_desktop = GmailDesktopMode::Unavailable;
            }
        }
        if let Some(value) = entry
            .get("oauth")
            .and_then(|oauth| oauth.get("gmailDesktopManagement"))
        {
            let McpServerConfig::Http {
                auth: HttpAuth::OAuth(oauth),
                ..
            } = &mut config
            else {
                return None;
            };
            if oauth.gmail_desktop != GmailDesktopMode::Unavailable {
                return None;
            }
            oauth.gmail_desktop_management = value.as_bool()?;
        }
        Self::apply_native_legacy_google_identity_proxy(entry, &mut config)?;
        let valid_string_map = |key| {
            entry.get(key).is_none_or(|raw| {
                raw.as_object()
                    .is_some_and(|map| map.values().all(Value::is_string))
            })
        };
        let valid = match &config {
            McpServerConfig::Http {
                url, headers, auth, ..
            } => {
                reqwest::Url::parse(url)
                    .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                    && valid_string_map("headers")
                    && http::build_request_headers(name, headers, auth).is_ok()
            }
            McpServerConfig::Stdio {
                command, args, env, ..
            } => {
                !command.trim().is_empty()
                    && !command.contains('\0')
                    && args.iter().all(|arg| !arg.contains('\0'))
                    && env.iter().all(|(key, value)| {
                        !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0')
                    })
                    && valid_string_map("env")
                    && entry.get("args").is_none_or(|args| {
                        args.as_array()
                            .is_some_and(|items| items.iter().all(Value::is_string))
                    })
            }
        };
        valid.then_some(config)
    }

    /// Classify one `mcpServers` entry into a transport-tagged config
    /// (REQ-MCP-001): `"type": "http"` + `url` selects HTTP, a `command`
    /// field selects stdio. Returns `None` (the entry is skipped) when
    /// neither is usable, with the reason at `debug` level.
    fn classify_config_entry(name: &str, cfg: &Value) -> Option<McpServerConfig> {
        Self::classify_config_entry_inner(name, cfg, false)
    }

    fn classify_config_entry_inner(
        name: &str,
        cfg: &Value,
        native: bool,
    ) -> Option<McpServerConfig> {
        if !native
            && cfg
                .get("oauth")
                .is_some_and(|oauth| oauth.get("gmailDesktopManagement").is_some())
        {
            return None;
        }
        if !native && cfg.get("share_ember_tools").is_some() {
            tracing::warn!(server = %name, "share_ember_tools is only supported in native MCP config; skipping server");
            return None;
        }
        if !native
            && cfg
                .get("oauth")
                .and_then(|oauth| oauth.get("gmailDesktop"))
                .is_some_and(|value| value != &Value::Bool(false))
        {
            return None;
        }
        let tool_call_timeout = match cfg.get("timeoutSeconds") {
            None => DEFAULT_TOOL_CALL_TIMEOUT,
            Some(value) => {
                let Some(seconds) = value.as_u64().filter(|seconds| *seconds > 0) else {
                    tracing::debug!(
                        server = %name,
                        "'timeoutSeconds' must be a positive integer; skipping server"
                    );
                    return None;
                };
                Duration::from_secs(seconds)
            }
        };
        if cfg.get("type").and_then(|v| v.as_str()) == Some("http") {
            let Some(url) = cfg.get("url").and_then(|v| v.as_str()) else {
                tracing::debug!(server = %name, "HTTP MCP server without 'url' field");
                return None;
            };
            // An explicit static credential under `auth` wins; otherwise the
            // top-level `oauth` object (Claude Code's shape) selects OAuth;
            // otherwise no credential, and a 401 still drives OAuth discovery.
            let auth = match cfg.get("auth") {
                Some(auth) => Self::classify_http_auth(name, auth)?,
                None => match cfg.get("oauth") {
                    Some(oauth) => Self::classify_oauth_auth(name, oauth)?,
                    None => HttpAuth::None,
                },
            };
            return Some(McpServerConfig::Http {
                url: url.to_string(),
                headers: string_map(cfg.get("headers")),
                auth,
                tool_call_timeout,
            });
        }

        // Must have a command field (stdio transport).
        let Some(command) = cfg.get("command").and_then(|v| v.as_str()) else {
            tracing::debug!(server = %name, "MCP server without 'command' field");
            return None;
        };

        let args: Vec<String> = cfg
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        Some(McpServerConfig::Stdio {
            command: command.to_string(),
            args,
            env: string_map(cfg.get("env")),
            tool_call_timeout,
        })
    }

    /// Classify an HTTP entry's `auth` object: `{"bearer": "<token>"}` or
    /// `{"headers": {...}}` is an explicit static credential (REQ-MCP-008). An
    /// unrecognized or malformed shape skips the server -- silently
    /// downgrading an intended credential to no-auth would change which
    /// authorization path a 401 takes. OAuth is declared by the sibling
    /// top-level `oauth` field (Claude Code's shape), not under `auth`.
    fn classify_http_auth(name: &str, auth: &Value) -> Option<HttpAuth> {
        if let Some(token) = auth.get("bearer").and_then(|v| v.as_str()) {
            return Some(HttpAuth::Static(StaticCred::Bearer(token.to_string())));
        }
        if let Some(headers_value) = auth.get("headers") {
            let Some(object) = headers_value.as_object() else {
                tracing::debug!(server = %name, "'auth.headers' is not an object");
                return None;
            };
            let mut headers = HashMap::new();
            for (key, value) in object {
                let Some(value) = value.as_str() else {
                    tracing::debug!(
                        server = %name,
                        header = %key,
                        "'auth.headers' value is not a string"
                    );
                    return None;
                };
                headers.insert(key.clone(), value.to_string());
            }
            if headers.is_empty() {
                tracing::debug!(server = %name, "'auth.headers' is empty");
                return None;
            }
            return Some(HttpAuth::Static(StaticCred::Headers(headers)));
        }
        if auth.get("oauth").is_some() {
            tracing::warn!(
                server = %name,
                "'auth.oauth' is no longer read; move the OAuth config to the top-level \
                 'oauth' field (Claude Code's shape). Skipping this server until then."
            );
            return None;
        }
        tracing::debug!(server = %name, "HTTP MCP server with unrecognized 'auth' shape");
        None
    }

    /// Classify the top-level `oauth` value (Claude Code's shape): `true` or
    /// an object without a `clientId` selects OAuth with a dynamically
    /// registered client; an object carrying `clientId` pre-configures the
    /// (public) client identity for an authorization server that disables DCR
    /// (REQ-MCP-010). A whitespace-delimited `scopes` string supplies the
    /// initial authorization scope set (REQ-MCP-011). No client secret is read:
    /// the flow is authorization-code + PKCE, a public client.
    fn classify_oauth_auth(name: &str, oauth_value: &Value) -> Option<HttpAuth> {
        match oauth_value {
            Value::Bool(true) => Some(HttpAuth::OAuth(OAuthConfig::default())),
            Value::Object(fields) => {
                let scopes = match fields.get("scopes") {
                    None => Vec::new(),
                    Some(Value::String(scopes)) => {
                        let mut parsed = Vec::new();
                        extend_unique(&mut parsed, scopes.split_whitespace());
                        if parsed.is_empty() {
                            tracing::debug!(
                                server = %name,
                                "'oauth.scopes' must contain at least one scope; skipping server"
                            );
                            return None;
                        }
                        parsed
                    }
                    Some(_) => {
                        tracing::debug!(
                            server = %name,
                            "'oauth.scopes' must be a whitespace-delimited string; skipping server"
                        );
                        return None;
                    }
                };

                let client_id = match fields.get("clientId") {
                    Some(Value::String(client_id)) if !client_id.is_empty() => {
                        Some(client_id.clone())
                    }
                    Some(_) => {
                        tracing::debug!(
                            server = %name,
                            "'oauth.clientId' must be a non-empty string; skipping server"
                        );
                        return None;
                    }
                    None => None,
                };
                let callback = if client_id.is_some() || fields.contains_key("callbackUrl") {
                    match LoopbackCallback::from_config(fields) {
                        Ok(callback) => callback,
                        Err(reason) => {
                            tracing::debug!(server = %name, reason, "Invalid OAuth callback; skipping server");
                            return None;
                        }
                    }
                } else {
                    None
                };

                Some(HttpAuth::OAuth(OAuthConfig {
                    client_id,
                    callback,
                    scopes,
                    ..OAuthConfig::default()
                }))
            }
            Value::Null
            | Value::Bool(false)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_) => {
                tracing::debug!(server = %name, "'oauth' must be true or an object");
                None
            }
        }
    }
}

fn native_config_is_absent(path: &Path) -> bool {
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                return ancestor != path
                    && (!metadata.is_symlink() || std::fs::metadata(ancestor).is_ok());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    false
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeMcpConfig {
    version: u32,
    #[serde(rename = "agents")]
    _agents: Option<serde::de::IgnoredAny>,
    #[serde(rename = "tiers")]
    _tiers: Option<serde::de::IgnoredAny>,
    #[serde(rename = "llm")]
    _llm: Option<serde::de::IgnoredAny>,
    #[serde(rename = "models")]
    _models: Option<serde::de::IgnoredAny>,
    #[serde(rename = "access")]
    _access: Option<serde::de::IgnoredAny>,
    #[serde(rename = "routing")]
    _routing: Option<serde::de::IgnoredAny>,
    #[serde(rename = "compaction")]
    _compaction: Option<serde::de::IgnoredAny>,
    mcp_servers: Option<std::collections::BTreeMap<String, Value>>,
}

/// Result of an MCP config reload.
#[derive(Debug, Clone, serde::Serialize)]
pub struct McpReloadResult {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub restarted: Vec<String>,
    pub unchanged: Vec<String>,
    pub failed: Vec<McpReloadFailure>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct McpReloadFailure {
    pub server: String,
    pub action: String,
    pub error: String,
}

/// Parsed MCP server configuration from a config file, tagged by transport
/// (REQ-MCP-001). `PartialEq` is the reload reconciler's unchanged-vs-restart
/// comparison (REQ-MCP-015), so every field of both variants participates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerConfig {
    Stdio {
        command: String,
        args: Vec<String>,
        env: HashMap<String, String>,
        tool_call_timeout: Duration,
    },
    Http {
        url: String,
        /// Generic per-request headers (org id, beta flag, ...) attached
        /// under ANY auth scheme; they do not imply auth and must not
        /// preempt OAuth (REQ-MCP-008).
        headers: HashMap<String, String>,
        auth: HttpAuth,
        tool_call_timeout: Duration,
    },
}

impl McpServerConfig {
    fn tool_call_deadline(&self) -> Result<phoenix_time::timer::Instant, McpOneShotError> {
        phoenix_time::timer::Instant::now()
            .checked_add(self.tool_call_timeout())
            .ok_or_else(|| {
                McpOneShotError::NotDispatched(
                    "MCP tool call timeout exceeds platform deadline range".into(),
                )
            })
    }

    fn tool_call_timeout(&self) -> Duration {
        match self {
            Self::Stdio {
                tool_call_timeout, ..
            }
            | Self::Http {
                tool_call_timeout, ..
            } => *tool_call_timeout,
        }
    }
}

impl McpServerConfig {
    fn shares_ember_tools(&self) -> bool {
        oauth_config(self).is_some_and(|oauth| oauth.share_ember_tools)
    }

    fn transport_kind(&self) -> McpTransportKind {
        match self {
            Self::Stdio { .. } => McpTransportKind::Stdio,
            Self::Http { .. } => McpTransportKind::Http,
        }
    }

    /// The declared auth scheme. Stdio has none; an HTTP server reflects its
    /// `auth` field (a `none` HTTP server may still reach OAuth via a 401).
    fn auth_kind(&self) -> McpAuthKind {
        match self {
            Self::Stdio { .. }
            | Self::Http {
                auth: HttpAuth::None,
                ..
            } => McpAuthKind::None,
            Self::Http {
                auth: HttpAuth::Static(_),
                ..
            } => McpAuthKind::Static,
            Self::Http {
                auth: HttpAuth::OAuth(_),
                ..
            } => McpAuthKind::Oauth,
        }
    }
}

fn extend_unique<'a>(target: &mut Vec<String>, scopes: impl IntoIterator<Item = &'a str>) {
    for scope in scopes {
        if !target.iter().any(|existing| existing == scope) {
            target.push(scope.to_string());
        }
    }
}

/// Auth credential for an HTTP server, distinct from the generic `headers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpAuth {
    /// No credential; a 401 starts OAuth discovery.
    None,
    /// An explicit config credential; a 401 against it is a hard failure,
    /// never an OAuth flow (REQ-MCP-008).
    Static(StaticCred),
    /// OAuth 2.1 configuration, including an optional pre-configured client
    /// identity and the initial scopes requested from the operator.
    OAuth(OAuthConfig),
}

/// Current cached transport classification for an operator's grant review.
/// The endpoint is used only for resource matching; it is not a credential source.
pub enum BrokerReviewSource {
    Unknown,
    Stdio,
    Static,
    Http(String),
}

/// An explicit, config-supplied auth credential (REQ-MCP-008).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaticCred {
    Bearer(String),
    /// Designated auth headers (e.g. an API-key header), NOT the generic
    /// per-request `headers`.
    Headers(HashMap<String, String>),
}

/// Operator-supplied OAuth behavior from the top-level `oauth` config object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OAuthConfig {
    pub client_id: Option<String>,
    pub callback: Option<LoopbackCallback>,
    pub scopes: Vec<String>,
    legacy_google_identity_proxy: Option<Box<LegacyGoogleIdentityProxy>>,
    require_sign_in: bool,
    gmail_desktop: GmailDesktopMode,
    gmail_desktop_management: bool,
    share_ember_tools: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyGoogleIdentityProxy {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    client_id: String,
}

impl LegacyGoogleIdentityProxy {
    fn matches(
        &self,
        metadata: &oauth::AuthServerMetadata,
        registration: &OAuthRegistrationRecord,
    ) -> bool {
        metadata.issuer == registration.auth_server
            && self.client_id == registration.client_id
            && self.authorization_endpoint == metadata.authorization_endpoint
            && self.token_endpoint == metadata.token_endpoint
            && [&self.authorization_endpoint, &self.token_endpoint]
                .into_iter()
                .all(|endpoint| {
                    reqwest::Url::parse(endpoint).is_ok_and(|url| {
                        !url.query_pairs().any(|(key, _)| {
                            [
                                "client_id",
                                "resource",
                                "redirect_uri",
                                "state",
                                "response_type",
                                "code_challenge",
                                "code_challenge_method",
                            ]
                            .iter()
                            .any(|reserved| key.eq_ignore_ascii_case(reserved))
                        })
                    })
                })
    }
}

fn valid_legacy_proxy_url(text: &str) -> bool {
    reqwest::Url::parse(text).is_ok_and(|url| {
        url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https"
                || (url.scheme() == "http"
                    && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))))
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum GmailDesktopMode {
    #[default]
    Off,
    Unavailable,
    Bound(GmailDesktopBinding),
}

fn gmail_desktop_mode(config: &McpServerConfig) -> GmailDesktopMode {
    oauth_config(config).map_or(GmailDesktopMode::Off, |config| config.gmail_desktop)
}

/// Exact tool names accepted by native MCP opt-in and tool restrictions.
#[must_use]
pub fn valid_native_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn ember_desktop_read_only_scopes(scopes: &[String]) -> bool {
    use phoenix_core::mcp_oauth_grant::{exact_gmail_desktop_scopes, GMAIL_DESKTOP_READ_SCOPES};
    exact_gmail_desktop_scopes(
        scopes.iter().map(String::as_str),
        &GMAIL_DESKTOP_READ_SCOPES,
    )
}

fn gmail_desktop_management_upgrade(
    config: &McpServerConfig,
) -> Option<phoenix_core::mcp_oauth_grant::GmailDesktopManagementUpgrade> {
    let oauth = required_sign_in(config)?;
    let GmailDesktopMode::Bound(predecessor) = oauth.gmail_desktop else {
        return None;
    };
    if !oauth.gmail_desktop_management || !ember_desktop_read_only_scopes(&oauth.scopes) {
        return None;
    }
    phoenix_core::mcp_oauth_grant::GmailDesktopManagementUpgrade::new(predecessor)
}

const SAVED_GMAIL_MANAGEMENT: &str =
    "Gmail Desktop management login saved; the connection requires the exact Ember grant pin";

fn is_management_grant(record: &OAuthTokenWrite) -> bool {
    record
        .gmail_desktop_binding
        .is_some_and(GmailDesktopBinding::is_management)
}

fn saved_desktop_blocks_ordinary_restore(record: &OAuthTokenWrite) -> Option<&'static str> {
    match oauth::protected_desktop_grant_kind(record)? {
        RemovableGmailDesktopGrantKind::Management => Some(SAVED_GMAIL_MANAGEMENT),
        RemovableGmailDesktopGrantKind::BlockedLegacy => {
            Some("Saved Gmail Desktop login has scopes outside the configured read-only profile")
        }
    }
}

fn management_scopes() -> Vec<String> {
    phoenix_core::mcp_oauth_grant::GMAIL_DESKTOP_MANAGEMENT_SCOPES
        .map(str::to_owned)
        .to_vec()
}

fn matches_pinned_required_grant(
    config: &OAuthConfig,
    url: &str,
    record: &OAuthTokenWrite,
) -> bool {
    use phoenix_core::mcp_oauth_grant::{
        exact_gmail_desktop_scopes, GmailDesktopManagementUpgrade, GMAIL_DESKTOP_MANAGEMENT_SCOPES,
    };
    if !is_management_grant(record) {
        return matches_required_grant(config, url, record);
    }
    let GmailDesktopMode::Bound(configured) = config.gmail_desktop else {
        return false;
    };
    config.gmail_desktop_management
        && ember_desktop_read_only_scopes(&config.scopes)
        && GmailDesktopManagementUpgrade::new(configured).map(GmailDesktopManagementUpgrade::target)
            == record.gmail_desktop_binding
        && url == gmail_desktop::RESOURCE
        && record.resource == oauth::canonical_resource(url)
        && record.loopback_registration_id.is_none()
        && exact_gmail_desktop_scopes(
            record.scopes.iter().map(String::as_str),
            &GMAIL_DESKTOP_MANAGEMENT_SCOPES,
        )
        && record.refresh_target.as_ref().is_some_and(|target| {
            target.issuer == gmail_desktop::ISSUER
                && target.token_endpoint == gmail_desktop::TOKEN_ENDPOINT
                && config.client_id.as_deref() == Some(target.client_id.as_str())
        })
        && http::valid_access_token(&record.access_token)
}

fn configured_gmail_desktop(
    config: &McpServerConfig,
) -> Option<(&str, &LoopbackCallback, &[String])> {
    let oauth = required_sign_in(config)?;
    if oauth.gmail_desktop == GmailDesktopMode::Off
        || oauth_resource_url(config)? != gmail_desktop::RESOURCE
    {
        return None;
    }
    let id = oauth.client_id.as_deref()?;
    let callback = oauth.callback.as_ref()?;
    ember_desktop_read_only_scopes(&oauth.scopes).then_some((id, callback, &oauth.scopes[..]))
}

fn admit_gmail_desktop(
    path: &Path,
    name: &str,
    config: &McpServerConfig,
    contents: &str,
) -> Result<Option<String>, String> {
    let Some((id, callback, scopes)) = configured_gmail_desktop(config) else {
        return Ok(None);
    };
    let verified = McpClientManager::parse_native_mcp_config(contents, path)?;
    let Some(verified_config) = verified.get(name) else {
        return Ok(None);
    };
    let Some((verified_id, verified_callback, verified_scopes)) =
        configured_gmail_desktop(verified_config)
    else {
        return Ok(None);
    };
    Ok((id == verified_id
        && callback == verified_callback
        && scopes == verified_scopes
        && config.tool_call_timeout() == verified_config.tool_call_timeout()
        && required_sign_in(config).map(|oauth| oauth.gmail_desktop_management)
            == required_sign_in(verified_config).map(|oauth| oauth.gmail_desktop_management))
    .then(|| id.to_owned()))
}

fn gmail_desktop_binding(
    name: &str,
    config: &McpServerConfig,
    revision: [u8; 32],
) -> Option<GmailDesktopBinding> {
    use sha2::{Digest, Sha256};

    let (id, callback, scopes) = configured_gmail_desktop(config)?;
    let mut hash = Sha256::new();
    hash.update(b"phoenix-gmail-desktop-grant-v1");
    hash.update(revision);
    hash.update(config.tool_call_timeout().as_nanos().to_be_bytes());
    for field in [
        name,
        id,
        &callback.0,
        gmail_desktop::RESOURCE,
        gmail_desktop::ISSUER,
        gmail_desktop::TOKEN_ENDPOINT,
    ]
    .into_iter()
    .chain(scopes.iter().map(String::as_str))
    {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    Some(GmailDesktopBinding::from_bytes(hash.finalize().into()))
}

fn bind_native_gmail_desktop_slot(path: &Path, name: &str, config: &mut McpServerConfig) {
    if gmail_desktop_mode(config) != GmailDesktopMode::Unavailable {
        return;
    }
    match read_gmail_desktop(path, name, config) {
        Ok(Some((binding, _))) => {
            if let McpServerConfig::Http {
                auth: HttpAuth::OAuth(oauth),
                ..
            } = config
            {
                oauth.gmail_desktop = GmailDesktopMode::Bound(binding);
            }
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(server = %name, %error, "Gmail Desktop client unavailable");
        }
    }
}

fn read_gmail_desktop(
    path: &Path,
    name: &str,
    config: &McpServerConfig,
) -> Result<Option<(GmailDesktopBinding, gmail_desktop::Credential)>, String> {
    if configured_gmail_desktop(config).is_none() {
        return Ok(None);
    }
    let credential = gmail_desktop::read(path, |contents| {
        admit_gmail_desktop(path, name, config, contents)
    })?;
    Ok(credential.and_then(|credential| {
        Some((
            gmail_desktop_binding(name, config, credential.revision())?,
            credential,
        ))
    }))
}

#[derive(PartialEq, Eq)]
struct GmailDesktopDispatch {
    path: PathBuf,
    name: String,
    config: McpServerConfig,
    binding: GmailDesktopBinding,
}

impl GmailDesktopDispatch {
    fn is_current(&self) -> bool {
        let revision = gmail_desktop::current_revision(&self.path, |contents| {
            admit_gmail_desktop(&self.path, &self.name, &self.config, contents)
        });
        revision
            .ok()
            .flatten()
            .and_then(|revision| gmail_desktop_binding(&self.name, &self.config, revision))
            == Some(self.binding)
    }

    fn credential(&self) -> Option<gmail_desktop::Credential> {
        let (actual, credential) =
            read_gmail_desktop(&self.path, &self.name, &self.config).ok()??;
        (self.binding == actual).then_some(credential)
    }
}

impl OAuthRuntime {
    fn gmail_desktop_dispatch(
        &self,
        name: &str,
        config: &McpServerConfig,
    ) -> Option<Arc<GmailDesktopDispatch>> {
        let GmailDesktopMode::Bound(binding) = gmail_desktop_mode(config) else {
            return None;
        };
        Some(Arc::new(GmailDesktopDispatch {
            path: self.gmail_desktop_config_path.get()?.clone(),
            name: name.to_owned(),
            config: config.clone(),
            binding,
        }))
    }
}

/// An HTTP callback served by the loopback listener (REQ-MCP-020).
/// The private string retains the exact configured URI for OAuth matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackCallback(String);

impl LoopbackCallback {
    fn parse(uri: &str) -> Option<Self> {
        let url = reqwest::Url::parse(uri).ok()?;
        let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        (uri.get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
            && url.scheme() == "http"
            && local
            && url.port_or_known_default().is_some_and(|port| port != 0)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && !uri.contains('\\')
            && !uri.chars().any(|c| c.is_whitespace() || c.is_control()))
        .then(|| Self(uri.to_owned()))
    }

    fn from_port(port: u16) -> Option<Self> {
        (port != 0).then(|| Self(format!("http://localhost:{port}/callback")))
    }

    fn port(&self) -> u16 {
        self.url()
            .port_or_known_default()
            .expect("HTTP callback has a resolved port")
    }

    fn url(&self) -> reqwest::Url {
        reqwest::Url::parse(&self.0).expect("validated loopback callback")
    }

    fn from_config(fields: &serde_json::Map<String, Value>) -> Result<Option<Self>, &'static str> {
        match (fields.get("callbackUrl"), fields.get("callbackPort")) {
            (Some(_), Some(_)) => Err("callbackUrl and callbackPort are mutually exclusive"),
            (Some(value), None) => value.as_str().and_then(Self::parse).map(Some).ok_or(
                "callbackUrl must be an HTTP loopback URL without credentials, query or fragment",
            ),
            (None, Some(value)) => value
                .as_u64()
                .and_then(|port| u16::try_from(port).ok())
                .and_then(Self::from_port)
                .map(Some)
                .ok_or("callbackPort must be an integer 1-65535"),
            (None, None) => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_ember_policy_keeps_first_projection_on_reattachment() {
        let pin = |tool: &str| {
            Arc::new(NativeOAuthToolPin {
                endpoint: "https://oauth.example/mcp".into(),
                grant_id: McpOAuthGrantId::generate(),
                tools: BTreeSet::from([tool.to_owned()]),
            })
        };
        let first = pin("read");
        for original in [BTreeMap::new(), BTreeMap::from([("mail".into(), first)])] {
            let manager = McpClientManager::new();
            manager.install_shared_ember_pins(original.clone());
            manager.install_shared_ember_pins(BTreeMap::from([
                ("mail".into(), pin("write")),
                ("new-slot".into(), pin("read")),
            ]));
            let installed = manager.shared_ember_pins.get().unwrap();
            assert_eq!(installed.len(), original.len());
            for (slot, pin) in original {
                assert!(Arc::ptr_eq(&installed[&slot], &pin));
            }
        }
    }

    #[test]
    fn ready_replacement_selects_its_retained_issuer_not_the_first_sibling() {
        let retained = Some("https://retained.example");
        let prm = oauth::ProtectedResourceMetadata {
            authorization_servers: vec![
                "https://actually-first.example".into(),
                "https://retained.example/".into(),
            ],
            scopes_supported: vec!["narrow".into()],
        };
        assert_eq!(
            authorization_servers_for_lookup(&prm, retained).unwrap(),
            vec!["https://retained.example".to_owned()]
        );

        let no_retained_issuer = oauth::ProtectedResourceMetadata {
            authorization_servers: vec!["https://actually-first.example".into()],
            scopes_supported: vec!["narrow".into()],
        };
        assert!(matches!(
            authorization_servers_for_lookup(&no_retained_issuer, retained),
            Err(oauth::OAuthRequestError::Rejected(_))
        ));
    }

    #[test]
    fn consent_observation_identifies_effective_request_without_reinterpreting_scope() {
        let endpoint = "https://fixture.example/authorize";
        assert_eq!(
            observe_effective_consent_scope(endpoint, &[]),
            EffectiveScopeV1::Omitted
        );
        for ambiguous in [
            "scope=other",
            "SCOPE=read",
            "scope=read&sc%6Fpe=other",
            "scope=",
        ] {
            assert_eq!(
                observe_effective_consent_scope(
                    &format!("{endpoint}?{ambiguous}"),
                    &["read".into()]
                ),
                EffectiveScopeV1::Unproven
            );
        }
        let token = "scope-a,scope-b".to_owned();
        assert_eq!(
            observe_effective_consent_scope(
                &format!("{endpoint}?scope=scope-a%2Cscope-b"),
                std::slice::from_ref(&token)
            ),
            EffectiveScopeV1::Explicit(token)
        );
        assert_eq!(
            observe_effective_consent_scope(&format!("{endpoint}?scope=some-default"), &[]),
            EffectiveScopeV1::Unproven
        );
        assert_eq!(
            observe_effective_consent_scope(
                &format!("{endpoint}?scope=read+read"),
                &["read".into(), "read".into()]
            ),
            EffectiveScopeV1::Unproven
        );
    }

    #[test]
    fn first_sign_in_opt_in_is_native_http_public_client_only() {
        let native = |json: &Value| McpClientManager::classify_native_config_entry("s", json);
        let http = serde_json::json!({
            "type": "http", "url": "https://mcp.example.test/mcp",
            "oauth": { "clientId": "public-app", "requireSignIn": true }
        });
        assert!(required_sign_in(&native(&http).unwrap()).is_some());
        assert!(
            required_sign_in(&McpClientManager::classify_config_entry("s", &http).unwrap())
                .is_none()
        );
        let mut invalid = http.clone();
        invalid["auth"] = serde_json::json!({"bearer": "static"});
        assert!(native(&invalid).is_none());
        assert!(
            native(&serde_json::json!({"command": "fixture", "oauth": http["oauth"]})).is_none()
        );
        for value in [
            serde_json::json!({"requireSignIn": true}),
            serde_json::json!({"clientId": "  ", "requireSignIn": true}),
            serde_json::json!({"clientId": "public-app", "requireSignIn": "true"}),
        ] {
            invalid = http.clone();
            invalid["oauth"] = value;
            assert!(native(&invalid).is_none());
        }
        let mut off = http;
        off["oauth"]["requireSignIn"] = Value::Bool(false);
        assert!(required_sign_in(&native(&off).unwrap()).is_none());
    }

    #[test]
    fn required_sign_in_only_restores_matching_grant_material() {
        let url = "https://mcp.example.test/api";
        let config = OAuthConfig {
            require_sign_in: true,
            gmail_desktop: GmailDesktopMode::Off,
            gmail_desktop_management: false,
            client_id: Some("public-app".into()),
            share_ember_tools: false,
            scopes: vec!["fixture.read".into(), "fixture.write".into()],
            callback: None,
            legacy_google_identity_proxy: None,
        };
        let token = OAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            gmail_desktop_binding: None,
            server_name: "fixture".into(),
            resource: url.into(),
            scopes: vec![
                "fixture.write".into(),
                "fixture.read".into(),
                "extra".into(),
            ],
            access_token: "fixture-access".into(),
            refresh_token: None,
            expires_at: i64::MAX,
            loopback_registration_id: None,
            refresh_target: Some(McpOAuthRefreshTarget {
                issuer: "https://issuer.example.test".into(),
                token_endpoint: "https://issuer.example.test/token".into(),
                client_id: "public-app".into(),
            }),
        };
        assert!(matches_required_grant(&config, url, &token));
        assert!(!matches_required_grant(
            &config,
            "https://mcp.example.test/other",
            &token
        ));
        let mut wrong_client = token.clone();
        wrong_client.refresh_target.as_mut().unwrap().client_id = "other-app".into();
        assert!(!matches_required_grant(&config, url, &wrong_client));
        let mut legacy = token.clone();
        legacy.refresh_target = None;
        assert!(!matches_required_grant(&config, url, &legacy));
        let mut narrower = token.clone();
        narrower.scopes.retain(|scope| scope != "fixture.write");
        assert!(!matches_required_grant(&config, url, &narrower));
        let mut bearer = token;
        bearer.access_token = "Az09-._~+/==".into();
        assert!(matches_required_grant(&config, url, &bearer));
        for invalid in ["", "not a bearer", "a\tb", "=", "a=b", "é"] {
            bearer.access_token = invalid.into();
            assert!(!matches_required_grant(&config, url, &bearer));
        }
    }

    #[test]
    fn classify_entry_selects_stdio_for_command() {
        let cfg = serde_json::json!({
            "command": "uvx",
            "args": ["server"],
            "env": {"KEY": "v"},
        });
        let config = McpClientManager::classify_config_entry("s", &cfg).expect("stdio config");
        assert_eq!(
            config,
            McpServerConfig::Stdio {
                command: "uvx".to_string(),
                args: vec!["server".to_string()],
                env: HashMap::from([("KEY".to_string(), "v".to_string())]),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            }
        );
    }

    #[test]
    fn classify_entry_parses_and_validates_timeout_seconds() {
        let configured = serde_json::json!({
            "command": "uvx",
            "timeoutSeconds": 900,
        });
        let config =
            McpClientManager::classify_config_entry("s", &configured).expect("configured timeout");
        assert_eq!(config.tool_call_timeout(), Duration::from_secs(900));

        for invalid in [
            serde_json::json!(0),
            serde_json::json!(-1),
            serde_json::json!(1.5),
            serde_json::json!("300"),
        ] {
            let cfg = serde_json::json!({
                "command": "uvx",
                "timeoutSeconds": invalid,
            });
            assert_eq!(
                McpClientManager::classify_config_entry("s", &cfg),
                None,
                "invalid timeout must skip server: {cfg}"
            );
        }
    }

    #[test]
    fn native_mcp_entries_match_legacy_json_and_take_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("config.toml");
        let legacy = dir.path().join("mcp.json");
        std::fs::write(
            &native,
            r#"
version = 1
[agents.reviewer]
description = "Reviews changes"

[mcp_servers.remote]
type = "http"
url = "https://mcp.example/mcp"
headers = { "X-Org" = "engineering" }
timeoutSeconds = 9
oauth = { callbackUrl = "http://127.0.0.1:49173/callback", scopes = "read write" }

[mcp_servers.local]
command = "/bin/tool-server"
args = ["--stdio"]
env = { "MCP_LOG_LEVEL" = "warn" }

[mcp_servers.static]
type = "http"
url = "https://mcp.example/static"
auth.headers = { "X-Api-Key" = "test-credential" }
"#,
        )
        .unwrap();
        let expected_json = serde_json::json!({
            "mcpServers": {
                "remote": {
                    "type": "http",
                    "url": "https://mcp.example/mcp",
                    "headers": {"X-Org": "engineering"},
                    "timeoutSeconds": 9,
                    "oauth": {"callbackUrl": "http://127.0.0.1:49173/callback", "scopes": "read write"},
                },
                "local": {"command": "/bin/tool-server", "args": ["--stdio"],
                          "env": {"MCP_LOG_LEVEL": "warn"}},
                "static": {"type": "http", "url": "https://mcp.example/static",
                           "auth": {"headers": {"X-Api-Key": "test-credential"}}},
            }
        });
        std::fs::write(&legacy, expected_json.to_string()).unwrap();
        let native_only = McpClientManager::read_native_mcp_config(&native).unwrap();
        let legacy_only: HashMap<_, _> = McpClientManager::read_config_sources(
            &dir.path().join("missing.toml"),
            std::slice::from_ref(&legacy),
        )
        .unwrap()
        .into_iter()
        .collect();
        assert_eq!(native_only, legacy_only);
        assert_eq!(native_only.len(), 3);

        std::fs::write(
            &legacy,
            r#"{"mcpServers":{"remote":{"command":"other"},"fallback":{"command":"fallback"}}}"#,
        )
        .unwrap();
        let merged: HashMap<_, _> = McpClientManager::read_config_sources(&native, &[legacy])
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(merged.len(), 4);
        assert_eq!(merged["remote"], native_only["remote"]);
        assert!(matches!(merged["fallback"], McpServerConfig::Stdio { .. }));
    }

    #[test]
    fn invalid_native_mcp_config_prevents_reconciliation() {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("config.toml");
        let legacy = dir.path().join("mcp.json");
        std::fs::write(&legacy, r#"{"mcpServers":{"remote":{"command":"legacy"}}}"#).unwrap();
        for invalid in [
            "",
            "version = 2",
            "version = 1\n[mcp_servers",
            "version = 1\nmcp_servers = 'not a table'",
            "version = 1\n[mcp_server.remote]\ncommand = 'typo'",
            "version = 2\n[mcp_servers.remote]\ncommand = 'valid'",
            "version = 1\n[mcp_servers.remote]\ntype = 'http'",
            "version = 1\n[mcp_servers.remote]\ntype = 'http'\nurl = 'invalid'",
            "version = 1\n[mcp_servers.remote]\ntype = 'http'\nurl = 'https://example.com/mcp'\nheaders = { X = 1 }",
            "version = 1\n[mcp_servers.remote]\ntype = 'http'\nurl = 'https://example.com/mcp'\nheaders = { Authorization = 'bad placement' }",
            "version = 1\n[mcp_servers.remote]\ncommand = ' '",
            "version = 1\n[mcp_servers.remote]\ncommand = 'ok'\nargs = [1]",
            r#"version = 1
[mcp_servers.remote]
command = "ok"
args = ["\u0000"]
"#,
            "version = 1\n[mcp_servers.remote]\ncommand = 'ok'\nenv = { 'X=Y' = 'value' }",
            "version = 1\n[mcp_servers.remote]\ncommand = 'ok'\ntimeoutSeconds = 0",
        ] {
            std::fs::write(&native, invalid).unwrap();
            assert!(McpClientManager::validate_native_config(&native).is_err());
            assert!(
                McpClientManager::read_config_sources(&native, std::slice::from_ref(&legacy))
                    .is_err()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn dangling_native_config_symlink_is_a_read_failure() {
        let dir = tempfile::tempdir().unwrap();
        let native = dir.path().join("config.toml");
        let target = dir.path().join("shared.toml");
        assert!(McpClientManager::read_config_sources(&native, &[])
            .unwrap()
            .is_empty());
        std::os::unix::fs::symlink(&target, &native).unwrap();
        assert!(McpClientManager::read_config_sources(&native, &[]).is_err());
        std::fs::write(
            target,
            "version = 1\n[mcp_servers.local]\ncommand = '/bin/tools'",
        )
        .unwrap();
        assert_eq!(
            McpClientManager::read_config_sources(&native, &[])
                .unwrap()
                .len(),
            1
        );

        let parent = dir.path().join("phoenix-ide");
        let target_dir = dir.path().join("settings");
        let nested_config = parent.join("config.toml");
        std::os::unix::fs::symlink(&target_dir, &parent).unwrap();
        assert!(McpClientManager::read_config_sources(&nested_config, &[]).is_err());
        std::fs::create_dir(&target_dir).unwrap();
        assert!(McpClientManager::read_config_sources(&nested_config, &[])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn classify_entry_selects_http_with_headers_and_no_auth() {
        let cfg = serde_json::json!({
            "type": "http",
            "url": "https://example.com/mcp",
            "headers": {"X-Org": "acme"},
        });
        let config = McpClientManager::classify_config_entry("s", &cfg).expect("http config");
        assert_eq!(
            config,
            McpServerConfig::Http {
                url: "https://example.com/mcp".to_string(),
                headers: HashMap::from([("X-Org".to_string(), "acme".to_string())]),
                auth: HttpAuth::None,
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            }
        );
    }

    #[test]
    fn classify_entry_parses_static_credentials() {
        let bearer = serde_json::json!({
            "type": "http",
            "url": "https://example.com/mcp",
            "auth": {"bearer": "tok"},
        });
        assert_eq!(
            McpClientManager::classify_config_entry("s", &bearer),
            Some(McpServerConfig::Http {
                url: "https://example.com/mcp".to_string(),
                headers: HashMap::new(),
                auth: HttpAuth::Static(StaticCred::Bearer("tok".to_string())),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            })
        );

        let auth_headers = serde_json::json!({
            "type": "http",
            "url": "https://example.com/mcp",
            "auth": {"headers": {"X-Api-Key": "k"}},
        });
        assert_eq!(
            McpClientManager::classify_config_entry("s", &auth_headers),
            Some(McpServerConfig::Http {
                url: "https://example.com/mcp".to_string(),
                headers: HashMap::new(),
                auth: HttpAuth::Static(StaticCred::Headers(HashMap::from([(
                    "X-Api-Key".to_string(),
                    "k".to_string()
                )]))),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            })
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One table-driven assertion over all supported OAuth config shapes.
    fn classify_entry_parses_oauth_shapes() {
        // Bare OAuth (Claude Code's shape): client identity acquired
        // dynamically. An object without `clientId` (here, only callbackPort)
        // is still dynamic — the extra fields are Claude-Code-only.
        for oauth_value in [
            serde_json::json!(true),
            serde_json::json!({}),
            serde_json::json!({"callbackPort": 3118}),
        ] {
            let cfg = serde_json::json!({
                "type": "http",
                "url": "https://example.com/mcp",
                "oauth": oauth_value,
            });
            assert_eq!(
                McpClientManager::classify_config_entry("s", &cfg),
                Some(McpServerConfig::Http {
                    url: "https://example.com/mcp".to_string(),
                    headers: HashMap::new(),
                    auth: HttpAuth::OAuth(OAuthConfig::default()),
                    tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
                }),
                "oauth = {oauth_value} must select dynamic-client OAuth"
            );
        }

        // Pre-configured client for a DCR-less authorization server: `clientId`
        // names the pre-registered public app; the authorization server is
        // discovered and no client secret is accepted.
        let preconfigured = serde_json::json!({
            "type": "http",
            "url": "https://example.com/mcp",
            "oauth": {"clientId": "cid-1", "callbackPort": 3118},
        });
        assert_eq!(
            McpClientManager::classify_config_entry("slack", &preconfigured),
            Some(McpServerConfig::Http {
                url: "https://example.com/mcp".to_string(),
                headers: HashMap::new(),
                auth: HttpAuth::OAuth(OAuthConfig {
                    client_id: Some("cid-1".to_string()),
                    callback: LoopbackCallback::from_port(3118),
                    scopes: Vec::new(),
                    ..OAuthConfig::default()
                }),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            })
        );

        let configured_scopes = serde_json::json!({
            "type": "http",
            "url": "https://mcp.slack.com/mcp",
            "oauth": {
                "clientId": "1601185624273.8899143856786",
                "callbackPort": 3118,
                "scopes": "channels:history  groups:history channels:history chat:write"
            },
        });
        assert_eq!(
            McpClientManager::classify_config_entry("slack", &configured_scopes),
            Some(McpServerConfig::Http {
                url: "https://mcp.slack.com/mcp".to_string(),
                headers: HashMap::new(),
                auth: HttpAuth::OAuth(OAuthConfig {
                    client_id: Some("1601185624273.8899143856786".to_string()),
                    callback: LoopbackCallback::from_port(3118),
                    scopes: vec![
                        "channels:history".to_string(),
                        "groups:history".to_string(),
                        "chat:write".to_string(),
                    ],
                    ..OAuthConfig::default()
                }),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            })
        );

        let dynamic_with_scopes = serde_json::json!({
            "type": "http",
            "url": "https://example.com/mcp",
            "oauth": {"scopes": "read write"},
        });
        assert_eq!(
            McpClientManager::classify_config_entry("dynamic", &dynamic_with_scopes),
            Some(McpServerConfig::Http {
                url: "https://example.com/mcp".to_string(),
                headers: HashMap::new(),
                auth: HttpAuth::OAuth(OAuthConfig {
                    client_id: None,
                    callback: None,
                    scopes: vec!["read".to_string(), "write".to_string()],
                    ..OAuthConfig::default()
                }),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            })
        );

        // An explicit static `auth` credential wins over a sibling `oauth`.
        let static_wins = serde_json::json!({
            "type": "http",
            "url": "https://example.com/mcp",
            "auth": {"bearer": "tok"},
            "oauth": {"clientId": "cid-1"},
        });
        assert_eq!(
            McpClientManager::classify_config_entry("s", &static_wins),
            Some(McpServerConfig::Http {
                url: "https://example.com/mcp".to_string(),
                headers: HashMap::new(),
                auth: HttpAuth::Static(StaticCred::Bearer("tok".to_string())),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            })
        );
    }

    #[test]
    fn classify_oauth_rejects_malformed_scopes() {
        for bad in [
            serde_json::json!(""),
            serde_json::json!([]),
            serde_json::json!(42),
        ] {
            let cfg = serde_json::json!({
                "type": "http",
                "url": "https://example.com/mcp",
                "oauth": {"scopes": bad},
            });
            assert_eq!(
                McpClientManager::classify_config_entry("s", &cfg),
                None,
                "scopes {bad} must skip the server"
            );
        }
    }

    #[test]
    fn classify_oauth_rejects_malformed_callback_port() {
        // A present-but-unusable callbackPort skips the server rather than
        // silently falling back to a redirect the fixed-allowlist app rejects.
        for bad in [
            serde_json::json!("3118"),
            serde_json::json!(0),
            serde_json::json!(70000),
            serde_json::json!(-1),
            serde_json::json!(3.5),
        ] {
            let cfg = serde_json::json!({
                "type": "http",
                "url": "https://example.com/mcp",
                "oauth": {"clientId": "cid", "callbackPort": bad},
            });
            assert_eq!(
                McpClientManager::classify_config_entry("s", &cfg),
                None,
                "callbackPort {bad} must skip the server"
            );
        }
    }

    #[test]
    fn classify_oauth_callback_url_preserves_exact_loopback_address() {
        for uri in [
            "http://127.0.0.1:53682",
            "http://127.0.0.1:53682/",
            "http://localhost:3118/custom/callback",
            "http://[::1]:53682/encoded%20path",
            "http://localhost:80/callback",
        ] {
            let cfg = serde_json::json!({
                "type": "http", "url": "https://example.com/mcp",
                "oauth": {"clientId": "LOCAL_APPLICATION", "callbackUrl": uri},
            });
            let Some(McpServerConfig::Http {
                auth: HttpAuth::OAuth(oauth),
                ..
            }) = McpClientManager::classify_config_entry("snowflake", &cfg)
            else {
                panic!("valid callback {uri}");
            };
            let callback = oauth.callback.unwrap();
            assert_eq!(callback.0, uri);
            assert_eq!(
                callback.port(),
                reqwest::Url::parse(uri)
                    .unwrap()
                    .port_or_known_default()
                    .unwrap()
            );
        }
        assert_eq!(
            LoopbackCallback::from_port(3118).unwrap().0,
            "http://localhost:3118/callback"
        );
        assert_eq!(
            LoopbackCallback::from_port(80).unwrap().0,
            "http://localhost:80/callback"
        );
    }

    #[test]
    fn classify_oauth_rejects_unsafe_or_ambiguous_callback_url() {
        for bad in [
            serde_json::json!(null),
            serde_json::json!(53682),
            serde_json::json!("https://127.0.0.1:53682/"),
            serde_json::json!("http://example.com:53682/"),
            serde_json::json!("http://0.0.0.0:53682/"),
            serde_json::json!("http://127.0.0.2:53682/"),
            serde_json::json!("http://localhost.example.com:53682/"),
            serde_json::json!("http://user:password@localhost:53682/"),
            serde_json::json!("http://localhost:53682/?state=fixed"),
            serde_json::json!("http://localhost:53682/#fragment"),
            serde_json::json!("http://localhost:0/"),
            serde_json::json!("http://localhost:65536/"),
            serde_json::json!("http:/127.0.0.1:53682/"),
            serde_json::json!(" http://localhost:53682/"),
            serde_json::json!("http://local\nhost:53682/"),
        ] {
            let cfg = serde_json::json!({
                "type": "http", "url": "https://example.com/mcp",
                "oauth": {"callbackUrl": bad},
            });
            assert!(
                McpClientManager::classify_config_entry("s", &cfg).is_none(),
                "{bad}"
            );
        }
        for oauth in [
            serde_json::json!({"clientId": "", "callbackUrl": "http://127.0.0.1:53682/"}),
            serde_json::json!({"clientId": "cid", "callbackUrl": "http://127.0.0.1:53682/", "callbackPort": 53682}),
            serde_json::json!({"callbackUrl": "http://127.0.0.1:53682/", "callbackPort": 53682}),
        ] {
            let cfg = serde_json::json!({"type": "http", "url": "https://example.com/mcp", "oauth": oauth});
            assert!(
                McpClientManager::classify_config_entry("s", &cfg).is_none(),
                "{oauth}"
            );
        }
    }

    #[test]
    fn classify_legacy_auth_oauth_shape_is_skipped() {
        // The removed `auth.oauth` shape is no longer read; the server is
        // skipped (with a migration warning) rather than silently downgraded
        // to no-auth. OAuth now lives under the top-level `oauth` field.
        let cfg = serde_json::json!({
            "type": "http",
            "url": "https://example.com/mcp",
            "auth": {"oauth": true},
        });
        assert_eq!(McpClientManager::classify_config_entry("s", &cfg), None);
    }

    #[test]
    fn callback_request_query_extracts_query_verbatim() {
        assert_eq!(
            callback_request_query("GET /callback?code=abc&state=xyz HTTP/1.1\r\nHost: x\r\n"),
            "?code=abc&state=xyz"
        );
        // An error callback's query is forwarded just the same.
        assert_eq!(
            callback_request_query("GET /callback?error=access_denied&state=xyz HTTP/1.1"),
            "?error=access_denied&state=xyz"
        );
        // No query → empty (the real callback then reports a missing code).
        assert_eq!(callback_request_query("GET /callback HTTP/1.1"), "");
        assert_eq!(callback_request_query(""), "");
    }

    #[test]
    fn classify_entry_skips_unusable_entries() {
        // No command and not HTTP.
        let neither = serde_json::json!({"args": ["x"]});
        assert_eq!(McpClientManager::classify_config_entry("s", &neither), None);

        // HTTP without a url.
        let no_url = serde_json::json!({"type": "http"});
        assert_eq!(McpClientManager::classify_config_entry("s", &no_url), None);

        // Unrecognized auth shape must not silently downgrade to no-auth.
        let bad_auth = serde_json::json!({
            "type": "http",
            "url": "https://example.com/mcp",
            "auth": {"oauth2": true},
        });
        assert_eq!(
            McpClientManager::classify_config_entry("s", &bad_auth),
            None
        );

        // Malformed auth.headers must not become a partial/empty credential.
        for headers in [
            serde_json::json!("not-an-object"),
            serde_json::json!({"X-Api-Key": 42}),
            serde_json::json!({}),
        ] {
            let malformed = serde_json::json!({
                "type": "http",
                "url": "https://example.com/mcp",
                "auth": {"headers": headers},
            });
            assert_eq!(
                McpClientManager::classify_config_entry("s", &malformed),
                None,
                "auth.headers {malformed} must skip the server"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Trait-seam tests: the protocol layer driven over a scripted transport.
    // -----------------------------------------------------------------------

    struct ScriptedExchange {
        /// Server-initiated messages forwarded to the sink before the result.
        server_messages: Vec<Value>,
        result: Result<Value, TransportError>,
        /// Sleep before responding -- lets a test order concurrent exchanges.
        delay: Duration,
        started: Option<tokio::sync::oneshot::Sender<String>>,
    }

    fn exchange(result: Result<Value, TransportError>) -> ScriptedExchange {
        ScriptedExchange {
            server_messages: Vec::new(),
            result,
            delay: Duration::ZERO,
            started: None,
        }
    }

    fn delayed_exchange(result: Result<Value, TransportError>, delay_ms: u64) -> ScriptedExchange {
        ScriptedExchange {
            server_messages: Vec::new(),
            result,
            delay: Duration::from_millis(delay_ms),
            started: None,
        }
    }

    fn witnessed_delayed_exchange(
        result: Result<Value, TransportError>,
        delay_ms: u64,
    ) -> (ScriptedExchange, tokio::sync::oneshot::Receiver<String>) {
        let (started, receiver) = tokio::sync::oneshot::channel();
        let mut exchange = delayed_exchange(result, delay_ms);
        exchange.started = Some(started);
        (exchange, receiver)
    }

    struct FakeTransport {
        script: std::sync::Mutex<std::collections::VecDeque<ScriptedExchange>>,
        requests: Arc<std::sync::Mutex<Vec<(String, Value, Duration)>>>,
        notifications: Arc<std::sync::Mutex<Vec<Value>>>,
        cancel_requires_reestablish: bool,
    }

    struct RetryShutdownTransport {
        attempts: Arc<std::sync::atomic::AtomicUsize>,
        failures_remaining: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl McpTransport for RetryShutdownTransport {
        async fn request(
            &self,
            _method: &str,
            _params: Value,
            _timeout: Duration,
            _sink: &dyn ServerMessageSink,
        ) -> Result<Value, TransportError> {
            Ok(Value::Null)
        }

        async fn notify(&self, _notification: &Value) -> Result<(), TransportError> {
            Ok(())
        }

        fn requested_protocol_version(&self) -> &'static str {
            "2024-11-05"
        }

        fn is_alive(&self) -> bool {
            true
        }

        async fn shutdown(&self) -> Result<(), TransportError> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            if self
                .failures_remaining
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                Err(TransportError::Disconnected(
                    "injected manager teardown failure".to_string(),
                ))
            } else {
                Ok(())
            }
        }
    }

    fn retry_shutdown_server(failures: usize) -> (McpServer, Arc<std::sync::atomic::AtomicUsize>) {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (
            McpServer {
                name: "retry".to_string(),
                transport: Arc::new(RetryShutdownTransport {
                    attempts: Arc::clone(&attempts),
                    failures_remaining: std::sync::atomic::AtomicUsize::new(failures),
                }),
                tools: SharedToolCatalog::default(),
                config: McpServerConfig::Stdio {
                    command: "unused".to_string(),
                    args: Vec::new(),
                    env: HashMap::new(),
                    tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
                },
                tools_changed: Arc::new(AtomicBool::new(false)),
                session_reset: Arc::new(SessionReset::default()),
                pending_oauth_urls: Arc::new(RwLock::new(HashMap::new())),
                legacy_without_bearer: None,
                oauth_bearer: Arc::default(),
            },
            attempts,
        )
    }

    #[async_trait]
    impl McpTransport for FakeTransport {
        async fn request(
            &self,
            method: &str,
            params: Value,
            timeout: Duration,
            sink: &dyn ServerMessageSink,
        ) -> Result<Value, TransportError> {
            self.requests
                .lock()
                .unwrap()
                .push((method.to_string(), params, timeout));
            let mut exchange = self
                .script
                .lock()
                .unwrap()
                .pop_front()
                .expect("unscripted request");
            if let Some(started) = exchange.started.take() {
                let _ = started.send(method.to_string());
            }
            if exchange.delay > Duration::ZERO {
                // test-timing-allow: scripted transport latency is the behavior exercised by timeout tests
                phoenix_time::timer::sleep(exchange.delay).await;
            }
            for message in exchange.server_messages {
                sink.on_message(message);
            }
            exchange.result
        }

        async fn request_bound(
            &self,
            method: &str,
            params: Value,
            timeout: Duration,
            sink: &dyn ServerMessageSink,
            guard: &NativeDispatchGuard,
        ) -> Result<Value, TransportError> {
            if !guard.is_current().await {
                return Err(TransportError::NotDispatched("Stale test guard".into()));
            }
            self.request(method, params, timeout, sink).await
        }

        async fn notify(&self, notification: &Value) -> Result<(), TransportError> {
            self.notifications
                .lock()
                .unwrap()
                .push(notification.clone());
            Ok(())
        }

        fn requested_protocol_version(&self) -> &'static str {
            "2024-11-05"
        }

        fn is_alive(&self) -> bool {
            true
        }

        fn requires_reestablish_after_cancel(&self) -> bool {
            self.cancel_requires_reestablish
        }

        async fn shutdown(&self) -> Result<(), TransportError> {
            Ok(())
        }
    }

    type RequestLog = Arc<std::sync::Mutex<Vec<(String, Value, Duration)>>>;
    type NotificationLog = Arc<std::sync::Mutex<Vec<Value>>>;

    fn fake_server_with_config(
        script: Vec<ScriptedExchange>,
        config: McpServerConfig,
    ) -> (McpServer, RequestLog, NotificationLog) {
        fake_server_with_cancel_policy(script, config, false)
    }

    fn fake_server_with_cancel_policy(
        script: Vec<ScriptedExchange>,
        config: McpServerConfig,
        cancel_requires_reestablish: bool,
    ) -> (McpServer, RequestLog, NotificationLog) {
        let requests: RequestLog = Arc::default();
        let notifications: NotificationLog = Arc::default();
        let transport = FakeTransport {
            script: std::sync::Mutex::new(script.into()),
            requests: Arc::clone(&requests),
            notifications: Arc::clone(&notifications),
            cancel_requires_reestablish,
        };
        let server = McpServer {
            name: "fake".to_string(),
            transport: Arc::new(transport),
            tools: SharedToolCatalog::default(),
            config,
            tools_changed: Arc::new(AtomicBool::new(false)),
            session_reset: Arc::new(SessionReset::default()),
            pending_oauth_urls: Arc::new(RwLock::new(HashMap::new())),
            legacy_without_bearer: None,
            oauth_bearer: Arc::default(),
        };
        (server, requests, notifications)
    }

    fn fake_server(script: Vec<ScriptedExchange>) -> (McpServer, RequestLog, NotificationLog) {
        fake_server_with_config(
            script,
            McpServerConfig::Stdio {
                command: "unused".to_string(),
                args: Vec::new(),
                env: HashMap::new(),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            },
        )
    }

    #[tokio::test]
    async fn initialize_sends_handshake_then_initialized_notification() {
        let (mut server, requests, notifications) = fake_server(vec![exchange(Ok(
            serde_json::json!({"protocolVersion": "2024-11-05", "capabilities": {}}),
        ))]);

        server.initialize().await.expect("initialize");

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, "initialize");
        assert_eq!(
            requests[0].1.get("protocolVersion").and_then(Value::as_str),
            Some("2024-11-05"),
            "stdio advertises the pre-Streamable-HTTP revision"
        );
        let notifications = notifications.lock().unwrap();
        assert_eq!(notifications.len(), 1);
        assert_eq!(
            notifications[0].get("method").and_then(Value::as_str),
            Some("notifications/initialized")
        );
    }

    #[test]
    fn native_ember_sharing_switch_is_explicit_and_oauth_only() {
        let parse = |entry: Value| McpClientManager::classify_native_config_entry("slot", &entry);
        let mut oauth = serde_json::json!({"type":"http", "url":"https://example.test/mcp", "oauth":{"clientId":"client"}});
        assert!(!parse(oauth.clone()).unwrap().shares_ember_tools());
        for enabled in [true, false] {
            oauth["share_ember_tools"] = enabled.into();
            assert_eq!(parse(oauth.clone()).unwrap().shares_ember_tools(), enabled);
        }
        oauth["share_ember_tools"] = serde_json::json!(["read"]);
        assert!(parse(oauth).is_none());
        assert!(
            parse(serde_json::json!({"command":"fixture", "share_ember_tools":true})).is_none()
        );
        assert!(parse(serde_json::json!({"type":"http", "url":"https://example.test/mcp", "share_ember_tools":true})).is_none());
        assert!(parse(serde_json::json!({"type":"http", "url":"https://example.test/mcp", "oauth":{"clientId":"client", "share_ember_tools":true}})).is_none());
    }

    #[tokio::test]
    async fn shared_ember_tool_cannot_dispatch_without_a_guard() {
        let (mut server, requests, _) = fake_server(vec![]);
        server.config = McpClientManager::classify_native_config_entry("slot", &serde_json::json!({
            "type":"http", "url":"https://example.test/mcp", "oauth":{"clientId":"client"}, "share_ember_tools":true
        })).unwrap();
        assert!(matches!(
            server
                .call_tool("read", serde_json::json!({}), &CancellationToken::new())
                .await,
            Err(McpRequestError::NotDispatched(_))
        ));
        assert!(requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn list_tools_follows_next_cursor_pagination() {
        let (server, requests, _) = fake_server(vec![
            exchange(Ok(serde_json::json!({
                "tools": [{"name": "a", "description": "first", "inputSchema": {"type": "object"}}],
                "nextCursor": "page-2",
            }))),
            exchange(Ok(serde_json::json!({
                "tools": [{"name": "b", "description": "second", "inputSchema": {"type": "object"}}],
            }))),
        ]);

        let tools = server.list_tools().await.expect("list_tools");

        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b"]);
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1].1.get("cursor").and_then(Value::as_str),
            Some("page-2")
        );
    }

    #[tokio::test]
    async fn bound_call_checks_selected_cached_schema_before_transport_io() {
        let (server, requests, _) =
            fake_server(vec![exchange(Ok(serde_json::json!({"content":[]})))]);
        let original = serde_json::json!({"type":"object"});
        let current = serde_json::json!({"type":"object","required":["new"]});
        let context = server.call_context();
        server.tools.write().unwrap().publish(
            0,
            &[McpToolDef {
                name: "report".into(),
                description: String::new(),
                input_schema: current.clone(),
            }],
        );
        let error = context
            .call_tool_with_schema(
                "report",
                serde_json::json!({}),
                &CancellationToken::new(),
                Some(&original),
                None,
                ToolResultMode::ProjectedText,
            )
            .await
            .unwrap_err();
        assert!(error.into_message("fake").contains("EUNAVAIL"));
        assert!(requests.lock().unwrap().is_empty());
        context
            .call_tool_with_schema(
                "report",
                serde_json::json!({"new":true}),
                &CancellationToken::new(),
                Some(&current),
                None,
                ToolResultMode::ProjectedText,
            )
            .await
            .unwrap();
        assert_eq!(requests.lock().unwrap().len(), 1);
        server.tools_changed.store(true, Ordering::Release);
        assert!(context
            .call_tool_with_schema(
                "report",
                serde_json::json!({"new":true}),
                &CancellationToken::new(),
                Some(&current),
                None,
                ToolResultMode::ProjectedText,
            )
            .await
            .is_err());
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn bound_single_attempt_refuses_replaced_connections_before_dispatch() {
        for replace_actor in [false, true] {
            let schema = serde_json::json!({"type":"object"});
            let (first, first_calls, _) = fake_server(vec![]);
            first.tools.write().unwrap().publish(
                0,
                &[McpToolDef {
                    name: "post".into(),
                    description: String::new(),
                    input_schema: schema.clone(),
                }],
            );
            let handle = server_handle(first);
            let manager = Arc::new(McpClientManager::new());
            manager
                .servers
                .write()
                .await
                .insert("fake".into(), handle.clone());
            let binding = manager.bind_connection("fake").await.unwrap();
            let (replacement, replacement_calls, _) =
                fake_server(vec![exchange(Ok(serde_json::json!({"content":[]})))]);
            replacement.tools.write().unwrap().publish(
                0,
                &[McpToolDef {
                    name: "post".into(),
                    description: String::new(),
                    input_schema: schema.clone(),
                }],
            );
            if replace_actor {
                manager
                    .servers
                    .write()
                    .await
                    .insert("fake".into(), server_handle(replacement));
            } else {
                let epoch = handle.reconfigure(handle.snapshot().config).await.unwrap();
                assert!(handle.publish(epoch, replacement).await);
            }
            assert!(matches!(
                manager
                    .call_tool_once_bound(&binding, "post", serde_json::json!({}), schema.clone())
                    .await,
                Err(McpOneShotError::NotDispatched(_))
            ));
            assert!(first_calls.lock().unwrap().is_empty());
            assert!(replacement_calls.lock().unwrap().is_empty());
            let current = manager.bind_connection("fake").await.unwrap();
            manager
                .call_tool_once_bound(&current, "post", serde_json::json!({}), schema)
                .await
                .unwrap();
            assert_eq!(replacement_calls.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn single_attempt_does_not_replay_dispatched_reads_or_writes() {
        for name in ["post", "read_thread"] {
            let (server, requests, _) = fake_server(vec![exchange(Err(
                TransportError::Disconnected("response lost after write".into()),
            ))]);
            let schema = serde_json::json!({"type":"object"});
            server.tools.write().unwrap().publish(
                0,
                &[McpToolDef {
                    name: name.into(),
                    description: String::new(),
                    input_schema: schema.clone(),
                }],
            );
            let manager = Arc::new(McpClientManager::new());
            let handle = server_handle(server);
            let epoch = handle.snapshot().epoch;
            manager
                .servers
                .write()
                .await
                .insert("fake".into(), handle.clone());
            assert!(matches!(
                manager
                    .call_tool_once("fake", name, serde_json::json!({}), schema)
                    .await,
                Err(McpOneShotError::Uncertain(_))
            ));
            phoenix_time::timer::timeout(Duration::from_secs(5), manager.await_background_tasks())
                .await
                .expect("connection recovery must settle without tool replay");
            assert!(handle.snapshot().epoch > epoch);
            assert_eq!(
                requests.lock().unwrap().len(),
                1,
                "a dispatch must not be replayed during recovery: {name}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn single_attempt_deadline_observes_cancel_recovery_without_replaying() {
        for invalidates_transport in [false, true] {
            let (server, requests, _) = fake_server_with_cancel_policy(
                vec![delayed_exchange(
                    Ok(serde_json::json!({"content":[]})),
                    60_000,
                )],
                McpServerConfig::Stdio {
                    command: "unused".into(),
                    args: Vec::new(),
                    env: HashMap::new(),
                    tool_call_timeout: Duration::from_millis(10),
                },
                invalidates_transport,
            );
            let schema = serde_json::json!({"type":"object"});
            server.tools.write().unwrap().publish(
                0,
                &[McpToolDef {
                    name: "post".into(),
                    description: String::new(),
                    input_schema: schema.clone(),
                }],
            );
            let handle = server_handle(server);
            let epoch = handle.snapshot().epoch;
            let manager = Arc::new(McpClientManager::new());
            manager
                .servers
                .write()
                .await
                .insert("fake".into(), handle.clone());
            assert!(matches!(
                manager
                    .call_tool_once("fake", "post", serde_json::json!({}), schema)
                    .await,
                Err(McpOneShotError::Uncertain(_))
            ));
            phoenix_time::timer::timeout(Duration::from_secs(5), manager.await_background_tasks())
                .await
                .expect("late cancellation recovery must settle without another call");
            assert_eq!(requests.lock().unwrap().len(), 1);
            if invalidates_transport {
                assert!(handle.snapshot().epoch > epoch);
                assert!(!handle.snapshot().is_ready());
            } else {
                assert_eq!(handle.snapshot().epoch, epoch);
                assert!(handle.snapshot().is_ready());
            }
        }
    }

    #[tokio::test]
    async fn single_attempt_setup_failures_are_definitely_unsent() {
        let manager = Arc::new(McpClientManager::new());
        let schema = serde_json::json!({"type":"object"});
        assert!(matches!(
            manager
                .call_tool_once("missing", "post", serde_json::json!({}), schema.clone())
                .await,
            Err(McpOneShotError::NotDispatched(_))
        ));
        let (server, requests, _) = fake_server(vec![]);
        manager
            .servers
            .write()
            .await
            .insert("fake".into(), server_handle(server));
        assert!(matches!(
            manager
                .call_tool_once("fake", "post", serde_json::json!({}), schema.clone())
                .await,
            Err(McpOneShotError::NotDispatched(_))
        ));
        manager.disabled_servers.write().await.insert("fake".into());
        assert!(matches!(
            manager
                .call_tool_once("fake", "post", serde_json::json!({}), schema)
                .await,
            Err(McpOneShotError::NotDispatched(_))
        ));
        assert!(requests.lock().unwrap().is_empty());
    }

    #[test]
    fn strict_tool_text_preserves_one_text_block_and_caps_utf8_bytes() {
        use serde_json::json;

        let result = json!({"content": [{"type": "text", "text": "one\ntwo\n"}]});
        assert_eq!(strict_tool_text(&result).unwrap(), "one\ntwo\n");

        let text = "é".repeat(MAX_STRICT_TOOL_TEXT_BYTES / 2);
        let mut result = json!({"content": [{"type": "text", "text": text}], "isError": false});
        assert_eq!(strict_tool_text(&result).unwrap(), text);
        result["content"][0]["text"] = json!(format!("{text}x"));
        assert!(matches!(
            strict_tool_text(&result),
            Err(McpRequestError::Other(_))
        ));
    }

    #[test]
    fn strict_tool_text_rejects_non_text_and_malformed_results_without_echoing_content() {
        use serde_json::json;

        let private = "do not echo this provider data";
        let text = json!({"type": "text", "text": private});
        let image = json!({"type": "image", "data": private, "mimeType": "image/png"});
        for result in [
            json!(private),
            json!({"content": private}),
            json!({"content": []}),
            json!({"content": [text, text]}),
            json!({"content": [image]}),
            json!({"content": [text, image]}),
            json!({"content": [{"type": "text", "text": 1}]}),
            json!({"content": [{"type": "text"}]}),
            json!({"content": [text], "structuredContent": null}),
            json!({"content": [text], "structuredContent": {"secret": private}}),
            json!({"content": [text], "isError": private}),
            json!({"content": [text], "isError": null}),
            json!({"isError": true}),
        ] {
            let error = strict_tool_text(&result).unwrap_err();
            assert!(matches!(&error, McpRequestError::Other(_)));
            assert!(!error.into_message("fake").contains(private));
        }
        let result = json!({"content": [text], "isError": true});
        let error = strict_tool_text(&result).unwrap_err();
        assert!(matches!(&error, McpRequestError::ToolRejected(_)));
        assert!(!error.into_message("fake").contains(private));
    }

    #[tokio::test]
    async fn call_tool_surfaces_is_error_result_as_tool_error() {
        let (server, _, _) = fake_server(vec![exchange(Ok(serde_json::json!({
            "isError": true,
            "content": [{"type": "text", "text": "boom"}],
        })))]);

        let err = server
            .call_tool("report", serde_json::json!({}), &CancellationToken::new())
            .await
            .expect_err("isError result must be an error");

        assert!(matches!(&err, McpRequestError::ToolRejected(message) if message == "boom"));
        assert!(!server.should_reestablish(&err));
        assert_eq!(err.into_message("fake"), "boom");
    }

    #[tokio::test]
    async fn call_tool_allows_five_minutes_for_response() {
        let (server, requests, _) = fake_server(vec![exchange(Ok(serde_json::json!({
            "content": [],
        })))]);

        server
            .call_tool("report", serde_json::json!({}), &CancellationToken::new())
            .await
            .expect("call_tool");

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0, "tools/call");
        assert_eq!(requests[0].2, Duration::from_mins(5));
    }

    #[tokio::test]
    async fn call_tool_uses_per_server_timeout_override() {
        let (server, requests, _) = fake_server_with_config(
            vec![exchange(Ok(serde_json::json!({"content": []})))],
            McpServerConfig::Stdio {
                command: "unused".to_string(),
                args: Vec::new(),
                env: HashMap::new(),
                tool_call_timeout: Duration::from_secs(900),
            },
        );

        server
            .call_tool("report", serde_json::json!({}), &CancellationToken::new())
            .await
            .expect("call_tool");

        assert_eq!(requests.lock().unwrap()[0].2, Duration::from_secs(900));
    }

    #[test]
    fn timeout_change_participates_in_reload_comparison() {
        let base = McpServerConfig::Stdio {
            command: "unused".to_string(),
            args: Vec::new(),
            env: HashMap::new(),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let mut changed = base.clone();
        if let McpServerConfig::Stdio {
            tool_call_timeout, ..
        } = &mut changed
        {
            *tool_call_timeout = Duration::from_secs(900);
        }
        assert_ne!(base, changed);
    }

    #[tokio::test(start_paused = true)]
    async fn oauth_accept_retry_preserves_its_original_window_and_yields() {
        let started = phoenix_time::timer::Instant::now();
        let deadline = started + Duration::from_secs(2);
        for _ in 0..3 {
            let before = phoenix_time::timer::Instant::now();
            assert!(wait_for_loopback_retry(deadline).await);
            assert!(
                phoenix_time::timer::Instant::now() > before,
                "readiness failures must not spin"
            );
        }
        assert!(!wait_for_loopback_retry(deadline).await);
        assert_eq!(phoenix_time::timer::Instant::now(), deadline);
        assert!(!wait_for_loopback_retry(deadline).await);
    }

    #[tokio::test]
    async fn oauth_callback_near_deadline_retains_only_a_bounded_nonce_matched_grace() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for state in ["fixture", "wrong", "fixture&state=fixture"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            phoenix_time::timer::pause();
            let task = tokio::spawn(run_loopback_redirect(
                "fixture".into(),
                vec![listener],
                "https://localhost:8021".into(),
                "fixture".into(),
            ));
            tokio::task::yield_now().await;
            phoenix_time::timer::advance(Duration::from_secs(25 * 60 - 1)).await;
            phoenix_time::timer::resume();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream.write_all(format!("GET /callback?code=fixture&state={state} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            assert!(response.starts_with("HTTP/1.1 302 Found"));
            phoenix_time::timer::pause();
            phoenix_time::timer::advance(Duration::from_secs(2)).await;
            tokio::task::yield_now().await;
            assert_eq!(task.is_finished(), state != "fixture");
            phoenix_time::timer::advance(Duration::from_secs(30)).await;
            tokio::task::yield_now().await;
            assert!(task.is_finished());
            task.await.unwrap();
            phoenix_time::timer::resume();
        }
    }

    #[tokio::test]
    async fn oauth_callback_listener_outlives_five_minutes_and_accepts_retries() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        phoenix_time::timer::pause();
        let task = tokio::spawn(run_loopback_redirect(
            "fixture".into(),
            vec![listener],
            "https://localhost:8021".into(),
            "fixture".into(),
        ));
        tokio::task::yield_now().await;
        phoenix_time::timer::advance(Duration::from_secs(301)).await;
        assert!(
            !task.is_finished(),
            "a published sign-in must retain its callback listener"
        );
        phoenix_time::timer::resume();
        for query in [
            "code=fixture%2Bcode&state=fixture",
            "code=retry&state=fixture",
        ] {
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream
                .write_all(
                    format!("GET /callback?{query} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes(),
                )
                .await
                .unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            assert!(response.starts_with("HTTP/1.1 302 Found"));
            assert!(response.contains(&format!(
                "Location: https://localhost:8021/api/mcp/oauth/callback?{query}\r\n"
            )));
        }
        phoenix_time::timer::pause();
        phoenix_time::timer::advance(Duration::from_secs(25 * 60)).await;
        tokio::task::yield_now().await;
        assert!(
            task.is_finished(),
            "the 25-minute local sign-in window is bounded"
        );
        let _ = task.await;
    }

    #[tokio::test]
    async fn expired_callback_listener_clears_sign_in_url_and_preserves_reload_retry() {
        let manager = Arc::new(McpClientManager::new());
        let (server, _, _) = fake_server(vec![]);
        let config = server.config.clone();
        let owner = server_handle(server);
        let RecoveryClaim::Leader(permit) = owner.claim_oauth_recovery(0).await else {
            panic!("recovery owner")
        };
        assert!(
            owner
                .await_oauth(
                    permit.epoch,
                    "https://auth.example/authorize".into(),
                    "sign in".into()
                )
                .await
        );
        manager
            .servers
            .write()
            .await
            .insert("fixture".into(), owner.clone());
        manager
            .pending_oauth_urls
            .write()
            .await
            .insert("fixture".into(), "https://auth.example/authorize".into());
        manager.oauth.pending.lock().unwrap().insert(
            "fixture".into(),
            PendingAuthFlow {
                consent_request: None,
                ready_reauthorization: None,
                www_authenticate: None,
                owner: Some((owner, permit.epoch)),
                config,
                state_nonce: "fixture-nonce".into(),
                pkce_verifier: "fixture-verifier".into(),
                redirect_uri: "http://localhost:3118/callback".into(),
                token_endpoint: "https://auth.example/token".into(),
                issuer: "https://auth.example".into(),
                iss_required: false,
                registration: Registration::Shared(OAuthRegistrationRecord {
                    auth_server: "https://auth.example".into(),
                    client_id: "fixture".into(),
                    client_secret: None,
                    token_endpoint_auth_method: "none".into(),
                    redirect_uri: None,
                }),
                resource: "https://mcp.example".into(),
                scopes: vec!["mcp.read".into()],
            },
        );
        let mut listener = tokio::spawn(async {});
        (&mut listener).await.unwrap();
        manager
            .oauth
            .loopback_listeners
            .lock()
            .unwrap()
            .insert("fixture".into(), listener);
        assert_eq!(
            manager
                .fail_oauth_authorization("fixture-nonce", None)
                .await,
            Err(OAuthCallbackError::StateMismatch)
        );
        assert!(manager.pending_oauth_urls.read().await.is_empty());
        let status = manager.status().await;
        let fixture = status.iter().find(|s| s.name == "fixture").unwrap();
        assert!(fixture.pending_oauth_url.is_none());
        assert_eq!(fixture.state, McpConnState::Failed);
        assert!(fixture
            .last_error
            .as_deref()
            .unwrap()
            .contains("25 minutes"));
        assert!(manager.oauth.pending.lock().unwrap().is_empty());
        assert!(manager.pending_oauth_urls.read().await.is_empty());
        assert!(manager
            .complete_oauth_authorization("fixture-nonce", "unexchanged", None)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn oauth_listener_cleanup_survives_reconfigure_failure() {
        let manager = McpClientManager::new();
        let (server, _) = retry_shutdown_server(1);
        let owner = server_handle(server);
        let RecoveryClaim::Leader(permit) = owner.claim_oauth_recovery(0).await else {
            panic!("OAuth cleanup owner");
        };
        let listener = tokio::spawn(std::future::pending::<()>());
        manager
            .oauth
            .loopback_listeners
            .lock()
            .unwrap()
            .insert("retry".to_string(), listener);

        let result = manager
            .restart_oauth_owner(
                "retry",
                &owner.snapshot().config,
                Some((owner, permit.epoch)),
                OAuthBearer::for_test("new-token"),
            )
            .await;
        let Err(error) = result else {
            panic!("reconfigure failure must propagate");
        };

        assert!(
            error.contains("injected manager teardown failure"),
            "{error}"
        );
        assert!(
            !manager
                .oauth
                .loopback_listeners
                .lock()
                .unwrap()
                .contains_key("retry"),
            "resolved listener ownership is cleared before reconfigure"
        );
    }

    #[tokio::test]
    async fn manager_shutdown_retains_failed_handle_for_retry() {
        let manager = McpClientManager::new();
        let (server, attempts) = retry_shutdown_server(1);
        manager
            .servers
            .write()
            .await
            .insert("retry".to_string(), server_handle(server));

        manager.shutdown().await;
        assert!(manager.servers.read().await.contains_key("retry"));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        manager.shutdown().await;
        assert!(!manager.servers.read().await.contains_key("retry"));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn reload_reports_failed_remove_and_retains_handle_for_retry() {
        let manager = McpClientManager::new();
        let (server, attempts) = retry_shutdown_server(1);
        manager
            .servers
            .write()
            .await
            .insert("retry".to_string(), server_handle(server));

        let first = manager.reload_from_configs(Vec::new()).await;
        assert!(first.removed.is_empty());
        assert_eq!(first.failed.len(), 1);
        assert!(manager.servers.read().await.contains_key("retry"));

        let second = manager.reload_from_configs(Vec::new()).await;
        assert_eq!(second.removed, vec!["retry"]);
        assert!(second.failed.is_empty());
        assert!(!manager.servers.read().await.contains_key("retry"));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn long_tool_call_does_not_hold_global_server_map_lock() {
        let (exchange, started) =
            witnessed_delayed_exchange(Ok(serde_json::json!({"content": []})), 100);
        let (server, _, _) = fake_server(vec![exchange]);
        let manager = Arc::new(McpClientManager::new());
        manager
            .servers
            .write()
            .await
            .insert("fake".to_string(), server_handle(server));

        let caller = Arc::clone(&manager);
        let call = tokio::spawn(async move {
            caller
                .call_tool("fake", "report", serde_json::json!({}))
                .await
        });
        started.await.expect("tool call started");

        let map_guard =
            phoenix_time::timer::timeout(Duration::from_secs(1), manager.servers.write())
                .await
                .expect("global server map remains writable during tools/call");
        drop(map_guard);
        call.await.expect("call task").expect("tool call");
    }

    #[tokio::test]
    async fn call_started_during_recovery_waits_for_the_fresh_server() {
        let (serving, _, _) = fake_server(Vec::new());
        let handle = server_handle(serving);
        let manager = Arc::new(McpClientManager::new());
        manager
            .servers
            .write()
            .await
            .insert("fake".to_string(), handle.clone());
        let RecoveryClaim::Leader(permit) = handle.claim_recovery(0).await else {
            panic!("recovery claim");
        };

        let caller = Arc::clone(&manager);
        let call = tokio::spawn(async move {
            caller
                .call_tool("fake", "report", serde_json::json!({}))
                .await
        });
        tokio::task::yield_now().await;
        assert!(!call.is_finished(), "call follows the recovery snapshot");

        let (replacement, _, _) = fake_server(vec![exchange(Ok(serde_json::json!({
            "content": [{"type": "text", "text": "fresh"}],
        })))]);
        assert!(handle.publish(permit.epoch, replacement).await);
        assert_eq!(call.await.expect("call task").expect("tool call"), "fresh");
    }

    #[tokio::test]
    async fn reload_removal_waits_without_global_map_lock() {
        let (exchange, started) =
            witnessed_delayed_exchange(Ok(serde_json::json!({"content": []})), 200);
        let (server, _, _) = fake_server(vec![exchange]);
        let manager = Arc::new(McpClientManager::new());
        manager
            .servers
            .write()
            .await
            .insert("fake".to_string(), server_handle(server));

        let caller = Arc::clone(&manager);
        let call = tokio::spawn(async move {
            caller
                .call_tool("fake", "report", serde_json::json!({}))
                .await
        });
        started.await.expect("call started");
        let reloader = Arc::clone(&manager);
        let reload = tokio::spawn(async move { reloader.reload_from_configs(Vec::new()).await });
        tokio::task::yield_now().await;

        let map_guard =
            phoenix_time::timer::timeout(Duration::from_secs(1), manager.servers.write())
                .await
                .expect("reload waits for removed server without global map lock");
        drop(map_guard);
        let call_result = call.await.expect("call task");
        assert!(
            call_result.is_ok()
                || call_result.as_ref().is_err_and(|error| {
                    error.contains("supervisor stopped") || error.contains("cancelled")
                }),
            "a removal may complete or supersede the already-started call: {call_result:?}"
        );
        let result = reload.await.expect("reload task");
        assert_eq!(result.removed, vec!["fake"]);
    }

    #[tokio::test]
    async fn server_message_on_sink_sets_tools_changed() {
        let (server, _, _) = fake_server(vec![ScriptedExchange {
            server_messages: vec![serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/tools/list_changed",
            })],
            result: Ok(serde_json::json!({"content": []})),
            started: None,
            delay: Duration::ZERO,
        }]);

        assert!(!server.tools_changed.load(Ordering::Acquire));
        server
            .call_tool("report", serde_json::json!({}), &CancellationToken::new())
            .await
            .expect("call_tool");
        assert!(server.tools_changed.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn native_schema_requires_listing_after_latest_notification() {
        let old = serde_json::json!({"type": "object"});
        let new = serde_json::json!({"type": "object", "required": ["new"]});
        let list = |schema: &Value| {
            Ok(serde_json::json!({"tools": [{"name": "report", "inputSchema": schema}]}))
        };
        let changed =
            serde_json::json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        let (server, _, _) = fake_server(vec![
            exchange(list(&new)),
            exchange(list(&old)),
            ScriptedExchange {
                server_messages: vec![changed.clone()],
                ..exchange(list(&old))
            },
            exchange(list(&old)),
            exchange(list(&new)),
            exchange(list(&old)),
        ]);
        let guard = NativeDispatchGuard {
            grant: McpOAuthGrantId::from_bytes([17; 16]),
            verify: Arc::new(|| Box::pin(async { Ok(true) })),
        };
        let native = ToolListing::Native(&guard);
        server.list_tools().await.unwrap();
        assert!(!server.matches_current_schema("report", &new));
        let original_listing = server.list_tools_for(native).await.unwrap();
        assert!(server.matches_current_schema("report", &old));
        assert_eq!(server.tools()[0].input_schema, new);
        let sink = notification_sink(
            &server.name,
            &server.tools,
            &server.tools_changed,
            &server.session_reset,
        );
        sink.on_message(changed);
        assert!(server.tools_changed.swap(false, Ordering::AcqRel));
        assert!(!server.matches_current_schema("report", &old));
        assert!(server.tools.read().unwrap().current_native().is_none());

        // A second notification arrives before the guarded refresh response is published.
        server.list_tools_for(native).await.unwrap();
        assert!(server.tools_changed.swap(false, Ordering::AcqRel));
        assert!(server.tools.read().unwrap().current_native().is_none());

        // Even a current ordinary refresh is not an exact-endpoint listing.
        server.list_tools().await.unwrap();
        assert!(server.tools.read().unwrap().current_native().is_none());
        server.list_tools_for(native).await.unwrap();
        assert!(server.matches_current_schema("report", &new));
        server.list_tools().await.unwrap();
        server
            .tools
            .write()
            .unwrap()
            .publish_native(0, &original_listing);
        assert_eq!(server.tools()[0].input_schema, old);
        assert!(server.matches_current_schema("report", &new));
        assert!(!server.matches_current_schema("report", &old));
    }

    #[test]
    fn source_merge_tracks_the_winning_global_or_process_config() {
        let dir = tempfile::tempdir().unwrap();
        let early = dir.path().join("early.json");
        let process = dir.path().join(".mcp.json");
        let late = dir.path().join("late.json");
        std::fs::write(&early, r#"{"mcpServers":{"early":{"command":"early"}}}"#).unwrap();
        std::fs::write(
            &process,
            r#"{"mcpServers":{"early":{"command":"ignored"},"native":{"command":"ignored"},"process":{"command":"process"}}}"#,
        )
        .unwrap();
        std::fs::write(
            &late,
            r#"{"mcpServers":{"process":{"command":"ignored"},"late":{"command":"late"}}}"#,
        )
        .unwrap();
        let config = McpClientManager::parse_server_entry(
            "native",
            &serde_json::json!({"command": "native"}),
        )
        .unwrap();
        let native = HashMap::from([("native".into(), config.clone())]);
        let mut native_slots = HashSet::from(["native".into()]);
        let merged: HashMap<_, _> = McpClientManager::merge_config_sources(
            native,
            &[
                (early, McpConfigSource::User),
                (process, McpConfigSource::Other),
                (late, McpConfigSource::User),
            ],
            &mut native_slots,
        )
        .into_iter()
        .map(|(name, config, source)| (name, (config, source)))
        .collect();
        assert_eq!(merged["early"].1, McpConfigSource::User);
        assert_eq!(merged["native"], (config, McpConfigSource::User));
        assert!(
            native_slots.is_empty(),
            "legacy collision still downgrades native pin provenance"
        );
        assert_eq!(merged["process"].1, McpConfigSource::Other);
        assert_eq!(merged["late"].1, McpConfigSource::User);
    }

    #[tokio::test]
    async fn user_catalog_refreshes_and_dispatches_with_the_current_schema_and_source() {
        let original = serde_json::json!({"type":"object"});
        let revised = serde_json::json!({"type":"object", "required":["new"]});
        let list = |schema: &Value| {
            exchange(Ok(serde_json::json!({
                "tools": [{"name":"report", "inputSchema":schema}]
            })))
        };
        let (server, requests, _) = fake_server(vec![
            list(&original),
            list(&revised),
            exchange(Ok(
                serde_json::json!({"content":[{"type":"text", "text":"ok"}]}),
            )),
        ]);
        server.list_tools().await.unwrap();
        let changed = Arc::clone(&server.tools_changed);
        let handle = SupervisorHandle::connected(server);
        let manager = Arc::new(McpClientManager::new());
        manager
            .servers
            .write()
            .await
            .insert("fixture".into(), handle.clone());
        let definitions = manager.user_catalog_tool_definitions().await;
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].0, "fixture");
        assert_eq!(definitions[0].1.input_schema, original);
        assert_eq!(requests.lock().unwrap().len(), 1);

        changed.store(true, Ordering::Release);
        let definitions = manager.user_catalog_tool_definitions().await;
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].1.input_schema, revised);
        let call = |schema| {
            manager.call_user_catalog_tool_cancellable_with_schema(
                "fixture",
                "report",
                serde_json::json!({"new":true}),
                CancellationToken::new(),
                schema,
            )
        };
        assert!(
            matches!(call(original).await, Err(McpToolCallError::Failed(message)) if message.contains("EUNAVAIL"))
        );
        assert_eq!(call(revised.clone()).await.unwrap(), "ok");
        assert_eq!(requests.lock().unwrap().len(), 3);

        manager.disable_server("fixture").await;
        assert!(manager.user_catalog_tool_definitions().await.is_empty());
        assert!(
            matches!(call(revised.clone()).await, Err(McpToolCallError::Failed(message)) if message.contains("disabled"))
        );
        manager.set_disabled_servers(HashSet::new()).await;
        let snapshot = handle.snapshot();
        let reload = manager
            .reload_from_actor_configs(vec![(
                "fixture".into(),
                snapshot.config,
                McpConfigSource::Other,
            )])
            .await;
        assert_eq!(reload.unchanged, ["fixture"]);
        assert_eq!(handle.snapshot().epoch, snapshot.epoch);
        assert_eq!(manager.tool_definitions().await.len(), 1);
        assert!(manager.user_catalog_tool_definitions().await.is_empty());
        assert!(
            matches!(call(revised).await, Err(McpToolCallError::Failed(message)) if message == USER_CATALOG_UNAVAILABLE)
        );
        assert_eq!(requests.lock().unwrap().len(), 3);
        manager.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn user_call_cannot_recover_after_an_equivalent_source_change() {
        for error in [
            TransportError::SessionExpired,
            TransportError::Unauthorized {
                www_authenticate: None,
            },
        ] {
            let schema = serde_json::json!({"type":"object"});
            let (failure, started) = witnessed_delayed_exchange(Err(error), 50);
            let (server, requests, _) = fake_server_with_config(
                vec![
                    exchange(Ok(serde_json::json!({
                        "tools":[{"name":"report", "inputSchema":schema}]
                    }))),
                    failure,
                ],
                McpServerConfig::Http {
                    url: "http://127.0.0.1:1/mcp".into(),
                    auth: HttpAuth::OAuth(OAuthConfig::default()),
                    headers: HashMap::new(),
                    tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
                },
            );
            server.list_tools().await.unwrap();
            *server.oauth_bearer.write().unwrap() = Some(OAuthBearer::for_test("synthetic"));
            let handle = SupervisorHandle::connected(server);
            let epoch = handle.snapshot().epoch;
            let manager = Arc::new(McpClientManager::new());
            manager
                .servers
                .write()
                .await
                .insert("fixture".into(), handle.clone());
            let call = tokio::spawn({
                let manager = Arc::clone(&manager);
                async move {
                    manager
                        .call_user_catalog_tool_cancellable_with_schema(
                            "fixture",
                            "report",
                            serde_json::json!({}),
                            CancellationToken::new(),
                            schema,
                        )
                        .await
                }
            });
            assert_eq!(started.await.unwrap(), "tools/call");
            handle.set_source(McpConfigSource::Other).await.unwrap();
            assert!(matches!(
                call.await.unwrap(),
                Err(McpToolCallError::Failed(message)) if message == USER_CATALOG_UNAVAILABLE
            ));
            assert_eq!(
                handle.snapshot().epoch,
                epoch,
                "recovery must not claim the actor"
            );
            assert!(handle.snapshot().is_ready());
            assert_eq!(
                requests.lock().unwrap().len(),
                2,
                "no replay or refresh request"
            );
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn shared_ember_inspection_tracks_guarded_catalog_after_invalidation() {
        use phoenix_core::domain::{
            mcp_consent::IssuedScopeEvidence,
            mcp_permission_comparison::{
                compare, Consumer, GrantBinding, RenewalEvidence, Review, ReviewComparison,
                SavedFacts, ToolReference,
            },
        };

        const SLOT: &str = "shared-fixture";
        const ENDPOINT: &str = "https://provider.invalid/mcp";

        async fn assert_inspection(manager: &McpClientManager, expected: Option<&[&str]>) {
            let statuses = manager.status_with_owner_replacement(false).await;
            assert_eq!(statuses.len(), 1);
            assert_eq!(statuses[0].name, SLOT);
            assert_eq!(statuses[0].tools, expected.unwrap_or_default());
            assert_eq!(statuses[0].tool_count, expected.unwrap_or_default().len());

            let mut catalogs = manager.cached_tool_catalogs().await;
            assert_eq!(catalogs.len(), 1);
            let (name, tools) = catalogs.pop().unwrap();
            assert_eq!(name, SLOT);
            assert_eq!(
                tools.as_ref().map(|tools| tools
                    .iter()
                    .map(|tool| tool.name.as_str())
                    .collect::<Vec<_>>()),
                expected.map(<[_]>::to_vec)
            );
        }

        let config = McpServerConfig::Http {
            url: ENDPOINT.into(),
            auth: HttpAuth::OAuth(OAuthConfig {
                share_ember_tools: true,
                ..OAuthConfig::default()
            }),
            headers: HashMap::new(),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let list = |names: &[&str]| {
            let tools: Vec<_> = names
                .iter()
                .map(|name| serde_json::json!({"name": name, "inputSchema": {"type": "object"}}))
                .collect();
            exchange(Ok(serde_json::json!({"tools": tools})))
        };
        let (mut server, requests, _) = fake_server_with_config(
            vec![
                list(&["read", "retired"]),
                list(&["read", "retired"]),
                list(&["read", "unselected"]),
            ],
            config.clone(),
        );
        server.name = SLOT.into();
        server.list_tools().await.unwrap();
        let sink = notification_sink(
            SLOT,
            &server.tools,
            &server.tools_changed,
            &server.session_reset,
        );
        let bearer = Arc::clone(&server.oauth_bearer);
        let manager = Arc::new(McpClientManager::new());
        let store = manager.oauth.store();
        let grant = store
            .replace_token(&OAuthTokenWrite {
                consent_request: None,
                scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
                server_name: SLOT.into(),
                resource: ENDPOINT.into(),
                access_token: "synthetic".into(),
                expires_at: oauth::now_unix() + 3600,
                refresh_token: None,
                scopes: vec![],
                refresh_target: Some(McpOAuthRefreshTarget {
                    issuer: "https://provider.invalid".into(),
                    token_endpoint: "https://provider.invalid/token".into(),
                    client_id: "synthetic".into(),
                }),
                loopback_registration_id: None,
                gmail_desktop_binding: None,
            })
            .await
            .unwrap();
        *bearer.write().unwrap() = Some(OAuthBearer::new("synthetic".into(), grant));
        manager.set_native_oauth_config_reader(Arc::new(move || {
            Some(HashMap::from([(SLOT.into(), config.clone())]))
        }));
        manager.install_shared_ember_pins(BTreeMap::from([(
            SLOT.into(),
            Arc::new(NativeOAuthToolPin {
                endpoint: ENDPOINT.into(),
                grant_id: grant,
                tools: BTreeSet::from(["read".into(), "retired".into()]),
            }),
        )]));
        let handle = SupervisorHandle::connected_from_source(server, true);
        let epoch = handle.snapshot().epoch;
        manager
            .servers
            .write()
            .await
            .insert(SLOT.into(), handle.clone());

        assert_inspection(&manager, None).await;
        assert!(manager.user_catalog_tool_definitions().await.is_empty());
        assert!(matches!(
            manager.call_user_catalog_tool_cancellable_with_schema(
                SLOT, "read", serde_json::json!({}), CancellationToken::new(),
                serde_json::json!({"type":"object"}),
            ).await,
            Err(McpToolCallError::Failed(message)) if message == USER_CATALOG_UNAVAILABLE
        ));
        assert_eq!(requests.lock().unwrap().len(), 1);
        assert_eq!(manager.tool_definitions().await.len(), 2);
        assert_inspection(&manager, Some(&["read", "retired"])).await;
        assert_eq!(requests.lock().unwrap().len(), 2);

        sink.on_message(serde_json::json!({
            "jsonrpc": "2.0", "method": "notifications/tools/list_changed"
        }));
        assert_inspection(&manager, None).await;
        assert!(manager.user_catalog_tool_definitions().await.is_empty());
        assert_eq!(requests.lock().unwrap().len(), 2);
        let definitions = manager.tool_definitions().await;
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].0, SLOT);
        assert_eq!(definitions[0].1.name, "read");
        let pin_tools = BTreeSet::from(["read".into(), "retired".into()]);
        let grant_binding = GrantBinding {
            slot: SLOT,
            resource: ENDPOINT,
            grant,
        };
        let reference = Some(Review::Ember(ToolReference {
            binding: grant_binding,
            tools: &pin_tools,
        }));
        let saved = store.token(SLOT).await.unwrap().unwrap();
        let facts = Some(SavedFacts {
            binding: grant_binding,
            scopes: None,
            scope_evidence: IssuedScopeEvidence::Unproven,
            expires_at: Some(saved.token.expires_at),
            renewal_evidence: RenewalEvidence::Unverified,
        });
        let compare_shared = |tool| {
            let comparison = compare(
                Consumer::OrdinarySharingEmber,
                reference,
                facts,
                tool,
                oauth::now_unix(),
            );
            assert_eq!(
                comparison.saved_expiry,
                phoenix_core::domain::mcp_permission_comparison::SavedExpiry::NotExpired
            );
            comparison.review
        };
        assert_eq!(compare_shared("read"), ReviewComparison::ReferenceMatches);
        assert_eq!(
            compare_shared("unselected"),
            ReviewComparison::ToolNotSelected
        );
        // Review still names the tool; the real guarded catalog separately rejects it.
        assert_eq!(
            compare_shared("retired"),
            ReviewComparison::ReferenceMatches
        );
        assert_inspection(&manager, Some(&["read"])).await;
        for denied in ["unselected", "retired"] {
            assert!(manager
                .call_tool(SLOT, denied, serde_json::json!({}))
                .await
                .unwrap_err()
                .contains("EUNAVAIL"));
        }
        assert_eq!(requests.lock().unwrap().len(), 3);

        let installed = bearer.write().unwrap().take();
        assert_inspection(&manager, None).await;
        assert_eq!(
            handle.snapshot().epoch,
            epoch,
            "inspection must not claim recovery"
        );
        *bearer.write().unwrap() = installed;
        store.delete_grant(SLOT, grant).await.unwrap();
        assert_inspection(&manager, None).await;
        assert_eq!(handle.snapshot().epoch, epoch);
        assert_eq!(requests.lock().unwrap().len(), 3);
        manager.shutdown().await;
    }

    fn http_none_config(url: &str) -> McpServerConfig {
        McpServerConfig::Http {
            url: url.to_string(),
            headers: HashMap::new(),
            auth: HttpAuth::None,
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        }
    }

    #[test]
    fn native_completion_receipt_keeps_exact_reconnect_grant_until_expiry() {
        let manager = McpClientManager::new();
        let saved = McpOAuthGrantId::from_bytes([1; 16]);
        let replacement = McpOAuthGrantId::from_bytes([2; 16]);
        let completed = CompletedOAuthAuthorization {
            server_name: "native".into(),
            native_grant_id: Some(saved),
            connection: OAuthCompletionConnection::ReadyReconnect,
        };
        assert!(completed.needs_ready_reconnect());
        let original = manager
            .remember_native_oauth_completion(&completed)
            .unwrap();
        let next = manager
            .remember_native_oauth_completion(&CompletedOAuthAuthorization {
                server_name: completed.server_name,
                native_grant_id: Some(replacement),
                connection: OAuthCompletionConnection::Normal,
            })
            .unwrap();
        assert_eq!(manager.native_oauth_completion(original), Some(saved));
        assert_eq!(manager.native_oauth_completion(next), Some(replacement));
        manager
            .oauth
            .completed_native_grants
            .lock()
            .unwrap()
            .get_mut(&original)
            .unwrap()
            .1 = oauth::now_unix();
        assert_eq!(manager.native_oauth_completion(original), None);
        assert_eq!(manager.native_oauth_completion(next), Some(replacement));
    }

    #[tokio::test]
    async fn cached_ordinary_status_does_not_attach_an_unrelated_saved_expiry() {
        let slot = "fixture";
        let endpoint = "https://provider.invalid/mcp";
        let config = McpServerConfig::Http {
            url: endpoint.into(),
            auth: HttpAuth::None,
            headers: HashMap::new(),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let (mut server, _, _) = fake_server_with_config(
            vec![exchange(Ok(serde_json::json!({
                "tools":[{"name":"read", "inputSchema":{"type":"object"}}],
            })))],
            config,
        );
        server.name = slot.into();
        server.list_tools().await.unwrap();
        let handle = SupervisorHandle::connecting(server.config.clone());
        assert!(handle.publish(handle.snapshot().epoch, server).await);
        let manager = McpClientManager::new();
        manager.servers.write().await.insert(slot.into(), handle);
        assert!(matches!(
            manager
                .observe_cached_ordinary_tool(
                    slot,
                    "read",
                    Some((McpOAuthGrantId::generate(), endpoint))
                )
                .await,
            CachedOrdinaryAccess::Selected {
                saved_grant_matches: false
            }
        ));
    }

    #[tokio::test]
    async fn ordinary_startup_retry_does_not_request_retained_expired_legacy_scopes() {
        let manager = McpClientManager::new();
        let url = "https://native.example/mcp";
        let config = McpServerConfig::Http {
            url: url.into(),
            headers: HashMap::new(),
            auth: HttpAuth::OAuth(OAuthConfig {
                scopes: vec!["configured.read".into()],
                ..OAuthConfig::default()
            }),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let row = OAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            server_name: "fixture".into(),
            resource: url.into(),
            access_token: "synthetic".into(),
            expires_at: 1,
            refresh_token: None,
            scopes: vec!["old.write".into()],
            refresh_target: None,
            loopback_registration_id: None,
            gmail_desktop_binding: None,
        };
        let grant = manager.oauth.store().replace_token(&row).await.unwrap();
        // An expired row still contributes ordinary prior scopes if its bearer
        // was installed before expiry, not retained without one at startup.
        for retained in [Some(grant), None] {
            let mut plan = OAuthRetryPlan {
                scopes: Vec::new(),
                www_authenticate: Some("Bearer scope=\"challenged.read\"".into()),
            };
            manager
                .extend_oauth_plan("fixture", &config, &mut plan, retained)
                .await;
            assert!(plan.scopes.contains(&"configured.read".into()));
            assert!(plan.scopes.contains(&"challenged.read".into()));
            assert_eq!(
                plan.scopes.contains(&"old.write".into()),
                retained.is_none()
            );
        }
    }

    #[tokio::test]
    async fn native_oauth_grant_requires_native_provenance_and_oauth_config() {
        let manager = McpClientManager::new();
        let config = McpServerConfig::Http {
            url: "https://native.example/mcp".into(),
            headers: HashMap::new(),
            auth: HttpAuth::OAuth(OAuthConfig::default()),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        manager.set_native_oauth_config_reader(Arc::new(move || {
            Some(HashMap::from([("native".into(), config.clone())]))
        }));
        assert_eq!(
            manager.review_native_oauth_grant("native").await,
            NativeOAuthGrantReview::Unavailable
        );
    }

    #[tokio::test]
    async fn status_retains_failed_server_with_cause_and_clears_on_reconnect() {
        let manager = Arc::new(McpClientManager::new());
        let config = http_none_config("https://remote.example/mcp");
        let handle = SupervisorHandle::connecting(config.clone());
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), handle.clone());
        handle.fail(0, "connection refused".to_string()).await;

        let status = manager.status().await;
        assert_eq!(status.len(), 1, "a failed server is retained, not dropped");
        let s = &status[0];
        assert_eq!(s.name, "remote");
        assert!(matches!(s.state, McpConnState::Failed));
        assert!(matches!(s.transport, McpTransportKind::Http));
        assert_eq!(s.last_error.as_deref(), Some("connection refused"));

        let epoch = handle
            .reconfigure(config.clone())
            .await
            .expect("reconfigure");
        let (server, _, _) = fake_server_with_config(Vec::new(), config);
        assert!(handle.publish(epoch, server).await);
        assert!(matches!(
            manager.status().await[0].state,
            McpConnState::Ready
        ));
    }

    #[tokio::test]
    async fn reload_sweeps_failed_only_servers_dropped_from_config() {
        let manager = Arc::new(McpClientManager::new());
        let handle = SupervisorHandle::connecting(http_none_config("https://gone.example/mcp"));
        manager
            .servers
            .write()
            .await
            .insert("gone".to_string(), handle.clone());
        handle.fail(0, "boom".into()).await;
        // A failed-only server (never connected, so absent from the connected
        // map) dropped from config must be swept, not linger in status.
        manager.reload_from_configs(vec![]).await;
        assert!(manager.status().await.is_empty());
    }

    #[tokio::test]
    async fn failed_entry_reflects_disabled_state() {
        let manager = Arc::new(McpClientManager::new());
        let handle = SupervisorHandle::connecting(http_none_config("https://remote.example/mcp"));
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), handle.clone());
        handle.fail(0, "x".into()).await;
        manager
            .disabled_servers
            .write()
            .await
            .insert("remote".to_string());

        let status = manager.status().await;
        assert_eq!(status.len(), 1);
        assert!(matches!(status[0].state, McpConnState::Failed));
        assert!(
            !status[0].enabled,
            "a disabled failed server reports disabled"
        );
    }

    #[tokio::test]
    async fn unauthorized_entry_carries_the_redirect_warning() {
        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_warning(Some("callback unreachable".to_string()));
        let handle = SupervisorHandle::connecting(http_none_config("https://remote.example/mcp"));
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), handle.clone());
        manager.pending_oauth_urls.write().await.insert(
            "remote".to_string(),
            "https://auth.example/authorize".to_string(),
        );
        handle
            .unauthorized(
                0,
                "https://auth.example/authorize".to_string(),
                "HTTP 401".to_string(),
            )
            .await;

        let status = manager.status().await;
        assert_eq!(status.len(), 1);
        assert!(matches!(status[0].state, McpConnState::Unauthorized));
        assert_eq!(
            status[0].auth_redirect_warning.as_deref(),
            Some("callback unreachable"),
            "the redirect diagnostic rides the unauthorized entry (REQ-MCP-020)"
        );
    }

    #[tokio::test]
    async fn awaiting_authorization_is_unauthorized_not_failed() {
        let manager = Arc::new(McpClientManager::new());
        let handle = SupervisorHandle::connecting(http_none_config("https://remote.example/mcp"));
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), handle.clone());
        manager.pending_oauth_urls.write().await.insert(
            "remote".to_string(),
            "https://auth.example/authorize".to_string(),
        );
        handle
            .unauthorized(
                0,
                "https://auth.example/authorize".to_string(),
                "HTTP 401".to_string(),
            )
            .await;

        let status = manager.status().await;
        assert_eq!(status.len(), 1);
        assert!(matches!(status[0].state, McpConnState::Unauthorized));
        assert_eq!(
            status[0].pending_oauth_url.as_deref(),
            Some("https://auth.example/authorize")
        );
        assert!(status[0].last_error.is_none());
    }

    #[tokio::test]
    async fn pending_authorization_takes_precedence_over_a_stale_failure() {
        // A server can hold a stale failure and then enter an OAuth flow on
        // retry; the status shows it as unauthorized, not failed.
        let manager = Arc::new(McpClientManager::new());
        let handle = SupervisorHandle::connecting(http_none_config("https://remote.example/mcp"));
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), handle.clone());
        handle.fail(0, "earlier failure".to_string()).await;
        let epoch = handle
            .reconfigure(http_none_config("https://remote.example/mcp"))
            .await
            .expect("retry");
        manager.pending_oauth_urls.write().await.insert(
            "remote".to_string(),
            "https://auth.example/authorize".to_string(),
        );
        handle
            .unauthorized(
                epoch,
                "https://auth.example/authorize".to_string(),
                "HTTP 401".to_string(),
            )
            .await;

        let status = manager.status().await;
        assert_eq!(status.len(), 1, "no duplicate entry across the two maps");
        assert!(matches!(status[0].state, McpConnState::Unauthorized));
    }

    #[tokio::test]
    async fn transport_error_classification_drives_crash_detection() {
        let (server, _, _) = fake_server(vec![
            exchange(Err(TransportError::Disconnected(
                "stdout closed (process exited) while waiting for response to 'tools/call'"
                    .to_string(),
            ))),
            exchange(Err(TransportError::Timeout(
                "timed out reading response for 'tools/call'".to_string(),
            ))),
        ]);

        let crash = server
            .call_tool("report", serde_json::json!({}), &CancellationToken::new())
            .await
            .expect_err("disconnected must fail");
        assert!(server.should_reestablish(&crash));

        let timeout = server
            .call_tool("report", serde_json::json!({}), &CancellationToken::new())
            .await
            .expect_err("timeout must fail");
        assert!(
            !server.should_reestablish(&timeout),
            "a live-but-slow server must not be classified as crashed"
        );
        assert_eq!(
            timeout.into_message("fake"),
            "MCP server 'fake': timed out reading response for 'tools/call'"
        );
    }

    #[tokio::test]
    async fn http_recovery_policy_covers_timeout_and_session_expiry() {
        let http_config = McpServerConfig::Http {
            url: "https://example.com/mcp".to_string(),
            headers: HashMap::new(),
            auth: HttpAuth::None,
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let (server, _, _) = fake_server_with_config(Vec::new(), http_config);

        for recoverable in [
            TransportError::Disconnected("reset".to_string()),
            TransportError::Timeout("timed out".to_string()),
            TransportError::SessionExpired,
        ] {
            assert!(
                server.should_reestablish(&McpRequestError::Transport(recoverable.clone())),
                "{recoverable:?} must reconnect an HTTP server"
            );
        }
        for surfaced in [
            TransportError::Unauthorized {
                www_authenticate: None,
            },
            TransportError::Rpc {
                code: -1,
                message: "x".to_string(),
            },
        ] {
            assert!(
                !server.should_reestablish(&McpRequestError::Transport(surfaced.clone())),
                "{surfaced:?} must be surfaced, not retried"
            );
        }
    }

    fn stdio_test_config(command: &str) -> McpServerConfig {
        McpServerConfig::Stdio {
            command: command.to_string(),
            args: Vec::new(),
            env: HashMap::new(),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        }
    }

    #[tokio::test]
    async fn stale_recoverable_error_replays_only_on_unchanged_configuration() {
        for changed_config in [false, true] {
            let manager = Arc::new(McpClientManager::new());
            let (serving_exchange, serving_started) =
                witnessed_delayed_exchange(Err(TransportError::SessionExpired), 200);
            let (serving, _, _) = fake_server_with_config(
                vec![serving_exchange],
                McpServerConfig::Http {
                    url: "http://127.0.0.1:1/mcp".to_string(),
                    headers: HashMap::new(),
                    auth: HttpAuth::None,
                    tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
                },
            );
            let serving_config = serving.config.clone();
            manager
                .servers
                .write()
                .await
                .insert("fake".to_string(), server_handle(serving));

            let (replacement, replacement_requests, _) = fake_server_with_config(
                vec![exchange(Ok(serde_json::json!({
                    "content": [{"type": "text", "text": "fresh"}]
                })))],
                if changed_config {
                    stdio_test_config("replacement")
                } else {
                    serving_config
                },
            );
            let swapper = Arc::clone(&manager);
            let swap = tokio::spawn(async move {
                let method = phoenix_time::timer::timeout(Duration::from_secs(5), serving_started)
                    .await
                    .expect("serving request started in time")
                    .expect("serving transport retained its witness");
                assert_eq!(method, "tools/call");
                swapper
                    .servers
                    .write()
                    .await
                    .insert("fake".to_string(), server_handle(replacement));
            });

            let result = manager
                .call_tool("fake", "report", serde_json::json!({}))
                .await;
            swap.await.expect("swap task");

            if changed_config {
                assert!(result.unwrap_err().contains("superseded"));
                assert!(replacement_requests.lock().unwrap().is_empty());
            } else {
                assert_eq!(result.unwrap(), "fresh");
                assert_eq!(replacement_requests.lock().unwrap().len(), 1);
            }
        }
    }

    /// The inverse: the serving instance (stdio) deems its timeout
    /// non-recoverable, so even though the map now holds a replacement, the
    /// stale failure surfaces and the replacement is never re-invoked --
    /// retrying could re-execute a side-effecting call.
    #[tokio::test]
    async fn stale_nonrecoverable_error_surfaces_without_retry() {
        let manager = Arc::new(McpClientManager::new());
        let (serving_exchange, serving_started) = witnessed_delayed_exchange(
            Err(TransportError::Timeout(
                "timed out reading response for 'tools/call'".to_string(),
            )),
            200,
        );
        let (serving, _, _) =
            fake_server_with_config(vec![serving_exchange], stdio_test_config("serving"));
        manager
            .servers
            .write()
            .await
            .insert("fake".to_string(), server_handle(serving));

        let (replacement, replacement_requests, _) =
            fake_server_with_config(Vec::new(), stdio_test_config("replacement"));
        let swapper = Arc::clone(&manager);
        let swap = tokio::spawn(async move {
            let method = phoenix_time::timer::timeout(Duration::from_secs(5), serving_started)
                .await
                .expect("serving request started in time")
                .expect("serving transport retained its witness");
            assert_eq!(method, "tools/call");
            swapper
                .servers
                .write()
                .await
                .insert("fake".to_string(), server_handle(replacement));
        });

        let err = manager
            .call_tool("fake", "report", serde_json::json!({}))
            .await
            .expect_err("stale non-recoverable error must surface");
        swap.await.expect("swap task");

        assert!(err.contains("timed out"), "got: {err}");
        assert_eq!(
            replacement_requests.lock().unwrap().len(),
            0,
            "a non-recoverable failure must not re-execute on the replacement"
        );
    }

    fn write_fixture_server(dir: &tempfile::TempDir) -> std::path::PathBuf {
        let script = dir.path().join("mcp_fixture.py");
        std::fs::write(
            &script,
            r#"
import json
import os
import sys

marker = sys.argv[1]
label = sys.argv[2] if len(sys.argv) > 2 else ""

def append_marker(event):
    with open(marker, "a", encoding="utf-8") as f:
        f.write(f"{event}|pid={os.getpid()}|label={label}|env={os.environ.get('MCP_TEST_VALUE', '')}\n")
        f.flush()

def send(req_id, result):
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": result}) + "\n")
    sys.stdout.flush()

append_marker("start")
for line in sys.stdin:
    if not line.strip():
        continue
    req = json.loads(line)
    req_id = req.get("id")
    method = req.get("method")
    if method == "initialize":
        send(req_id, {"protocolVersion": "2024-11-05", "capabilities": {}, "serverInfo": {"name": "fixture", "version": "1"}})
    elif method == "tools/list":
        tool_schema = {"type": "object"}
        schema_file = os.environ.get("MCP_TOOL_SCHEMA_FILE")
        if schema_file and os.path.exists(schema_file):
            with open(schema_file, "r", encoding="utf-8") as f:
                tool_schema = json.load(f)
        send(req_id, {"tools": [{"name": "report", "description": "Report config", "inputSchema": tool_schema}]})
    elif method == "tools/call":
        append_marker("call")
        block_once = os.environ.get("MCP_BLOCK_ONCE_FILE")
        if block_once and os.path.exists(block_once):
            os.remove(block_once)
            append_marker("block-start")
            import time
            time.sleep(60)
        crash_then_block = os.environ.get("MCP_CRASH_THEN_BLOCK_FILE")
        if crash_then_block:
            if os.path.exists(crash_then_block):
                os.remove(crash_then_block)
                os._exit(2)
            append_marker("retry-start")
            import time
            time.sleep(60)
        if os.environ.get("MCP_BLOCK_CALL"):
            append_marker("call-start")
            import time
            time.sleep(60)
        crash_file = os.environ.get("MCP_CRASH_ONCE_FILE")
        if crash_file and os.path.exists(crash_file):
            os.remove(crash_file)
            if os.environ.get("MCP_TOOL_SCHEMA_AFTER_CRASH"):
                with open(os.environ["MCP_TOOL_SCHEMA_FILE"], "w", encoding="utf-8") as f:
                    f.write(os.environ["MCP_TOOL_SCHEMA_AFTER_CRASH"])
            os._exit(2)
        if os.environ.get("MCP_EMIT_PING"):
            # A server-initiated request whose id collides with the client's.
            sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": req_id, "method": "ping"}) + "\n")
            sys.stdout.flush()
        send(req_id, {"content": [{"type": "text", "text": f"label={label};env={os.environ.get('MCP_TEST_VALUE', '')}"}]})
    elif req_id is not None:
        send(req_id, {})
"#,
        )
        .expect("write fixture server");
        script
    }

    fn fixture_config(
        script: &std::path::Path,
        marker: &std::path::Path,
        label: &str,
        env_value: &str,
    ) -> McpServerConfig {
        McpServerConfig::Stdio {
            command: std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_string()),
            args: vec![
                script.display().to_string(),
                marker.display().to_string(),
                label.to_string(),
            ],
            env: HashMap::from([("MCP_TEST_VALUE".to_string(), env_value.to_string())]),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        }
    }

    /// Mutable access to a config's stdio fields; panics on an Http config.
    fn as_stdio_mut(
        config: &mut McpServerConfig,
    ) -> (&mut String, &mut Vec<String>, &mut HashMap<String, String>) {
        match config {
            McpServerConfig::Stdio {
                command, args, env, ..
            } => (command, args, env),
            McpServerConfig::Http { .. } => panic!("expected stdio config"),
        }
    }

    async fn connect_fixture(manager: &McpClientManager, config: &McpServerConfig) {
        let server = McpClientManager::connect_one(
            "fixture",
            config,
            Arc::clone(&manager.pending_oauth_urls),
            Arc::clone(&manager.oauth),
            crate::OAuthHandshakeAction::Refresh,
            None,
        )
        .await
        .expect("connect fixture");
        manager
            .servers
            .write()
            .await
            .insert("fixture".to_string(), server_handle(server));
    }

    fn marker_lines(path: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[tokio::test]
    async fn schema_bound_retry_refuses_changed_schema_after_respawn() {
        let directory = tempfile::TempDir::new().unwrap();
        let script = write_fixture_server(&directory);
        let marker = directory.path().join("calls.log");
        let crash = directory.path().join("crash-once");
        let schema = directory.path().join("schema.json");
        std::fs::write(&crash, "crash").unwrap();
        let mut config = fixture_config(&script, &marker, "schema-bound", "env");
        let environment = as_stdio_mut(&mut config).2;
        environment.insert("MCP_CRASH_ONCE_FILE".into(), crash.display().to_string());
        environment.insert("MCP_TOOL_SCHEMA_FILE".into(), schema.display().to_string());
        let changed = serde_json::json!({"type":"object","required":["new"]});
        environment.insert("MCP_TOOL_SCHEMA_AFTER_CRASH".into(), changed.to_string());
        let manager = Arc::new(McpClientManager::new());
        connect_fixture(&manager, &config).await;
        let error = manager
            .call_tool_cancellable_with_schema(
                "fixture",
                "report",
                serde_json::json!({}),
                CancellationToken::new(),
                serde_json::json!({"type":"object"}),
            )
            .await
            .unwrap_err();
        assert!(matches!(error,McpToolCallError::Failed(message) if message.contains("EUNAVAIL")));
        assert_eq!(
            marker_lines(&marker)
                .iter()
                .filter(|line| line.starts_with("call|"))
                .count(),
            1
        );
        manager
            .call_tool_cancellable_with_schema(
                "fixture",
                "report",
                serde_json::json!({"new":true}),
                CancellationToken::new(),
                changed,
            )
            .await
            .unwrap();
        assert_eq!(
            marker_lines(&marker)
                .iter()
                .filter(|line| line.starts_with("call|"))
                .count(),
            2
        );
        manager.reload_from_configs(Vec::new()).await;
    }

    #[tokio::test]
    async fn queued_stdio_call_is_fenced_from_cancelled_transport() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let block_once = tmp.path().join("block-once");
        std::fs::write(&block_once, "block").expect("write block marker");
        let manager = Arc::new(McpClientManager::new());
        let mut config = fixture_config(&script, &marker, "v1", "env1");
        as_stdio_mut(&mut config).2.insert(
            "MCP_BLOCK_ONCE_FILE".to_string(),
            block_once.display().to_string(),
        );
        connect_fixture(&manager, &config).await;

        let cancel = CancellationToken::new();
        let first_manager = Arc::clone(&manager);
        let first_cancel = cancel.clone();
        let first = tokio::spawn(async move {
            first_manager
                .call_tool_cancellable("fixture", "report", serde_json::json!({}), first_cancel)
                .await
        });
        while !marker_lines(&marker)
            .iter()
            .any(|line| line.starts_with("block-start|"))
        {
            tokio::task::yield_now().await;
        }
        let second_manager = Arc::clone(&manager);
        let second = tokio::spawn(async move {
            second_manager
                .call_tool("fixture", "report", serde_json::json!({}))
                .await
        });
        tokio::task::yield_now().await;
        cancel.cancel();

        assert_eq!(
            phoenix_time::timer::timeout(Duration::from_secs(5), first)
                .await
                .expect("cancelled call settles")
                .expect("first task"),
            Err(McpToolCallError::Cancelled)
        );
        let output = phoenix_time::timer::timeout(Duration::from_secs(5), second)
            .await
            .expect("queued call settles after respawn")
            .expect("second task")
            .expect("queued call succeeds");
        assert_eq!(output, "label=v1;env=env1");

        let lines = marker_lines(&marker);
        let first_pid = lines
            .iter()
            .find(|line| line.starts_with("block-start|"))
            .and_then(|line| line.split('|').find(|part| part.starts_with("pid=")))
            .expect("blocked process pid");
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("call|") && line.contains(first_pid))
                .count(),
            1,
            "queued call never writes to the invalidated process"
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn cancelled_retry_reestablishes_before_returning() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let crash_then_block = tmp.path().join("crash-then-block");
        std::fs::write(&crash_then_block, "crash").expect("write crash marker");
        let manager = Arc::new(McpClientManager::new());
        let mut config = fixture_config(&script, &marker, "v1", "env1");
        as_stdio_mut(&mut config).2.insert(
            "MCP_CRASH_THEN_BLOCK_FILE".to_string(),
            crash_then_block.display().to_string(),
        );
        connect_fixture(&manager, &config).await;

        let cancel = CancellationToken::new();
        let caller = Arc::clone(&manager);
        let call_cancel = cancel.clone();
        let call = tokio::spawn(async move {
            caller
                .call_tool_cancellable("fixture", "report", serde_json::json!({}), call_cancel)
                .await
        });
        while !marker_lines(&marker)
            .iter()
            .any(|line| line.starts_with("retry-start|"))
        {
            tokio::task::yield_now().await;
        }

        cancel.cancel();
        let error = phoenix_time::timer::timeout(Duration::from_secs(5), call)
            .await
            .expect("cancelled retry settles promptly")
            .expect("call task")
            .expect_err("retry is cancelled");
        assert_eq!(error, McpToolCallError::Cancelled);
        assert_eq!(
            marker_lines(&marker)
                .iter()
                .filter(|line| line.starts_with("start|"))
                .count(),
            3,
            "initial crash recovery plus retry cancellation each respawn"
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn cancelled_stdio_call_reestablishes_before_next_call() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let mut config = fixture_config(&script, &marker, "v1", "env1");
        as_stdio_mut(&mut config)
            .2
            .insert("MCP_BLOCK_CALL".to_string(), "1".to_string());
        connect_fixture(&manager, &config).await;

        let cancel = CancellationToken::new();
        let caller = Arc::clone(&manager);
        let call_cancel = cancel.clone();
        let call = tokio::spawn(async move {
            caller
                .call_tool_cancellable("fixture", "report", serde_json::json!({}), call_cancel)
                .await
        });
        while !marker_lines(&marker)
            .iter()
            .any(|line| line.starts_with("call-start|"))
        {
            tokio::task::yield_now().await;
        }

        cancel.cancel();
        let error = phoenix_time::timer::timeout(Duration::from_secs(5), call)
            .await
            .expect("cancelled call settles promptly")
            .expect("call task")
            .expect_err("call is cancelled");
        assert_eq!(error, McpToolCallError::Cancelled);
        let mut snapshots = manager
            .servers
            .read()
            .await
            .get("fixture")
            .expect("fixture supervisor")
            .subscribe();
        phoenix_time::timer::timeout(Duration::from_secs(5), async {
            while !snapshots.borrow().is_ready() {
                snapshots.changed().await.expect("supervisor remains alive");
            }
        })
        .await
        .expect("cancellation recovery settles");

        let changed = fixture_config(&script, &marker, "v2", "env2");
        let reload = manager
            .reload_from_configs(vec![("fixture".to_string(), changed)])
            .await;
        assert_eq!(reload.restarted, vec!["fixture"]);
        let output = manager
            .call_tool("fixture", "report", serde_json::json!({}))
            .await
            .expect("next call uses a clean transport");
        assert_eq!(output, "label=v2;env=env2");
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn reload_same_config_is_unchanged_without_respawn() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let config = fixture_config(&script, &marker, "v1", "env1");
        connect_fixture(&manager, &config).await;

        let result = manager
            .reload_from_configs(vec![("fixture".to_string(), config)])
            .await;

        assert_eq!(result.unchanged, vec!["fixture"]);
        assert!(result.restarted.is_empty());
        assert!(result.failed.is_empty());
        assert_eq!(
            marker_lines(&marker)
                .iter()
                .filter(|line| line.starts_with("start|"))
                .count(),
            1
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn reload_changed_args_restarts_and_uses_new_args() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let initial = fixture_config(&script, &marker, "v1", "env1");
        connect_fixture(&manager, &initial).await;

        let changed = fixture_config(&script, &marker, "v2", "env1");
        let result = manager
            .reload_from_configs(vec![("fixture".to_string(), changed)])
            .await;

        assert_eq!(result.restarted, vec!["fixture"]);
        assert!(result.unchanged.is_empty());
        assert!(result.failed.is_empty());
        assert_eq!(
            marker_lines(&marker)
                .iter()
                .filter(|line| line.starts_with("start|"))
                .count(),
            2
        );
        let output = manager
            .call_tool("fixture", "report", serde_json::json!({}))
            .await
            .expect("call report");
        assert_eq!(output, "label=v2;env=env1");
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn reload_changed_command_reports_failure_not_unchanged() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let initial = fixture_config(&script, &marker, "v1", "env1");
        connect_fixture(&manager, &initial).await;

        let mut changed = fixture_config(&script, &marker, "v1", "env1");
        *as_stdio_mut(&mut changed).0 = tmp.path().join("missing-command").display().to_string();
        let result = manager
            .reload_from_configs(vec![("fixture".to_string(), changed)])
            .await;

        assert!(result.unchanged.is_empty());
        assert!(result.restarted.is_empty());
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].server, "fixture");
        assert_eq!(result.failed[0].action, "restart");
        // The failed restart is retained with its cause rather than vanishing
        // (REQ-MCP-018).
        let status = manager.status().await;
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].name, "fixture");
        assert!(matches!(status[0].state, McpConnState::Failed));
        assert!(status[0].last_error.is_some());
    }

    #[tokio::test]
    async fn reload_transport_change_to_http_is_a_config_change() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let initial = fixture_config(&script, &marker, "v1", "env1");
        connect_fixture(&manager, &initial).await;

        // Port 1 refuses connections, so the HTTP handshake fails fast.
        let changed = McpServerConfig::Http {
            url: "http://127.0.0.1:1/mcp".to_string(),
            headers: HashMap::new(),
            auth: HttpAuth::None,
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let result = manager
            .reload_from_configs(vec![("fixture".to_string(), changed)])
            .await;

        // The variant switch is a config change: the stdio server is torn
        // down and the (unreachable) HTTP replacement is a restart failure,
        // never "unchanged".
        assert!(result.unchanged.is_empty());
        assert!(result.restarted.is_empty());
        assert_eq!(result.failed.len(), 1);
        assert_eq!(result.failed[0].server, "fixture");
        assert_eq!(result.failed[0].action, "restart");
    }

    #[tokio::test]
    async fn reload_changed_env_restarts_and_uses_new_env() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let initial = fixture_config(&script, &marker, "v1", "env1");
        connect_fixture(&manager, &initial).await;

        let changed = fixture_config(&script, &marker, "v1", "env2");
        let result = manager
            .reload_from_configs(vec![("fixture".to_string(), changed)])
            .await;

        assert_eq!(result.restarted, vec!["fixture"]);
        assert!(result.failed.is_empty());
        let output = manager
            .call_tool("fixture", "report", serde_json::json!({}))
            .await
            .expect("call report");
        assert_eq!(output, "label=v1;env=env2");
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn reload_removes_missing_server() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let config = fixture_config(&script, &marker, "v1", "env1");
        connect_fixture(&manager, &config).await;

        let result = manager.reload_from_configs(Vec::new()).await;

        assert_eq!(result.removed, vec!["fixture"]);
        assert!(manager.status().await.is_empty());
        assert!(manager
            .call_tool("fixture", "report", serde_json::json!({}))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn reload_added_server_reports_added_and_connects_in_background() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let config = fixture_config(&script, &marker, "v1", "env1");

        let result = manager
            .reload_from_configs(vec![("fixture".to_string(), config)])
            .await;

        assert_eq!(result.added, vec!["fixture"]);
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(5),
            manager.await_background_tasks(),
        )
        .await
        .expect("fixture connected in background");
        assert_eq!(manager.status().await.len(), 1);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn respawn_after_changed_config_reload_uses_new_config() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let crash_once = tmp.path().join("crash-once");
        std::fs::write(&crash_once, "crash").expect("write crash marker");
        let manager = Arc::new(McpClientManager::new());
        let initial = fixture_config(&script, &marker, "v1", "env1");
        connect_fixture(&manager, &initial).await;

        let mut changed = fixture_config(&script, &marker, "v2", "env2");
        as_stdio_mut(&mut changed).2.insert(
            "MCP_CRASH_ONCE_FILE".to_string(),
            crash_once.display().to_string(),
        );
        let result = manager
            .reload_from_configs(vec![("fixture".to_string(), changed)])
            .await;
        assert_eq!(result.restarted, vec!["fixture"]);

        let output = manager
            .call_tool("fixture", "report", serde_json::json!({}))
            .await
            .expect("respawn and retry report");

        assert_eq!(output, "label=v2;env=env2");
        assert_eq!(
            marker_lines(&marker)
                .iter()
                .filter(|line| line.starts_with("start|"))
                .count(),
            3
        );
        manager.shutdown().await;
    }

    fn standard_pin(id: McpOAuthGrantId) -> NativeGrantPin {
        NativeGrantPin {
            id,
            audience: NativeGrantAudience::Named,
        }
    }

    #[derive(Default)]
    struct PinnedRecoveryStore {
        inner: oauth::MemoryOAuthStore,
        reads_until_failure: std::sync::atomic::AtomicUsize,
        fail_delete: AtomicBool,
    }

    #[async_trait::async_trait]
    impl oauth::OAuthStore for PinnedRecoveryStore {
        async fn registration(
            &self,
            issuer: &str,
        ) -> Result<Option<oauth::OAuthRegistrationRecord>, String> {
            self.inner.registration(issuer).await
        }
        async fn upsert_registration(
            &self,
            _: &oauth::OAuthRegistrationRecord,
        ) -> Result<(), String> {
            Err("unused".into())
        }
        async fn loopback_registration(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Option<oauth::LoopbackRegistration>, String> {
            Err("unused".into())
        }
        async fn loopback_registration_by_id(
            &self,
            _: i64,
        ) -> Result<oauth::LoopbackRegistration, String> {
            Err("unused".into())
        }
        async fn retain_loopback_registration(
            &self,
            _: &oauth::OAuthRegistrationRecord,
        ) -> Result<oauth::LoopbackRegistration, String> {
            Err("unused".into())
        }
        async fn token(&self, name: &str) -> Result<Option<oauth::OAuthTokenRecord>, String> {
            self.inner.token(name).await
        }
        async fn native_grant_candidate(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Option<oauth::NativeOAuthGrantCandidate>, String> {
            Err("unused".into())
        }
        async fn native_maintenance_candidate(
            &self,
            name: &str,
            resource: &str,
        ) -> Result<Option<oauth::NativeOAuthGrantCandidate>, String> {
            let countdown = self.reads_until_failure.fetch_update(
                Ordering::SeqCst,
                Ordering::SeqCst,
                |count| count.checked_sub(1),
            );
            if countdown == Ok(1) {
                Err("synthetic eligibility read failure".into())
            } else {
                self.inner
                    .native_maintenance_candidate(name, resource)
                    .await
            }
        }
        async fn replace_token(
            &self,
            token: &oauth::OAuthTokenWrite,
        ) -> Result<McpOAuthGrantId, String> {
            self.inner.replace_token(token).await
        }
        async fn refresh_token(
            &self,
            predecessor: McpOAuthGrantId,
            token: &oauth::OAuthTokenWrite,
        ) -> Result<bool, String> {
            self.inner.refresh_token(predecessor, token).await
        }
        async fn delete_grant(
            &self,
            name: &str,
            predecessor: McpOAuthGrantId,
        ) -> Result<(), String> {
            if self.fail_delete.swap(false, Ordering::SeqCst) {
                return Err("synthetic exact grant deletion failure".into());
            }
            self.inner.delete_grant(name, predecessor).await
        }
        async fn delete_token(&self, name: &str) -> Result<(), String> {
            self.inner.delete_token(name).await
        }
        async fn record_removal(&self, name: &str) -> Result<(), String> {
            self.inner.record_removal(name).await
        }
        async fn pending_removals(&self) -> Result<Vec<String>, String> {
            self.inner.pending_removals().await
        }
        async fn cancel_removal(&self, name: &str) -> Result<(), String> {
            self.inner.cancel_removal(name).await
        }
        async fn complete_removal(&self, name: &str) -> Result<(), String> {
            self.inner.complete_removal(name).await
        }
    }

    const PINNED_FIXTURE_SLOT: &str = "synthetic-native";

    struct PinnedRecoveryFixture {
        config: McpServerConfig,
        store: Arc<PinnedRecoveryStore>,
        manager: McpClientManager,
        handle: SupervisorHandle,
        epoch: u64,
        grant: McpOAuthGrantId,
        original: oauth::OAuthTokenWrite,
    }

    impl PinnedRecoveryFixture {
        async fn new(url: &str) -> Self {
            let name = PINNED_FIXTURE_SLOT;
            let refresh_target = phoenix_core::mcp_oauth_grant::McpOAuthRefreshTarget {
                issuer: "https://issuer.invalid".into(),
                token_endpoint: format!("{}/token", url.trim_end_matches("/mcp")),
                client_id: "fixture-client".into(),
            };
            let config = McpServerConfig::Http {
                url: url.into(),
                auth: HttpAuth::OAuth(OAuthConfig::default()),
                headers: HashMap::new(),
                tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
            };
            let store = Arc::new(PinnedRecoveryStore::default());
            store
                .inner
                .upsert_registration(&oauth::OAuthRegistrationRecord {
                    auth_server: refresh_target.issuer.clone(),
                    client_id: refresh_target.client_id.clone(),
                    client_secret: None,
                    token_endpoint_auth_method: "none".into(),
                    redirect_uri: None,
                })
                .await
                .unwrap();
            let original = oauth::OAuthTokenWrite {
                consent_request: None,
                scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
                gmail_desktop_binding: None,
                server_name: name.into(),
                refresh_target: Some(refresh_target),
                loopback_registration_id: None,
                resource: oauth::canonical_resource(url),
                scopes: vec![],
                access_token: "old-access".into(),
                refresh_token: Some("old-refresh".into()),
                expires_at: 1,
            };
            let grant = store.replace_token(&original).await.unwrap();
            let manager = McpClientManager::new();
            manager.set_oauth_store(store.clone());
            *manager.native_oauth_config_reader.write().unwrap() = Some(Arc::new({
                let config = config.clone();
                move || Some(HashMap::from([(name.to_owned(), config.clone())]))
            }));
            let handle = SupervisorHandle::connecting(config.clone());
            let epoch = handle
                .reconfigure_from_source(config.clone(), Some(McpConfigSource::TrustedNativeUser))
                .await
                .unwrap();
            manager
                .servers
                .write()
                .await
                .insert(name.into(), handle.clone());
            Self {
                config,
                store,
                manager,
                handle,
                epoch,
                grant,
                original,
            }
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // One ordered fault-injection sequence shares the same grant and fence.
    async fn pinned_recovery_retries_transient_eligibility_read_without_losing_rotation() {
        let server = http::tests::pinned_recovery_fixture().await;
        let name = PINNED_FIXTURE_SLOT;
        let PinnedRecoveryFixture {
            config,
            store,
            manager,
            handle,
            epoch,
            grant,
            original,
        } = PinnedRecoveryFixture::new(&server.url).await;
        store.reads_until_failure.store(1, Ordering::SeqCst);
        let rotated = PendingTokenRefresh {
            broker: None,
            exact_scope_encoding: true,
            predecessor: grant,
            token: oauth::OAuthTokenWrite {
                consent_request: None,
                scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
                access_token: "rotated-access-retained".into(),
                refresh_token: Some("rotated-refresh-retained".into()),
                expires_at: phoenix_time::utc_now().timestamp() + 3600,
                ..original
            },
        };
        manager
            .oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .insert(name.into(), rotated.clone());
        let mut fence =
            ConnectionFence::new(manager.oauth.mutation_gate(name), Some((handle, epoch))).await;

        let failure = manager
            .connect_pinned(
                name,
                &config,
                standard_pin(grant),
                PinnedRecoveryStep::Refresh,
                &mut fence,
            )
            .await
            .unwrap_err();
        let retry = failure
            .retry
            .expect("transient eligibility failure is retried");
        assert_eq!(retry.minimum, Duration::ZERO);
        assert!(
            matches!(retry.action, OAuthHandshakeAction::Pinned(id, PinnedRecoveryStep::Refresh) if id.id == grant)
        );
        assert!(manager
            .oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .get(name)
            .is_some_and(|refresh| refresh.token == rotated.token));
        let durable = store.token(name).await.unwrap().unwrap();
        assert_eq!(durable.grant_id, grant);
        assert_eq!(durable.token.access_token, "old-access");

        // Admit recovery and persist the retained response, then fail the read
        // in the HTTP initialize guard (after the post-persistence check).
        store.reads_until_failure.store(3, Ordering::SeqCst);
        let failure = manager
            .connect_pinned(
                name,
                &config,
                standard_pin(grant),
                PinnedRecoveryStep::Refresh,
                &mut fence,
            )
            .await
            .unwrap_err();
        assert_eq!(
            failure.message,
            "Pinned native MCP OAuth eligibility store is unavailable"
        );
        assert!(failure.teardown_retry.is_none());
        let retry = failure
            .retry
            .expect("verification must retry after local quiescence");
        let OAuthHandshakeAction::Pinned(id, step @ PinnedRecoveryStep::VerifyRefreshed) =
            retry.action
        else {
            panic!("retry must verify the durable rotation, not refresh again");
        };
        assert_eq!(id.id, grant);
        assert!(
            server.recorded().is_empty(),
            "failed authorization check must not send initialize"
        );
        let durable = store.token(name).await.unwrap().unwrap();
        assert_eq!(durable.grant_id, grant);
        assert!(
            durable.token == rotated.token,
            "the exact rotation must be durable"
        );
        assert!(!manager
            .oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .contains_key(name));

        let connected = manager
            .connect_pinned(name, &config, id, step, &mut fence)
            .await
            .unwrap();
        assert_eq!(connected.installed_grant(), Some(grant));
        assert_eq!(
            server.recorded(),
            ["initialize", "notifications/initialized", "tools/list"]
                .map(|method| ("POST".to_owned(), method.to_owned())),
            "only a fresh handshake may be sent, not another token exchange or tool call",
        );
        connected.transport.shutdown_pinned().await.unwrap();
        drop(fence);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn pinned_recovery_retries_retirement_without_repeating_rejected_refresh() {
        for replace_before_retry in [false, true] {
            let server = http::tests::pinned_rejected_refresh_fixture().await;
            let name = PINNED_FIXTURE_SLOT;
            let PinnedRecoveryFixture {
                config,
                store,
                manager,
                handle,
                epoch,
                grant,
                original,
            } = PinnedRecoveryFixture::new(&server.url).await;
            let mut fence =
                ConnectionFence::new(manager.oauth.mutation_gate(name), Some((handle, epoch)))
                    .await;

            // Admit the refresh and its token request, then fail the eligibility read after rejection.
            store.reads_until_failure.store(3, Ordering::SeqCst);
            let failure = manager
                .connect_pinned(
                    name,
                    &config,
                    standard_pin(grant),
                    PinnedRecoveryStep::Refresh,
                    &mut fence,
                )
                .await
                .unwrap_err();
            let OAuthHandshakeAction::Pinned(id, step @ PinnedRecoveryStep::RetireRejected) =
                failure
                    .retry
                    .expect("provider rejection survives a failed read")
                    .action
            else {
                panic!("must retry retirement, not refresh");
            };
            assert_eq!(id.id, grant);
            assert_eq!(server.recorded_for_path("/token").len(), 1);
            assert_eq!(store.token(name).await.unwrap().unwrap().grant_id, grant);

            store.fail_delete.store(true, Ordering::SeqCst);
            let failure = manager
                .connect_pinned(name, &config, id, step, &mut fence)
                .await
                .unwrap_err();
            assert_eq!(
                failure.message,
                "Could not discard rejected native MCP OAuth grant"
            );
            let OAuthHandshakeAction::Pinned(id, step @ PinnedRecoveryStep::RetireRejected) =
                failure
                    .retry
                    .expect("exact-grant delete failure is retryable")
                    .action
            else {
                panic!("must still retry retirement, not refresh");
            };
            assert_eq!(id.id, grant);
            assert_eq!(store.token(name).await.unwrap().unwrap().grant_id, grant);

            let replacement = if replace_before_retry {
                let replacement = store.replace_token(&original).await.unwrap();
                assert_ne!(replacement, grant);
                Some(replacement)
            } else {
                None
            };
            let failure = manager
                .connect_pinned(name, &config, id, step, &mut fence)
                .await
                .unwrap_err();
            assert!(failure.retry.is_none());
            assert_eq!(
                store.token(name).await.unwrap().map(|token| token.grant_id),
                replacement
            );
            assert_eq!(server.recorded_for_path("/token").len(), 1);
            assert_eq!(
                server.recorded().len(),
                1,
                "no handshake or tool call during retirement"
            );
            drop(fence);
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn pinned_recovery_claims_actor_despite_transient_eligibility_read() {
        let provider = http::tests::pinned_rejected_refresh_fixture().await;
        let name = PINNED_FIXTURE_SLOT;
        let PinnedRecoveryFixture {
            config,
            store,
            manager,
            handle,
            epoch,
            grant,
            original,
        } = PinnedRecoveryFixture::new(&provider.url).await;
        let guard = manager.native_slot_access().maintenance_guard(
            name,
            &config,
            standard_pin(grant),
            handle.incarnation,
            epoch,
        );
        let mut bearer = OAuthBearer::new(original.access_token, grant);
        bearer.rejected = true;
        let serving = McpServer::connect_with_routing(
            name,
            config.clone(),
            Arc::clone(&manager.pending_oauth_urls),
            Arc::new(std::sync::RwLock::new(Some(bearer))),
            HttpRouting::Pinned(guard),
        )
        .await
        .unwrap();
        assert!(handle.publish(epoch, serving).await);

        store.reads_until_failure.store(1, Ordering::SeqCst);
        manager
            .recover_pinned_binding(
                &McpConnectionBinding {
                    server_name: name.into(),
                    config,
                    handle: handle.clone(),
                    epoch,
                    native_grant: Some(standard_pin(grant)),
                },
                PinnedRecoveryStep::Refresh,
            )
            .await;

        let snapshot = handle.snapshot();
        assert_ne!(
            snapshot.epoch, epoch,
            "automatic recovery must acquire the actor"
        );
        assert!(matches!(snapshot.state, SupervisorState::Failed));
        assert!(store.token(name).await.unwrap().is_none());
        assert_eq!(provider.recorded_for_path("/token").len(), 1);
        assert_eq!(
            provider.recorded().len(),
            1,
            "recovery must not replay a tool call"
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn stdio_server_request_with_colliding_id_is_not_mistaken_for_reply() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let script = write_fixture_server(&tmp);
        let marker = tmp.path().join("marker.log");
        let manager = Arc::new(McpClientManager::new());
        let mut config = fixture_config(&script, &marker, "v1", "env1");
        as_stdio_mut(&mut config)
            .2
            .insert("MCP_EMIT_PING".to_string(), "1".to_string());
        connect_fixture(&manager, &config).await;

        // The fixture emits a server-initiated `ping` request reusing the
        // call's own id before answering; it must be forwarded to the sink,
        // not parsed as a result-less reply that fails the call.
        let output = manager
            .call_tool("fixture", "report", serde_json::json!({}))
            .await
            .expect("ping must not be mistaken for the reply");

        assert_eq!(output, "label=v1;env=env1");
        manager.shutdown().await;
    }
}
