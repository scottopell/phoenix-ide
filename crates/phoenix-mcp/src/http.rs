//! Streamable HTTP MCP transport (REQ-MCP-004, REQ-MCP-005, REQ-MCP-008).
//!
//! A remote MCP server exposes a single endpoint URL: JSON-RPC requests go
//! out as POSTs, and a response arrives either as `application/json` (one
//! JSON-RPC reply) or as `text/event-stream` (a sequence of JSON-RPC
//! messages, ending with the reply). Server-initiated messages on a stream
//! are forwarded to the `ServerMessageSink`; the protocol layer interprets
//! them. Unlike stdio, requests are not serialized: each POST is an
//! independent HTTP exchange correlated by the JSON-RPC id.

use crate::{
    gmail_desktop, GmailDesktopBinding, GmailDesktopMode, HttpAuth, McpTransport,
    NativeDispatchGuard, OAuthBearer, ServerMessageSink, SharedBearer, StaticCred, TransportError,
};
use async_trait::async_trait;
use futures::StreamExt;
use phoenix_core::sse_lines::{LineSplitter, SseLimitExceeded};
use phoenix_time::{Duration, Instant};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::task::JoinHandle;

pub(crate) const MCP_SESSION_ID: HeaderName = HeaderName::from_static("mcp-session-id");
pub(crate) const STREAMABLE_HTTP_VERSION: &str = "2025-03-26";
const MCP_PROTOCOL_VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");
const LAST_EVENT_ID: HeaderName = HeaderName::from_static("last-event-id");

/// Both response framings a Streamable HTTP server may choose (REQ-MCP-004).
const ACCEPT_BOTH: &str = "application/json, text/event-stream";

/// The lone framing the server-initiated GET stream may return (REQ-MCP-006).
const ACCEPT_EVENT_STREAM: &str = "text/event-stream";

pub(crate) fn streamable_post(
    client: &reqwest::Client,
    url: impl reqwest::IntoUrl,
    timeout: Duration,
    base_headers: HeaderMap,
) -> reqwest::RequestBuilder {
    client
        .post(url)
        .timeout(timeout)
        .headers(base_headers)
        .header(ACCEPT, ACCEPT_BOTH)
}

pub(crate) fn with_session_headers(
    mut builder: reqwest::RequestBuilder,
    bearer: Option<HeaderValue>,
    session_id: Option<&str>,
    protocol_version: Option<&str>,
) -> reqwest::RequestBuilder {
    if let Some(bearer) = bearer {
        builder = builder.header(AUTHORIZATION, bearer);
    }
    if let Some(session_id) = session_id {
        builder = builder.header(MCP_SESSION_ID, session_id);
    }
    if let Some(protocol_version) = protocol_version {
        builder = builder.header(MCP_PROTOCOL_VERSION, protocol_version);
    }
    builder
}

pub(crate) fn json_rpc_request(id: u64, method: &str, params: Value) -> Value {
    Value::Object(serde_json::Map::from_iter([
        ("jsonrpc".into(), Value::from("2.0")),
        ("id".into(), Value::from(id)),
        ("method".into(), Value::from(method)),
        ("params".into(), params),
    ]))
}

pub(crate) enum ReplyMatch {
    ServerInitiated,
    Correlated,
    Unrelated,
}

pub(crate) fn match_reply(message: &Value, id: u64) -> ReplyMatch {
    // A server request's ID space is independent of ours.
    if message.get("method").is_some() {
        ReplyMatch::ServerInitiated
    } else if message.get("id").and_then(Value::as_u64) == Some(id) {
        ReplyMatch::Correlated
    } else {
        ReplyMatch::Unrelated
    }
}

struct PinnedHandshake {
    guard: NativeDispatchGuard,
    management: bool,
    published: AtomicBool,
}

#[derive(Clone, Copy)]
enum BearerPolicy {
    Optional,
    Required,
    GmailDesktop(GmailDesktopBinding),
}

impl BearerPolicy {
    fn for_endpoint(auth: &HttpAuth, url: &str) -> Result<Self, String> {
        let HttpAuth::OAuth(oauth) = auth else {
            return Ok(Self::Optional);
        };
        match oauth.gmail_desktop {
            GmailDesktopMode::Off if oauth.require_sign_in => Ok(Self::Required),
            GmailDesktopMode::Off => Ok(Self::Optional),
            GmailDesktopMode::Bound(binding)
                if oauth.require_sign_in && url == gmail_desktop::RESOURCE =>
            {
                Ok(Self::GmailDesktop(binding))
            }
            GmailDesktopMode::Bound(_) | GmailDesktopMode::Unavailable => {
                Err("Gmail Desktop OAuth is unavailable for this endpoint".into())
            }
        }
    }

    fn requires_bearer(self) -> bool {
        !matches!(self, Self::Optional)
    }

    fn admits(self, bearer: &OAuthBearer) -> bool {
        match (self, bearer.desktop.as_deref()) {
            (Self::GmailDesktop(binding), Some(guard)) => {
                binding == guard.binding && bearer.can_dispatch()
            }
            (Self::Optional | Self::Required, None) => true,
            _ => false,
        }
    }
}

/// Streamable HTTP transport for one MCP server.
pub struct HttpTransport {
    name: String,
    client: reqwest::Client,
    exact_endpoint_client: reqwest::Client,
    bearer_policy: BearerPolicy,
    pinned_handshake: Option<PinnedHandshake>,
    defer_stream: bool,
    url: String,
    /// Generic per-request headers plus any static auth credential, resolved
    /// once from config and attached to every request (REQ-MCP-008).
    base_headers: HeaderMap,
    /// `Mcp-Session-Id` captured from the `initialize` response and echoed
    /// on every subsequent request (REQ-MCP-005). None for stateless servers.
    session_id: std::sync::Mutex<Option<String>>,
    /// Negotiated protocol version from the `initialize` result, sent as the
    /// `MCP-Protocol-Version` header on every later request (REQ-MCP-004).
    protocol_version: std::sync::Mutex<Option<String>>,
    /// The server's shared OAuth bearer, attached as `Authorization: Bearer`
    /// on every request — initialize, tools/*, the GET stream, and the session
    /// DELETE (REQ-MCP-012). `None` for static-credential servers, whose config
    /// authorization is already in `base_headers` and must not be shadowed.
    oauth_bearer: Option<SharedBearer>,
    /// Protocol-layer handler for messages the server pushes on its
    /// server-initiated GET stream (REQ-MCP-006).
    sink: Arc<dyn ServerMessageSink>,
    /// The detached task reading the server-initiated GET stream, spawned once
    /// the `initialize` handshake has negotiated the session and protocol
    /// version. Aborted on shutdown and on drop so a torn-down transport never
    /// leaves a stream task reconnecting against a dead connection.
    stream_task: std::sync::Mutex<Option<JoinHandle<()>>>,
    retired: tokio_util::sync::CancellationToken,
    active_requests: tokio::sync::RwLock<()>,
    next_id: AtomicU64,
}

enum HttpRequestAuthority<'a> {
    Current,
    Admitted(Option<&'a OAuthBearer>),
    Bound(OAuthBearer, HeaderValue),
}

impl HttpTransport {
    /// Build the transport. Performs no I/O; the connection is exercised by
    /// the `initialize` handshake.
    ///
    /// # Errors
    /// Returns a display string when a configured header or credential
    /// cannot be encoded as an HTTP header.
    pub fn connect(
        name: &str,
        url: &str,
        headers: &HashMap<String, String>,
        auth: &HttpAuth,
        oauth_bearer: SharedBearer,
        sink: Arc<dyn ServerMessageSink>,
    ) -> Result<Self, String> {
        let bearer_policy = BearerPolicy::for_endpoint(auth, url)?;
        let base_headers = build_request_headers(name, headers, auth)?;

        #[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
        let transport_url = fixture_checked_transport_url(url, bearer_policy)?;
        #[cfg(all(not(test), not(feature = "gmail-desktop-test-support")))]
        let transport_url = url.to_owned();
        #[cfg(test)]
        let transport_url = synthetic_transport_url(url, bearer_policy)?;
        let desktop = matches!(bearer_policy, BearerPolicy::GmailDesktop(_));
        let exact_endpoint_client = if desktop {
            crate::gmail_desktop::http_client_builder()
        } else {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
        };
        let exact_endpoint_client = exact_endpoint_client.build().map_err(|e| {
            format!("MCP server '{name}': failed to build exact-endpoint HTTP client: {e}")
        })?;
        let client = if desktop {
            exact_endpoint_client.clone()
        } else {
            reqwest::Client::builder()
                .build()
                .map_err(|e| format!("MCP server '{name}': failed to build HTTP client: {e}"))?
        };
        Ok(Self {
            name: name.to_string(),
            client,
            exact_endpoint_client,
            bearer_policy,
            pinned_handshake: None,
            defer_stream: false,
            url: transport_url,
            base_headers,
            session_id: std::sync::Mutex::new(None),
            protocol_version: std::sync::Mutex::new(None),
            // A static credential owns the Authorization header; the OAuth
            // bearer applies only when no config credential does.
            oauth_bearer: match auth {
                HttpAuth::None | HttpAuth::OAuth(_) => Some(oauth_bearer),
                HttpAuth::Static(_) => None,
            },
            sink,
            stream_task: std::sync::Mutex::new(None),
            retired: tokio_util::sync::CancellationToken::new(),
            active_requests: tokio::sync::RwLock::new(()),
            next_id: AtomicU64::new(1),
        })
    }

    pub(crate) fn defer_stream(mut self) -> Self {
        self.defer_stream = true;
        self
    }

    pub(crate) fn with_pinned_handshake(
        mut self,
        guard: NativeDispatchGuard,
        management: bool,
    ) -> Self {
        self.pinned_handshake = Some(PinnedHandshake {
            guard,
            management,
            published: AtomicBool::new(false),
        });
        self
    }

    /// The current OAuth bearer header value, when one applies.
    fn bearer_header(&self) -> Option<HeaderValue> {
        bearer_header(self.oauth_bearer.as_ref(), self.bearer_policy)
    }

    /// Open the server-initiated GET stream once `initialize` has negotiated
    /// the session and protocol version (REQ-MCP-006). Idempotent: a transport
    /// runs `initialize` once, but a second call is a no-op rather than a
    /// second stream. The task is detached and survives until the transport is
    /// quiesced or torn down, so `tools/list_changed` keeps arriving
    /// between requests instead of only on a POST reply.
    fn start_server_stream(&self) {
        let mut slot = self.stream_task.lock().unwrap();
        if slot.is_some() || self.retired.is_cancelled() {
            return;
        }
        // The idle GET feeds the ordinary notification sink; guarded replies
        // are consumed from their own POST response.
        *slot = Some(tokio::spawn(self.server_stream().run()));
    }

    fn server_stream(&self) -> ServerStream {
        ServerStream {
            client: if self.bearer_policy.requires_bearer() {
                self.exact_endpoint_client.clone()
            } else {
                self.client.clone()
            },
            url: self.url.clone(),
            base_headers: self.base_headers.clone(),
            oauth_bearer: self.oauth_bearer.clone(),
            bearer_policy: self.bearer_policy,
            desktop_guard: self.pinned_handshake.as_ref().and_then(|pin| {
                (pin.management || matches!(self.bearer_policy, BearerPolicy::GmailDesktop(_)))
                    .then(|| pin.guard.clone())
            }),
            reset_on_bearer_rejection: self.pinned_handshake.is_some()
                || self.bearer_policy.requires_bearer(),
            session_id: self.session_id.lock().unwrap().clone(),
            protocol_version: self.protocol_version.lock().unwrap().clone(),
            name: self.name.clone(),
            sink: Arc::clone(&self.sink),
        }
    }

    /// A POST to the MCP endpoint carrying the base headers, the Accept pair,
    /// and the session/protocol-version headers when negotiated. Also returns
    /// the session id this request carries: concurrent requests classify a
    /// later 404 against what *they* sent, not the shared state, which
    /// another request's recovery may have changed meanwhile.
    fn post_with_bearer(
        &self,
        client: &reqwest::Client,
        timeout: Duration,
        bearer: Option<HeaderValue>,
    ) -> (reqwest::RequestBuilder, Option<String>) {
        let session_id = self.session_id.lock().unwrap().clone();
        let builder = with_session_headers(
            streamable_post(client, &self.url, timeout, self.base_headers.clone()),
            bearer,
            session_id.as_deref(),
            self.protocol_version.lock().unwrap().as_deref(),
        );
        (builder, session_id)
    }

    /// Classify an HTTP status into a `TransportError`, or pass a success
    /// status through. `Ok` carries the response back for body handling.
    /// `sent_session_id` is the session id this particular request carried.
    fn classify_status(
        response: reqwest::Response,
        sent_session_id: Option<&str>,
    ) -> Result<reqwest::Response, TransportError> {
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        // A response may carry several challenges across repeated
        // WWW-Authenticate headers (e.g. Basic first, Bearer second); the
        // Bearer one carries the OAuth discovery and step-up parameters
        // (resource_metadata, error, scope), so it is selected explicitly
        // rather than taking whichever header happens to be first.
        let www_authenticate = crate::oauth::select_bearer_challenge(
            response
                .headers()
                .get_all("www-authenticate")
                .iter()
                .filter_map(|v| v.to_str().ok()),
        );
        match status.as_u16() {
            408 | 429 | 500 | 502 | 503 | 504 => {
                let retry_after = response
                    .headers()
                    .get("retry-after")
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_retry_after);
                Err(TransportError::RetryableHttp {
                    status: status.as_u16(),
                    retry_after,
                })
            }
            401 => Err(TransportError::Unauthorized { www_authenticate }),
            403 => Err(TransportError::InsufficientScope { www_authenticate }),
            404 if sent_session_id.is_some() => {
                // The server-side session is gone (REQ-MCP-005). The stored
                // id is deliberately NOT cleared: recovery replaces this
                // whole transport (the fresh one re-initializes with no
                // session), and clearing here would let a concurrent call
                // race in session-less -- failing as a generic protocol
                // error instead of classifying as expired and joining the
                // recovery.
                Err(TransportError::SessionExpired)
            }
            _ => Err(TransportError::Protocol(format!(
                "HTTP {status} from MCP endpoint"
            ))),
        }
    }

    /// Dispatch one JSON-RPC message from a response body: the correlated
    /// reply is returned, server-initiated messages go to the sink, and a
    /// mismatched reply is logged and dropped.
    fn dispatch_message(
        &self,
        message: Value,
        id: u64,
        sink: &dyn ServerMessageSink,
    ) -> Option<Result<Value, TransportError>> {
        match match_reply(&message, id) {
            ReplyMatch::ServerInitiated => {
                sink.on_message(message);
                None
            }
            ReplyMatch::Correlated => Some(if let Some(error) = message.get("error") {
                let text = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_string();
                let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
                Err(TransportError::Rpc {
                    code,
                    message: text,
                })
            } else {
                message.get("result").cloned().ok_or_else(|| {
                    TransportError::Protocol(
                        "response missing both 'result' and 'error'".to_string(),
                    )
                })
            }),
            ReplyMatch::Unrelated => {
                tracing::warn!(
                    server = %self.name,
                    expected_id = id,
                    "Mismatched response id, skipping"
                );
                None
            }
        }
    }

    pub(crate) fn classify_request_error(error: reqwest::Error, method: &str) -> TransportError {
        let error = error.without_url();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            if cause.is::<rustls::Error>() {
                return TransportError::Protocol(format!(
                    "TLS verification or handshake rejected for '{method}'"
                ));
            }
            source = cause.source();
        }
        if error.is_builder() {
            return TransportError::Protocol(format!("invalid HTTP request for '{method}'"));
        }
        if error.is_redirect() {
            return TransportError::Protocol(format!("HTTP redirect rejected for '{method}'"));
        }
        if error.is_timeout() {
            TransportError::Timeout(format!("request timed out for '{method}'"))
        } else if error.is_decode() {
            TransportError::Protocol(format!("failed to decode response for '{method}': {error}"))
        } else {
            TransportError::Disconnected(format!("request failed for '{method}': {error}"))
        }
    }
}

pub(crate) fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse().ok().map(Duration::from_secs);
    }
    httpdate::parse_http_date(value).ok().map(|date| {
        date.duration_since(phoenix_time::SystemTime::now())
            .unwrap_or_default()
    })
}

impl Drop for HttpTransport {
    fn drop(&mut self) {
        // Safety net for any teardown path that drops the transport without
        // `shutdown` (e.g. a connect failure unwinding): the detached GET
        // stream task must not outlive the transport it belongs to.
        if let Ok(slot) = self.stream_task.get_mut() {
            if let Some(task) = slot.take() {
                task.abort();
            }
        }
    }
}

/// The `Authorization: Bearer` header value for an OAuth bearer cell, when one
/// applies and currently holds a token.
fn bearer_header(oauth_bearer: Option<&SharedBearer>, policy: BearerPolicy) -> Option<HeaderValue> {
    token_header(oauth_bearer?.read().unwrap().as_ref()?, policy)
}

fn request_bearer(
    shared: Option<&SharedBearer>,
    policy: BearerPolicy,
) -> Option<(OAuthBearer, HeaderValue)> {
    let bearer = shared?.read().unwrap().clone()?;
    let header = token_header(&bearer, policy)?;
    Some((bearer, header))
}

fn required_bearer(
    shared: Option<&SharedBearer>,
    policy: BearerPolicy,
) -> Result<(OAuthBearer, HeaderValue), TransportError> {
    request_bearer(shared, policy)
        .filter(|(bearer, _)| !bearer.rejected && bearer.is_unexpired())
        .ok_or(TransportError::Unauthorized {
            www_authenticate: None,
        })
}

fn checked_bearer_snapshot(
    shared: Option<&SharedBearer>,
) -> Result<Option<OAuthBearer>, TransportError> {
    let snapshot = shared.and_then(|cell| cell.read().unwrap().clone());
    if snapshot.as_ref().is_some_and(|bearer| bearer.suspended) {
        return Err(TransportError::NotDispatched(
            "MCP credential handoff in progress".into(),
        ));
    }
    Ok(snapshot)
}

fn same_request_bearer(now: &OAuthBearer, sent: &OAuthBearer) -> bool {
    !now.suspended
        && now.grant_id == sent.grant_id
        && now.access_token == sent.access_token
        && now.expires_at == sent.expires_at
        && now.generation == sent.generation
}

fn check_request_bearer(
    shared: Option<&SharedBearer>,
    expected: Option<&OAuthBearer>,
    policy: BearerPolicy,
    bound: bool,
) -> Result<(), TransportError> {
    let current = checked_bearer_snapshot(shared)?;
    let same = match (current.as_ref(), expected) {
        (None, None) => true,
        (Some(now), Some(sent)) => same_request_bearer(now, sent),
        (Some(_), None) | (None, Some(_)) => false,
    };
    if !same {
        return Err(TransportError::NotDispatched(
            "MCP credential changed before dispatch".into(),
        ));
    }
    if let Some(now) = current.as_ref() {
        if bound && now.rejected && expected.is_some_and(|selected| !selected.rejected) {
            return Err(TransportError::NotDispatched(
                "native MCP bearer was rejected during admission".into(),
            ));
        }
        if policy.requires_bearer() && (now.rejected || !now.is_unexpired()) {
            return Err(TransportError::Unauthorized {
                www_authenticate: None,
            });
        }
        if bound && now.rejected {
            return Err(TransportError::NotDispatched(
                "native MCP bearer is no longer usable".into(),
            ));
        }
    }
    Ok(())
}

fn mark_rejected(shared: Option<&SharedBearer>, sent: Option<&OAuthBearer>) -> bool {
    if let (Some(shared), Some(sent)) = (shared, sent) {
        let mut installed = shared.write().unwrap();
        if let Some(current) = installed.as_mut().filter(|current| {
            !current.rejected
                && current.generation == sent.generation
                && current.grant_id == sent.grant_id
                && current.access_token == sent.access_token
                && current.expires_at == sent.expires_at
                && current.desktop == sent.desktop
        }) {
            current.rejected = true;
            return true;
        }
    }
    false
}

async fn guarded_bearer(
    cell: Option<&SharedBearer>,
    guard: &NativeDispatchGuard,
    policy: BearerPolicy,
) -> Result<(OAuthBearer, HeaderValue), TransportError> {
    let selected = checked_bearer_snapshot(cell)?;
    match guard.check_current().await {
        Ok(true) => {}
        Ok(false) => {
            return Err(TransportError::NotDispatched(
                "native MCP dispatch authorization is no longer current".into(),
            ));
        }
        Err(crate::NativeEligibilityStoreUnavailable) => {
            return Err(TransportError::NativeEligibilityStoreUnavailable);
        }
    }
    check_request_bearer(cell, selected.as_ref(), policy, true)?;
    let (bearer, header) = selected
        .filter(|bearer| bearer.grant_id == guard.grant_id())
        .and_then(|bearer| token_header(&bearer, policy).map(|header| (bearer, header)))
        .ok_or_else(|| {
            TransportError::NotDispatched(
                "native MCP bearer does not match the authorized grant".into(),
            )
        })?;
    if policy.requires_bearer() && (bearer.rejected || !bearer.is_unexpired()) {
        return Err(TransportError::Unauthorized {
            www_authenticate: None,
        });
    }
    if bearer.rejected {
        return Err(TransportError::NotDispatched(
            "native MCP bearer does not match the authorized grant".into(),
        ));
    }
    Ok((bearer, header))
}

pub(super) fn valid_access_token(token: &str) -> bool {
    let value = token.trim_end_matches('=');
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/')
        })
}

fn token_header(token: &OAuthBearer, policy: BearerPolicy) -> Option<HeaderValue> {
    if token.suspended || !policy.admits(token) {
        return None;
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {}", token.access_token)).ok()?;
    header.set_sensitive(true);
    Some(header)
}

/// Whether a response is framed as a server-sent-event stream.
fn is_event_stream(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| {
            ct.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        })
}

pub(super) fn build_request_headers(
    name: &str,
    headers: &HashMap<String, String>,
    auth: &HttpAuth,
) -> Result<HeaderMap, String> {
    let mut base_headers = HeaderMap::new();
    for (key, value) in headers {
        // An Authorization header is a credential, and credentials are
        // classified through `auth` (REQ-MCP-008). Smuggled in as a
        // generic header it would both dodge the StaticAuthRejected
        // semantics and ride alongside an OAuth bearer as a second
        // Authorization value once a flow completes. Reject loudly
        // rather than silently misclassify.
        if key.eq_ignore_ascii_case("authorization") {
            return Err(format!(
                "MCP server '{name}': 'Authorization' is a credential and cannot be a \
                 generic header; configure it as auth.bearer or auth.headers"
            ));
        }
        insert_header(&mut base_headers, name, key, value)?;
    }
    match auth {
        // OAuth credentials come from the authorization flow, not config;
        // until a token exists the handshake goes out unauthenticated and
        // the server's 401 drives the flow.
        HttpAuth::None | HttpAuth::OAuth(_) => {}
        HttpAuth::Static(StaticCred::Bearer(token)) => {
            let value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
                format!("MCP server '{name}': bearer token is not a valid header value")
            })?;
            base_headers.insert(AUTHORIZATION, value);
        }
        HttpAuth::Static(StaticCred::Headers(auth_headers)) => {
            for (key, value) in auth_headers {
                insert_header(&mut base_headers, name, key, value)?;
            }
        }
    }
    Ok(base_headers)
}

fn insert_header(map: &mut HeaderMap, server: &str, key: &str, value: &str) -> Result<(), String> {
    // The session, protocol-version, and resume headers are transport state; a
    // config-supplied copy would ride alongside the real value (reqwest's
    // `.header()` appends rather than replaces) and could bind a request to
    // the wrong session or replay from a stale event id. Reject loudly rather
    // than silently dropping what the user wrote.
    if key.eq_ignore_ascii_case("mcp-session-id")
        || key.eq_ignore_ascii_case("mcp-protocol-version")
        || key.eq_ignore_ascii_case("last-event-id")
    {
        return Err(format!(
            "MCP server '{server}': header '{key}' is transport-managed and cannot be set in config"
        ));
    }
    let header_name = HeaderName::from_bytes(key.as_bytes())
        .map_err(|_| format!("MCP server '{server}': invalid header name '{key}'"))?;
    let header_value = HeaderValue::from_str(value)
        .map_err(|_| format!("MCP server '{server}': invalid value for header '{key}'"))?;
    map.insert(header_name, header_value);
    Ok(())
}

impl HttpTransport {
    async fn while_active<T: Send>(
        &self,
        operation: impl std::future::Future<Output = Result<T, TransportError>> + Send,
    ) -> Result<T, TransportError> {
        let _active = self.active_requests.read().await;
        tokio::select! {
            biased;
            () = self.retired.cancelled() => Err(TransportError::Disconnected("HTTP transport retired".into())),
            result = operation => result,
        }
    }

    fn request_credentials(
        &self,
        authority: HttpRequestAuthority<'_>,
    ) -> Result<(&reqwest::Client, Option<OAuthBearer>, Option<HeaderValue>), TransportError> {
        if self.requires_reviewed_pin() && !matches!(authority, HttpRequestAuthority::Bound(..)) {
            return Err(TransportError::NotDispatched(
                "Gmail Desktop management requires the current reviewed pin".into(),
            ));
        }
        let snapshot = match authority {
            HttpRequestAuthority::Current => checked_bearer_snapshot(self.oauth_bearer.as_ref())?,
            HttpRequestAuthority::Admitted(expected) => {
                check_request_bearer(
                    self.oauth_bearer.as_ref(),
                    expected,
                    self.bearer_policy,
                    false,
                )?;
                expected.cloned()
            }
            HttpRequestAuthority::Bound(bearer, header) => {
                return Ok((&self.exact_endpoint_client, Some(bearer), Some(header)));
            }
        };
        let header = snapshot
            .as_ref()
            .and_then(|bearer| token_header(bearer, self.bearer_policy));
        let client = if self.bearer_policy.requires_bearer() {
            if header.is_none()
                || snapshot
                    .as_ref()
                    .is_none_or(|bearer| bearer.rejected || !bearer.is_unexpired())
            {
                return Err(TransportError::Unauthorized {
                    www_authenticate: None,
                });
            }
            &self.exact_endpoint_client
        } else {
            &self.client
        };
        Ok((client, snapshot, header))
    }

    /// POST one JSON-RPC request. Requests are concurrent by design: HTTP
    /// correlates each POST with its own response, so no per-server
    /// round-trip lock exists here (unlike stdio).
    async fn request_active(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        sink: &dyn ServerMessageSink,
        authority: HttpRequestAuthority<'_>,
    ) -> Result<Value, TransportError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json_rpc_request(id, method, params);
        let bound = matches!(authority, HttpRequestAuthority::Bound(..));
        let report_session_expiry = matches!(authority, HttpRequestAuthority::Admitted(Some(_)));
        let (client, sent_bearer, header) = self.request_credentials(authority)?;
        let authenticated = header.is_some();
        let (builder, sent_session_id) = self.post_with_bearer(client, timeout, header);
        let request = builder
            .json(&body)
            .build()
            .map_err(|e| Self::classify_request_error(e, method))?;
        let endpoint = request.url().clone();
        check_request_bearer(
            self.oauth_bearer.as_ref(),
            sent_bearer.as_ref(),
            self.bearer_policy,
            bound,
        )?;
        let response = client
            .execute(request)
            .await
            .map_err(|e| Self::classify_request_error(e, method))?;

        // The session id is issued on the initialize response (REQ-MCP-005).
        if method == "initialize" {
            if let Some(session_id) = response
                .headers()
                .get(&MCP_SESSION_ID)
                .and_then(|v| v.to_str().ok())
            {
                *self.session_id.lock().unwrap() = Some(session_id.to_string());
            }
        }

        if authenticated
            && response.status() == reqwest::StatusCode::UNAUTHORIZED
            && response.url() == &endpoint
        {
            mark_rejected(self.oauth_bearer.as_ref(), sent_bearer.as_ref());
        }
        let response = Self::classify_status(response, sent_session_id.as_deref());
        if report_session_expiry && matches!(response, Err(TransportError::SessionExpired)) {
            self.sink.on_session_reset();
        }
        let response = response?;

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let result = if content_type.starts_with("text/event-stream") {
            // A stream of JSON-RPC messages delivered as SSE events; the
            // correlated reply ends the wait (REQ-MCP-004).
            let mut framer = SseFramer::new();
            let mut stream = response.bytes_stream();
            let mut outcome = None;
            'read: while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| Self::classify_request_error(e, method))?;
                let payloads = framer.push(&chunk).map_err(|e| {
                    TransportError::Protocol(format!("SSE stream for '{method}' rejected: {e}"))
                })?;
                for data in payloads {
                    if let Some(found) = self.dispatch_sse_data(&data, id, method, sink) {
                        outcome = Some(found);
                        break 'read;
                    }
                }
            }
            if outcome.is_none() {
                let last = framer.finish().map_err(|e| {
                    TransportError::Protocol(format!("SSE stream for '{method}' rejected: {e}"))
                })?;
                if let Some(data) = last {
                    outcome = self.dispatch_sse_data(&data, id, method, sink);
                }
            }
            outcome.unwrap_or_else(|| {
                Err(TransportError::Disconnected(format!(
                    "SSE stream ended without a response to '{method}'"
                )))
            })?
        } else {
            // A single JSON-RPC reply (REQ-MCP-004).
            let message: Value = response
                .json()
                .await
                .map_err(|e| Self::classify_request_error(e, method))?;
            self.dispatch_message(message, id, sink)
                .unwrap_or_else(|| {
                    Err(TransportError::Protocol(format!(
                        "response body did not answer request '{method}'"
                    )))
                })?
        };

        // The protocol version negotiated at initialize rides every later
        // request (REQ-MCP-004); once it is known the server-initiated GET
        // stream can open (REQ-MCP-006).
        if method == "initialize" {
            if let Some(version) = result.get("protocolVersion").and_then(Value::as_str) {
                *self.protocol_version.lock().unwrap() = Some(version.to_string());
            }
            if self.pinned_handshake.is_none() && !self.defer_stream {
                self.start_server_stream();
            }
        }

        Ok(result)
    }

    fn observe_bound_failure(&self, sent: &OAuthBearer, result: &Result<Value, TransportError>) {
        if !matches!(
            result,
            Err(TransportError::SessionExpired
                | TransportError::Timeout(_)
                | TransportError::Disconnected(_))
        ) {
            return;
        }
        if let Some(shared) = &self.oauth_bearer {
            let installed = shared.read().unwrap();
            if installed
                .as_ref()
                .is_some_and(|now| same_request_bearer(now, sent))
            {
                self.retired.cancel();
                return;
            }
        }
        if matches!(result, Err(TransportError::SessionExpired)) {
            // A definite 404 on this still-owned session survives an in-place credential swap.
            self.sink.on_session_reset();
        }
    }

    async fn notify_active(
        &self,
        notification: &Value,
        guard: Option<&NativeDispatchGuard>,
    ) -> Result<(), TransportError> {
        let authority = if let Some(guard) = guard {
            let (bearer, header) =
                guarded_bearer(self.oauth_bearer.as_ref(), guard, self.bearer_policy).await?;
            HttpRequestAuthority::Bound(bearer, header)
        } else {
            HttpRequestAuthority::Current
        };
        let (client, sent, header) = self.request_credentials(authority)?;
        let (builder, sent_session_id) =
            self.post_with_bearer(client, crate::NOTIFY_TIMEOUT, header);
        check_request_bearer(
            self.oauth_bearer.as_ref(),
            sent.as_ref(),
            self.bearer_policy,
            guard.is_some(),
        )?;
        let response = builder
            .json(notification)
            .send()
            .await
            .map_err(|e| Self::classify_request_error(e, "notification"))?;

        // A conforming server acknowledges an accepted notification with
        // 202 Accepted and no body (REQ-MCP-004); any 2xx is success and the
        // body, if present, is ignored.
        Self::classify_status(response, sent_session_id.as_deref()).map(|_| ())
    }
}

#[async_trait]
impl McpTransport for HttpTransport {
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        sink: &dyn ServerMessageSink,
    ) -> Result<Value, TransportError> {
        self.while_active(self.request_active(
            method,
            params,
            timeout,
            sink,
            HttpRequestAuthority::Current,
        ))
        .await
    }

    async fn request_admitted(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        sink: &dyn ServerMessageSink,
        credential: Option<&OAuthBearer>,
    ) -> Result<Value, TransportError> {
        self.while_active(self.request_active(
            method,
            params,
            timeout,
            sink,
            HttpRequestAuthority::Admitted(credential),
        ))
        .await
    }

    async fn request_bound(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        sink: &dyn ServerMessageSink,
        guard: &NativeDispatchGuard,
    ) -> Result<Value, TransportError> {
        self.while_active(async {
            let (bearer, header) =
                guarded_bearer(self.oauth_bearer.as_ref(), guard, self.bearer_policy).await?;
            let result = self
                .request_active(
                    method,
                    params,
                    timeout,
                    sink,
                    HttpRequestAuthority::Bound(bearer.clone(), header),
                )
                .await;
            self.observe_bound_failure(&bearer, &result);
            result
        })
        .await
    }

    async fn notify(&self, notification: &Value) -> Result<(), TransportError> {
        self.while_active(self.notify_active(notification, None))
            .await
    }

    async fn notify_bound(
        &self,
        notification: &Value,
        guard: &NativeDispatchGuard,
    ) -> Result<(), TransportError> {
        self.while_active(self.notify_active(notification, Some(guard)))
            .await
    }

    fn requested_protocol_version(&self) -> &'static str {
        // The revision that introduced the Streamable HTTP transport;
        // earlier revisions speak the deprecated HTTP+SSE transport
        // (REQ-MCP-019).
        STREAMABLE_HTTP_VERSION
    }

    fn is_alive(&self) -> bool {
        !self.retired.is_cancelled()
    }

    fn requires_reviewed_pin(&self) -> bool {
        self.pinned_handshake
            .as_ref()
            .is_some_and(|pin| pin.management)
    }

    fn remote_session_id(&self) -> Option<String> {
        self.session_id.lock().unwrap().clone()
    }

    fn on_published(&self) {
        if let Some(pinned) = &self.pinned_handshake {
            pinned.published.store(true, Ordering::Release);
        }
        if self.defer_stream || self.pinned_handshake.is_some() {
            self.start_server_stream();
        }
    }

    async fn quiesce(&self) -> Result<(), TransportError> {
        self.retired.cancel();
        // Cancellation drops each local exchange future before this exclusive
        // guard can be acquired. Retired transports admit no new exchanges.
        let _quiescent = self.active_requests.write().await;
        let stream_task = self.stream_task.lock().unwrap().take();
        if let Some(task) = stream_task {
            task.abort();
            if let Err(error) = task.await {
                if !error.is_cancelled() {
                    return Err(TransportError::Quiescence(format!(
                        "MCP server '{}': stream task failed during quiescence: {error}",
                        self.name,
                    )));
                }
            }
        }
        Ok(())
    }

    async fn shutdown_pinned(&self) -> Result<(), TransportError> {
        self.quiesce().await?;
        // A retiring pinned session has no dispatch authority for remote cleanup.
        self.session_id.lock().unwrap().take();
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), TransportError> {
        if self.requires_reviewed_pin()
            || self
                .pinned_handshake
                .as_ref()
                .is_some_and(|pinned| !pinned.published.load(Ordering::Acquire))
        {
            return self.shutdown_pinned().await;
        }
        self.quiesce().await?;
        let session_id = self.session_id.lock().unwrap().take();
        if let Some(session_id) = session_id {
            let (client, bearer) = if let Some(pinned) = &self.pinned_handshake {
                let Some((_, bearer)) =
                    request_bearer(self.oauth_bearer.as_ref(), self.bearer_policy).filter(
                        |(bearer, _)| {
                            bearer.grant_id == pinned.guard.grant_id()
                                && !bearer.rejected
                                && (!self.bearer_policy.requires_bearer() || bearer.is_unexpired())
                        },
                    )
                else {
                    return Ok(());
                };
                (&self.exact_endpoint_client, Some(bearer))
            } else if self.bearer_policy.requires_bearer() {
                let Ok((_, bearer)) =
                    required_bearer(self.oauth_bearer.as_ref(), self.bearer_policy)
                else {
                    return Ok(());
                };
                (&self.exact_endpoint_client, Some(bearer))
            } else {
                (&self.client, self.bearer_header())
            };
            let builder = with_session_headers(
                client
                    .delete(&self.url)
                    .timeout(Duration::from_secs(5))
                    .headers(self.base_headers.clone()),
                bearer,
                Some(&session_id),
                self.protocol_version.lock().unwrap().as_deref(),
            );
            // REQ-MCP-005: only local quiescence gates replacement.
            match builder.send().await {
                Ok(response)
                    if response.status().is_success()
                        || matches!(response.status().as_u16(), 404 | 405) => {}
                Ok(response) => tracing::warn!(server = %self.name,
                    status = response.status().as_u16(),
                    "Remote MCP session cleanup unconfirmed; local session retired"),
                Err(error) => tracing::warn!(server = %self.name,
                    timed_out = error.is_timeout(),
                    "Remote MCP session cleanup unavailable; local session retired"),
            }
        }
        Ok(())
    }
}

impl HttpTransport {
    fn dispatch_sse_data(
        &self,
        data: &str,
        id: u64,
        method: &str,
        sink: &dyn ServerMessageSink,
    ) -> Option<Result<Value, TransportError>> {
        match serde_json::from_str::<Value>(data) {
            Ok(message) => self.dispatch_message(message, id, sink),
            Err(e) => Some(Err(TransportError::Protocol(format!(
                "invalid JSON in SSE event for '{method}': {e}"
            )))),
        }
    }
}

// ---------------------------------------------------------------------------
// Server-initiated GET stream (REQ-MCP-006)
// ---------------------------------------------------------------------------

/// What ended one attempt at the server-initiated GET stream.
enum StreamOutcome {
    /// The server does not offer a stream at this endpoint (HTTP 405). The MCP
    /// spec's signal for "no server-initiated stream"; do not reconnect.
    Unsupported,
    /// A condition no reconnect can recover (a non-OAuth auth rejection, or a
    /// 404 whose recovery is a fresh transport, not a re-GET). Stop the task.
    Fatal(String),
    /// The stream connected and then dropped, or failed to connect. `productive`
    /// is true when it delivered at least one event or stayed open long enough
    /// to count as healthy, which resets the reconnect backoff. `retry_after`
    /// carries a server-sent SSE `retry:` hint, when one arrived, to time the
    /// reconnect in place of local backoff.
    Disconnected {
        productive: bool,
        reason: String,
        retry_after: Option<Duration>,
    },
}

/// The owned slice of an `HttpTransport` a detached GET-stream task needs. It
/// captures the session/protocol version negotiated at `initialize` (fixed for
/// the transport's life) and reads the OAuth bearer cell live, so a token
/// rotated by a concurrent refresh is picked up on the next reconnect.
struct ServerStream {
    client: reqwest::Client,
    url: String,
    base_headers: HeaderMap,
    oauth_bearer: Option<SharedBearer>,
    bearer_policy: BearerPolicy,
    desktop_guard: Option<NativeDispatchGuard>,
    reset_on_bearer_rejection: bool,
    session_id: Option<String>,
    protocol_version: Option<String>,
    name: String,
    sink: Arc<dyn ServerMessageSink>,
}

impl ServerStream {
    /// Reconnect backoff bounds. A productive connection resets to the base; an
    /// immediately-closing one ramps to the cap, bounding a broken server to one
    /// reconnect per `BACKOFF_MAX` rather than a hot loop.
    const BACKOFF_BASE: Duration = Duration::from_secs(1);
    const BACKOFF_MAX: Duration = Duration::from_secs(30);
    /// Floor for a server-sent `retry:` hint, so a `retry: 0` cannot turn the
    /// reconnect into a hot loop while still honoring sub-second requests.
    const RETRY_MIN: Duration = Duration::from_millis(250);
    /// A connection open at least this long counts as healthy even if it
    /// delivered no events (an idle but live stream).
    const HEALTHY_AFTER: Duration = Duration::from_secs(5);

    async fn run(self) {
        let mut last_event_id: Option<String> = None;
        let mut backoff = Self::BACKOFF_BASE;
        // A server-sent `retry:` sets the reconnection time until the server
        // updates it (SSE processing model), so it persists across reconnects
        // rather than applying only to the stream that carried it.
        let mut retry_hint: Option<Duration> = None;
        loop {
            match self.connect_once(&mut last_event_id).await {
                StreamOutcome::Unsupported => {
                    tracing::debug!(
                        server = %self.name,
                        "MCP server offers no server-initiated SSE stream (HTTP 405); not reconnecting"
                    );
                    return;
                }
                StreamOutcome::Fatal(reason) => {
                    tracing::debug!(
                        server = %self.name,
                        reason,
                        "MCP server-initiated stream stopped"
                    );
                    return;
                }
                StreamOutcome::Disconnected {
                    productive,
                    reason,
                    retry_after,
                } => {
                    if productive {
                        backoff = Self::BACKOFF_BASE;
                    }
                    if let Some(hint) = retry_after {
                        retry_hint = Some(hint.clamp(Self::RETRY_MIN, Self::BACKOFF_MAX));
                    }
                    // A remembered server `retry:` governs the delay; otherwise
                    // local backoff applies and ramps when unproductive.
                    let delay = retry_hint.unwrap_or(backoff);
                    tracing::debug!(
                        server = %self.name,
                        reason,
                        resuming = last_event_id.is_some(),
                        delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                        "MCP server-initiated stream dropped; reconnecting"
                    );
                    phoenix_time::timer::sleep(delay).await;
                    if !productive && retry_hint.is_none() {
                        backoff = (backoff * 2).min(Self::BACKOFF_MAX);
                    }
                }
            }
        }
    }

    /// Open the GET stream once and pump its events into the sink until it
    /// drops. Updates `last_event_id` as `id:` fields arrive so the caller
    /// resumes from the right point (REQ-MCP-006).
    async fn connect_once(&self, last_event_id: &mut Option<String>) -> StreamOutcome {
        let response = match self.open(last_event_id.as_deref()).await {
            Ok(response) => response,
            Err(reason) => {
                return StreamOutcome::Disconnected {
                    productive: false,
                    reason,
                    retry_after: None,
                };
            }
        };
        if let Some(outcome) = self.classify_stream_status(response.status()) {
            return outcome;
        }
        // A 2xx that is not `text/event-stream` (a JSON/HTML health page, a
        // 204) carries no stream: framing it yields no events and `pump` would
        // return at once, spinning a reconnect loop. The endpoint offers no
        // server-initiated stream, so stop like a 405 (REQ-MCP-006).
        if !is_event_stream(&response) {
            return StreamOutcome::Unsupported;
        }
        self.pump(response, last_event_id).await
    }

    /// Build and send the GET, attaching auth, session, protocol-version, and
    /// the resume cursor. Returns the open response or a display reason.
    async fn open(&self, resume_from: Option<&str>) -> Result<reqwest::Response, String> {
        let mut builder = self
            .client
            .get(&self.url)
            .headers(self.base_headers.clone())
            .header(ACCEPT, ACCEPT_EVENT_STREAM);
        let sent = checked_bearer_snapshot(self.oauth_bearer.as_ref())
            .map_err(|error| error.to_string())?;
        let header = sent
            .as_ref()
            .and_then(|bearer| token_header(bearer, self.bearer_policy));
        if self.bearer_policy.requires_bearer()
            && (header.is_none()
                || sent
                    .as_ref()
                    .is_none_or(|bearer| bearer.rejected || !bearer.is_unexpired()))
        {
            if let Some(bearer) = &sent {
                self.sink.on_oauth_session_reset(bearer.generation);
            } else {
                self.sink.on_session_reset();
            }
            return Err("required MCP OAuth bearer is unavailable".to_owned());
        }
        let authenticated = header.is_some();
        if let Some(header) = header {
            builder = builder.header(AUTHORIZATION, header);
        }
        if let Some(session_id) = &self.session_id {
            builder = builder.header(MCP_SESSION_ID, session_id.as_str());
        }
        if let Some(version) = &self.protocol_version {
            builder = builder.header(MCP_PROTOCOL_VERSION, version.as_str());
        }
        // Resume past the last delivered event so the server can replay what
        // was missed across the drop (REQ-MCP-006).
        if let Some(resume) = resume_from {
            if let Ok(value) = HeaderValue::from_str(resume) {
                builder = builder.header(LAST_EVENT_ID, value);
            }
        }
        let request = builder
            .build()
            .map_err(|e| format!("GET stream request failed: {}", e.without_url()))?;
        let endpoint = request.url().clone();
        if let Some(guard) = &self.desktop_guard {
            if sent
                .as_ref()
                .is_none_or(|bearer| bearer.grant_id != guard.grant_id())
                || !guard.is_current().await
            {
                return Err(
                    "pinned Gmail Desktop stream authorization is no longer current".into(),
                );
            }
        }
        check_request_bearer(
            self.oauth_bearer.as_ref(),
            sent.as_ref(),
            self.bearer_policy,
            false,
        )
        .map_err(|error| error.to_string())?;
        let response = self
            .client
            .execute(request)
            .await
            .map_err(|e| format!("GET stream request failed: {}", e.without_url()))?;
        if authenticated
            && response.status() == reqwest::StatusCode::UNAUTHORIZED
            && response.url() == &endpoint
        {
            let newly_rejected = mark_rejected(self.oauth_bearer.as_ref(), sent.as_ref());
            if newly_rejected && self.reset_on_bearer_rejection {
                if let Some(bearer) = &sent {
                    self.sink.on_oauth_session_reset(bearer.generation);
                }
            }
        }
        Ok(response)
    }

    /// Map a GET-stream response status to a terminal outcome, or `None` to
    /// proceed reading the stream body.
    fn classify_stream_status(&self, status: reqwest::StatusCode) -> Option<StreamOutcome> {
        match status.as_u16() {
            // A session-bearing 404 means the session is gone: signal the
            // protocol layer so its owner re-establishes (new session + fresh
            // GET stream) rather than leaving the server
            // `ready` on a dead session (REQ-MCP-005); a re-GET on the dead
            // session would only 404 again.
            404 if self.session_id.is_some() => {
                self.sink.on_session_reset();
                Some(StreamOutcome::Fatal(
                    "GET stream session expired (HTTP 404)".to_string(),
                ))
            }
            // No stream offered here: 405 (method not allowed) or a 404 on a
            // stateless server. Stop without reconnecting.
            404 | 405 => Some(StreamOutcome::Unsupported),
            // A current token may be rotated by a concurrent refresh, so
            // reconnect and re-read the shared cell. With no token in hand
            // (a no-auth server, or one that never authorized) there is nothing
            // to recover, so stop rather than loop on a permanent rejection --
            // the presence of the shared cell alone (`HttpAuth::None` carries
            // one) is not authorization.
            401 | 403 if self.has_bearer() => Some(StreamOutcome::Disconnected {
                productive: false,
                reason: format!("GET stream rejected with HTTP {status}"),
                retry_after: None,
            }),
            401 | 403 => Some(StreamOutcome::Fatal(format!(
                "GET stream rejected with HTTP {status}"
            ))),
            _ if !status.is_success() => Some(StreamOutcome::Disconnected {
                productive: false,
                reason: format!("GET stream returned HTTP {status}"),
                retry_after: None,
            }),
            _ => None,
        }
    }

    /// Read the open stream's SSE body, forwarding each message to the sink,
    /// until the body ends or errors. The resume cursor is taken from the
    /// framer's last-event-id buffer at the drop, so an empty/bare `id` reset
    /// clears it rather than leaving a stale cursor (REQ-MCP-006).
    async fn pump(
        &self,
        response: reqwest::Response,
        last_event_id: &mut Option<String>,
    ) -> StreamOutcome {
        let started = Instant::now();
        let mut delivered = false;
        let mut framer = SseFramer::new();
        let mut stream = response.bytes_stream();
        let reason = loop {
            match stream.next().await {
                Some(Ok(chunk)) => match framer.push(&chunk) {
                    Ok(payloads) => {
                        for data in payloads {
                            self.dispatch(&data);
                            delivered = true;
                        }
                    }
                    Err(e) => break format!("GET stream rejected: {e}"),
                },
                Some(Err(e)) => break format!("GET stream read error: {}", e.without_url()),
                None => match framer.finish() {
                    Ok(last) => {
                        if let Some(data) = last {
                            self.dispatch(&data);
                            delivered = true;
                        }
                        break "GET stream closed by server".to_string();
                    }
                    Err(e) => break format!("GET stream rejected: {e}"),
                },
            }
        };
        last_event_id.clone_from(&framer.last_id().cloned());
        StreamOutcome::Disconnected {
            productive: delivered || started.elapsed() >= Self::HEALTHY_AFTER,
            reason,
            retry_after: framer.retry(),
        }
    }

    /// Whether there is an OAuth bearer to recover, even if dispatch is suspended.
    fn has_bearer(&self) -> bool {
        self.oauth_bearer.as_ref().is_some_and(|shared| {
            shared.read().unwrap().as_ref().is_some_and(|bearer| {
                self.bearer_policy.admits(bearer)
                    && HeaderValue::from_str(&bearer.access_token).is_ok()
            })
        })
    }

    /// Forward server-initiated messages in one SSE event to the protocol
    /// layer. The MCP Streamable HTTP transport allows a JSON-RPC batch (an
    /// array) here, so an array is unpacked and each member dispatched; a bare
    /// object is dispatched directly. Only messages carrying a `method`
    /// (notifications, or server-initiated requests) belong on this stream; a
    /// stray response has no request of ours to answer.
    fn dispatch(&self, data: &str) {
        match serde_json::from_str::<Value>(data) {
            Ok(Value::Array(batch)) => batch.into_iter().for_each(|m| self.dispatch_message(m)),
            Ok(message) => self.dispatch_message(message),
            Err(e) => tracing::debug!(
                server = %self.name,
                "Invalid JSON on server-initiated stream: {e}"
            ),
        }
    }

    fn dispatch_message(&self, message: Value) {
        if message.get("method").is_some() {
            self.sink.on_message(message);
        } else {
            tracing::debug!(
                server = %self.name,
                "Ignoring non-method message on server-initiated stream"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// SSE framing
// ---------------------------------------------------------------------------

/// Incremental SSE event framer over a byte stream: yields the joined `data:`
/// payload of each event. `event:` fields and comments are ignored. Per the
/// SSE processing model the `id:` field sets a "last event id" buffer that
/// persists across events (an empty or bare `id` resets it) and the `retry:`
/// field sets the reconnection time; the server-initiated GET stream reads both
/// off the framer to resume and pace reconnects (REQ-MCP-006). The POST reply
/// path consumes only the data payloads.
pub(crate) struct SseFramer {
    splitter: LineSplitter,
    fields: SseFields,
    failed: Option<SseLimitExceeded>,
}

/// Largest single SSE line accepted from an MCP server. Generous, because a
/// JSON-RPC result (tool output, base64 content) arrives on one `data:` line.
const MAX_SSE_LINE_BYTES: usize = 64 * 1024 * 1024;

/// Largest event (all `data:` lines together) accepted from an MCP server.
const MAX_SSE_EVENT_BYTES: usize = 64 * 1024 * 1024;

/// Field state of the event being framed, plus the stream-level `id`/`retry`.
struct SseFields {
    data_lines: Vec<String>,
    invalid_utf8: bool,
    pending_bytes: usize,
    max_event_bytes: usize,
    last_id: Option<String>,
    retry: Option<Duration>,
}

impl SseFields {
    /// Apply one complete line; returns the payload if it dispatched an event.
    fn apply(&mut self, line: &[u8]) -> Result<Option<String>, SseLimitExceeded> {
        let line = String::from_utf8_lossy(line);
        self.invalid_utf8 |= matches!(line, std::borrow::Cow::Owned(_));
        if line.is_empty() {
            // An event with only empty data lines (e.g. a priming event that
            // just carries an `id`) has no JSON-RPC message to deliver.
            let payload = self
                .data_lines
                .iter()
                .any(|line| !line.is_empty())
                .then(|| self.data_lines.join("\n"));
            self.data_lines.clear();
            self.pending_bytes = 0;
            return Ok(payload);
        }
        // A line with no colon is a field name with an empty value.
        let (name, value) = line.split_once(':').unwrap_or((&line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match name {
            "data" => {
                self.pending_bytes = self.pending_bytes.saturating_add(value.len());
                if self.pending_bytes > self.max_event_bytes {
                    self.data_lines = Vec::new();
                    self.pending_bytes = 0;
                    return Err(SseLimitExceeded::Event {
                        limit: self.max_event_bytes,
                    });
                }
                self.data_lines.push(value.to_string());
            }
            // The `id` field sets the persistent last event id. An empty value
            // resets it so the next reconnect omits Last-Event-ID; a NUL value
            // is ignored per the SSE spec.
            "id" if !value.contains('\0') => {
                self.last_id = (!value.is_empty()).then(|| value.to_string());
            }
            // A `retry:` value is the reconnection time in integer
            // milliseconds; a non-integer value is ignored.
            "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                if let Ok(ms) = value.parse::<u64>() {
                    self.retry = Some(Duration::from_millis(ms));
                }
            }
            _ => {}
        }
        Ok(None)
    }
}

impl SseFramer {
    fn new() -> Self {
        Self::with_limits(MAX_SSE_LINE_BYTES, MAX_SSE_EVENT_BYTES)
    }

    pub(crate) fn with_limits(max_line_bytes: usize, max_event_bytes: usize) -> Self {
        Self {
            splitter: LineSplitter::with_limit(max_line_bytes),
            fields: SseFields {
                data_lines: Vec::new(),
                invalid_utf8: false,
                pending_bytes: 0,
                max_event_bytes,
                last_id: None,
                retry: None,
            },
            failed: None,
        }
    }

    pub(crate) fn has_unterminated_data(&self) -> bool {
        self.splitter.buffered_len() != 0 || !self.fields.data_lines.is_empty()
    }

    pub(crate) fn invalid_utf8(&self) -> bool {
        self.fields.invalid_utf8
    }

    fn last_id(&self) -> Option<&String> {
        self.fields.last_id.as_ref()
    }

    fn retry(&self) -> Option<Duration> {
        self.fields.retry
    }

    fn fail(&mut self, error: SseLimitExceeded) -> SseLimitExceeded {
        self.failed = Some(error);
        self.fields.data_lines = Vec::new();
        self.fields.pending_bytes = 0;
        error
    }

    /// Feed a chunk; returns the data payloads of the events completed by it.
    ///
    /// # Errors
    /// [`SseLimitExceeded`] when a line or event outgrows its cap; every later
    /// call returns the same error.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, SseLimitExceeded> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let mut events = Vec::new();
        let mut event_error = None;
        let fields = &mut self.fields;
        let split = self.splitter.push(chunk, |line| {
            if event_error.is_some() {
                return;
            }
            match fields.apply(line) {
                Ok(Some(event)) => events.push(event),
                Ok(None) => {}
                Err(error) => event_error = Some(error),
            }
        });
        match event_error.map_or(split, Err) {
            Ok(()) => Ok(events),
            Err(error) => Err(self.fail(error)),
        }
    }

    /// Flush a final event not terminated by a blank line before EOF. EOF
    /// acts as the missing line terminator too: a server may close the
    /// response immediately after the last `data:` line, without a trailing
    /// newline, and that line must not be lost.
    ///
    /// # Errors
    /// The cap error if the framer already failed or the final line overflows
    /// the event cap.
    fn finish(&mut self) -> Result<Option<String>, SseLimitExceeded> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if let Some(line) = self.splitter.take_partial() {
            self.fields.apply(&line).map_err(|e| self.fail(e))?;
        }
        self.fields.apply(b"").map_err(|e| self.fail(e))
    }
}

#[cfg(test)]
impl SseFramer {
    fn push_ok(&mut self, chunk: &[u8]) -> Vec<String> {
        self.push(chunk).expect("limits not exceeded")
    }
}

#[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
fn fixture_checked_transport_url(url: &str, policy: BearerPolicy) -> Result<String, String> {
    if matches!(policy, BearerPolicy::GmailDesktop(_)) {
        if let Some(endpoint) = gmail_desktop::fixture_url(url) {
            return Ok(endpoint.to_string());
        }
    } else {
        gmail_desktop::reject_non_desktop_fixture_http()?;
    }
    Ok(url.to_owned())
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static DESKTOP_TEST_RESOURCE: String;
}

#[cfg(test)]
fn synthetic_transport_url(url: &str, policy: BearerPolicy) -> Result<String, String> {
    match (policy, DESKTOP_TEST_RESOURCE.try_with(Clone::clone)) {
        (BearerPolicy::GmailDesktop(_), Ok(endpoint)) => {
            Ok(crate::oauth::gmail_desktop_test_url(&endpoint).to_string())
        }
        (BearerPolicy::GmailDesktop(_), Err(_)) => {
            Err("Gmail Desktop transport tests must provide a synthetic endpoint".to_owned())
        }
        (BearerPolicy::Optional | BearerPolicy::Required, Ok(_)) => {
            Err("Desktop test resource requires the canonical Desktop route".to_owned())
        }
        (BearerPolicy::Optional | BearerPolicy::Required, Err(_)) => Ok(url.to_owned()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::OAuthBearer;
    use crate::{
        server_handle, McpClientManager, McpConnState, McpServerConfig, DEFAULT_TOOL_CALL_TIMEOUT,
    };
    use std::collections::VecDeque;
    use std::fmt::Write as _;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{watch, RwLock};
    use tokio_util::sync::CancellationToken;

    // -----------------------------------------------------------------------
    // Minimal scripted HTTP/1.1 server: records requests, replays canned
    // responses in order. Hand-rolled so the tests exercise reqwest against
    // real sockets without an HTTP-server dependency in this crate.
    // -----------------------------------------------------------------------

    #[derive(Debug)]
    struct RecordedRequest {
        request_line: String,
        headers: HashMap<String, String>,
        body: String,
    }

    impl RecordedRequest {
        fn http_method(&self) -> &str {
            self.request_line.split(' ').next().unwrap_or("")
        }

        fn path(&self) -> &str {
            let target = self.request_line.split(' ').nth(1).unwrap_or("");
            target.split('?').next().unwrap_or("")
        }

        fn rpc_method(&self) -> String {
            serde_json::from_str::<Value>(&self.body)
                .ok()
                .and_then(|v| v.get("method").and_then(|m| m.as_str()).map(String::from))
                .unwrap_or_default()
        }

        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).map(String::as_str)
        }
    }

    #[derive(Clone)]
    struct CannedResponse {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
        /// Sleep before responding -- lets a test order concurrent exchanges.
        delay_ms: u64,
        /// When set, the body is built by echoing the request's JSON-RPC id,
        /// for exchanges whose request id depends on scheduling order.
        echo_result: Option<Value>,
    }

    fn json_response(id: u64, result: &Value, headers: &[(&str, &str)]) -> CannedResponse {
        let mut all = vec![("content-type".to_string(), "application/json".to_string())];
        all.extend(
            headers
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string())),
        );
        CannedResponse {
            status: 200,
            headers: all,
            body: serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
            delay_ms: 0,
            echo_result: None,
        }
    }

    fn echo_id_response(result: &Value) -> CannedResponse {
        CannedResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: String::new(),
            delay_ms: 0,
            echo_result: Some(result.clone()),
        }
    }

    fn accepted() -> CannedResponse {
        CannedResponse {
            status: 202,
            headers: Vec::new(),
            body: String::new(),
            delay_ms: 0,
            echo_result: None,
        }
    }

    fn sse_response(body: &str) -> CannedResponse {
        CannedResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "text/event-stream".to_string())],
            body: body.to_string(),
            delay_ms: 0,
            echo_result: None,
        }
    }

    fn status_response(status: u16, headers: &[(&str, &str)]) -> CannedResponse {
        CannedResponse {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            body: String::new(),
            delay_ms: 0,
            echo_result: None,
        }
    }

    /// Ack for the session DELETE that re-establish sends while tearing
    /// down a session-bearing transport.
    fn delete_ack() -> CannedResponse {
        status_response(200, &[])
    }

    fn delayed(mut response: CannedResponse, delay_ms: u64) -> CannedResponse {
        response.delay_ms = delay_ms;
        response
    }

    /// Path-routed responses: a queue per path, consumed in order with the
    /// final entry replayed indefinitely. Lets one scripted server carry the
    /// OAuth endpoints (metadata, registration, token) alongside the
    /// in-order /mcp queue, which keeps serving any unrouted path.
    #[derive(Default)]
    struct ResponseRoutes {
        paths: Mutex<HashMap<String, VecDeque<CannedResponse>>>,
        delete_bearer: Mutex<Option<String>>,
        token_gate: Mutex<
            Option<(
                tokio::sync::mpsc::UnboundedSender<()>,
                Arc<tokio::sync::Semaphore>,
            )>,
        >,
        initialize_gate: Mutex<
            Option<(
                tokio::sync::mpsc::UnboundedSender<()>,
                Arc<tokio::sync::Semaphore>,
            )>,
        >,
        tools_list_gate: Mutex<
            Option<(
                tokio::sync::mpsc::UnboundedSender<()>,
                Arc<tokio::sync::Semaphore>,
            )>,
        >,
        tool_call_gate: Mutex<
            Option<(
                tokio::sync::mpsc::UnboundedSender<()>,
                Arc<tokio::sync::Semaphore>,
            )>,
        >,
    }

    type RouteMap = Arc<ResponseRoutes>;

    pub(crate) struct TestServer {
        pub(crate) url: String,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        responses: Arc<Mutex<VecDeque<CannedResponse>>>,
        routes: RouteMap,
        /// The server-initiated GET stream is a channel of its own: GETs are
        /// logged and answered separately from the POST queue so a transport's
        /// background stream (REQ-MCP-006) neither steals a POST's canned reply
        /// nor inflates the POST request count an assertion checks. Unconfigured,
        /// a GET gets 405 (the spec's "no stream offered"), which parks the
        /// stream task without disturbing a POST-only test.
        get_requests: Arc<Mutex<Vec<RecordedRequest>>>,
        request_count: watch::Sender<usize>,
        get_responses: Arc<Mutex<VecDeque<CannedResponse>>>,
        accept_task: tokio::task::JoinHandle<()>,
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.accept_task.abort();
        }
    }

    impl TestServer {
        async fn start(responses: Vec<CannedResponse>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
            let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::default();
            let responses: Arc<Mutex<VecDeque<CannedResponse>>> =
                Arc::new(Mutex::new(responses.into()));
            let routes: RouteMap = Arc::default();
            let get_requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::default();
            let (request_count, _) = watch::channel(0);
            let get_responses: Arc<Mutex<VecDeque<CannedResponse>>> = Arc::default();

            let req_log = Arc::clone(&requests);
            let resp_queue = Arc::clone(&responses);
            let route_map = Arc::clone(&routes);
            let get_req_log = Arc::clone(&get_requests);
            let get_resp_queue = Arc::clone(&get_responses);
            let request_count_for_task = request_count.clone();
            let accept_task = tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(handle_connection(
                        stream,
                        Arc::clone(&req_log),
                        Arc::clone(&resp_queue),
                        Arc::clone(&route_map),
                        Arc::clone(&get_req_log),
                        request_count_for_task.clone(),
                        Arc::clone(&get_resp_queue),
                    ));
                }
            });

            Self {
                url,
                requests,
                responses,
                routes,
                get_requests,
                request_count,
                get_responses,
                accept_task,
            }
        }

        /// The server's base URL (scheme://host:port), which doubles as the
        /// authorization-server issuer in the OAuth tests.
        fn base(&self) -> String {
            self.url.trim_end_matches("/mcp").to_string()
        }

        fn push_responses(&self, responses: Vec<CannedResponse>) {
            self.responses.lock().unwrap().extend(responses);
        }

        /// Serve `response` for every request to `path`.
        fn route(&self, path: &str, response: CannedResponse) {
            self.route_seq(path, vec![response]);
        }

        /// Serve `responses` in order for requests to `path`, replaying the
        /// last one indefinitely.
        fn route_seq(&self, path: &str, responses: Vec<CannedResponse>) {
            self.routes
                .paths
                .lock()
                .unwrap()
                .insert(path.to_string(), responses.into());
        }

        pub(crate) fn recorded(&self) -> Vec<(String, String)> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|r| (r.http_method().to_string(), r.rpc_method()))
                .collect()
        }

        /// Recorded requests whose path matches, as (method, body) pairs.
        pub(crate) fn recorded_for_path(&self, path: &str) -> Vec<(String, String)> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.path() == path)
                .map(|r| (r.http_method().to_string(), r.body.clone()))
                .collect()
        }

        /// Serve `responses` in order for server-initiated GET stream requests,
        /// replaying the last one indefinitely. Each is sent as the full body
        /// of one GET; the transport's stream task reconnects for the next.
        fn set_get_responses(&self, responses: Vec<CannedResponse>) {
            *self.get_responses.lock().unwrap() = responses.into();
        }

        async fn wait_for_requests(&self, count: usize) {
            let mut receiver = self.request_count.subscribe();
            phoenix_time::timer::timeout(Duration::from_secs(5), async {
                while *receiver.borrow_and_update() < count {
                    receiver.changed().await.expect("test server still running");
                }
            })
            .await
            .expect("expected request count reached");
        }

        /// The GET stream requests recorded so far.
        fn get_recorded(&self) -> Vec<RecordedRequest> {
            std::mem::take(&mut *self.get_requests.lock().unwrap())
        }
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    /// Pick the canned response for one parsed request and log it on the right
    /// channel. A GET to the MCP endpoint -- whatever its path -- is the
    /// server-initiated stream (REQ-MCP-006), answered from its own queue
    /// (default 405) so it never touches the POST queue, routes, or request
    /// log; explicitly routed OAuth metadata stays on the ordinary request log.
    #[allow(clippy::too_many_arguments)]
    fn select_response(
        method: &str,
        path: &str,
        recorded: RecordedRequest,
        requests: &Mutex<Vec<RecordedRequest>>,
        responses: &Mutex<VecDeque<CannedResponse>>,
        routes: &RouteMap,
        get_requests: &Mutex<Vec<RecordedRequest>>,
        request_count: &watch::Sender<usize>,
        get_responses: &Mutex<VecDeque<CannedResponse>>,
    ) -> CannedResponse {
        request_count.send_modify(|count| *count += 1);
        if method == "GET"
            && !path.starts_with("/.well-known")
            && !routes.paths.lock().unwrap().contains_key(path)
        {
            get_requests.lock().unwrap().push(recorded);
            let mut queue = get_responses.lock().unwrap();
            let picked = if queue.len() > 1 {
                queue.pop_front()
            } else {
                queue.front().cloned()
            };
            return picked.unwrap_or_else(|| status_response(405, &[]));
        }
        let rejected_delete = method == "DELETE"
            && routes
                .delete_bearer
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|expected| {
                    recorded.header("authorization") != Some(expected.as_str())
                });
        requests.lock().unwrap().push(recorded);
        if rejected_delete {
            return status_response(401, &[]);
        }
        let path_response = {
            let mut routes = routes.paths.lock().unwrap();
            match routes.get_mut(path) {
                Some(queue) if queue.len() > 1 => queue.pop_front(),
                Some(queue) => queue.front().cloned(),
                None => None,
            }
        };
        path_response.unwrap_or_else(|| {
            responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(CannedResponse {
                    status: 500,
                    headers: Vec::new(),
                    body: String::new(),
                    delay_ms: 0,
                    echo_result: None,
                })
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn handle_connection(
        mut stream: TcpStream,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        responses: Arc<Mutex<VecDeque<CannedResponse>>>,
        routes: RouteMap,
        get_requests: Arc<Mutex<Vec<RecordedRequest>>>,
        request_count: watch::Sender<usize>,
        get_responses: Arc<Mutex<VecDeque<CannedResponse>>>,
    ) {
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let head_end = loop {
                if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                    break pos;
                }
                let mut chunk = [0u8; 4096];
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            };

            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let mut lines = head.lines();
            let request_line = lines.next().unwrap_or_default().to_string();
            let mut headers = HashMap::new();
            for line in lines {
                if let Some((key, value)) = line.split_once(':') {
                    headers.insert(key.trim().to_ascii_lowercase(), value.trim().to_string());
                }
            }
            let content_length: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let body_start = head_end + 4;
            while buf.len() < body_start + content_length {
                let mut chunk = [0u8; 4096];
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
            let body =
                String::from_utf8_lossy(&buf[body_start..body_start + content_length]).to_string();
            buf.drain(..body_start + content_length);

            let request_id = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| v.get("id").cloned());
            let method = request_line.split(' ').next().unwrap_or("").to_string();
            let path = request_line
                .split(' ')
                .nth(1)
                .unwrap_or("")
                .split('?')
                .next()
                .unwrap_or("")
                .to_string();
            let recorded = RecordedRequest {
                request_line,
                headers,
                body,
            };

            let initializing = recorded.rpc_method() == "initialize";
            let listing_tools = recorded.rpc_method() == "tools/list";
            let calling_tool = recorded.rpc_method() == "tools/call";
            let response = select_response(
                &method,
                &path,
                recorded,
                &requests,
                &responses,
                &routes,
                &get_requests,
                &request_count,
                &get_responses,
            );
            let gate = if path == "/token" {
                routes.token_gate.lock().unwrap().take()
            } else if initializing {
                routes.initialize_gate.lock().unwrap().take()
            } else if listing_tools {
                routes.tools_list_gate.lock().unwrap().take()
            } else if calling_tool {
                routes.tool_call_gate.lock().unwrap().take()
            } else {
                None
            };
            if let Some((started, release)) = gate {
                started.send(()).unwrap();
                release.acquire().await.unwrap().forget();
            }
            if response.delay_ms > 0 {
                // test-timing-allow: scripted HTTP response latency drives recovery/timeout behavior
                phoenix_time::timer::sleep(Duration::from_millis(response.delay_ms)).await;
            }
            let response_body = match &response.echo_result {
                Some(result) => serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request_id.unwrap_or(Value::Null),
                    "result": result,
                })
                .to_string(),
                None => response.body.clone(),
            };
            let mut out = format!("HTTP/1.1 {} Test\r\n", response.status);
            for (key, value) in &response.headers {
                let _ = write!(out, "{key}: {value}\r\n");
            }
            let _ = write!(out, "content-length: {}\r\n\r\n", response_body.len());
            out.push_str(&response_body);
            if stream.write_all(out.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    fn http_config(url: &str, auth: HttpAuth) -> McpServerConfig {
        McpServerConfig::Http {
            url: url.to_string(),
            headers: HashMap::from([("x-org".to_string(), "acme".to_string())]),
            auth,
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        }
    }

    /// The canned handshake triple: initialize (with a session id), the
    /// notification ack, and a one-tool tools/list.
    fn handshake_responses(session_id: &str) -> Vec<CannedResponse> {
        vec![
            json_response(
                1,
                &serde_json::json!({"protocolVersion": "2025-03-26", "capabilities": {}}),
                &[("mcp-session-id", session_id)],
            ),
            accepted(),
            json_response(
                2,
                &serde_json::json!({"tools": [
                    {"name": "report", "description": "d", "inputSchema": {"type": "object"}}
                ]}),
                &[],
            ),
        ]
    }

    pub(crate) async fn pinned_recovery_fixture() -> TestServer {
        TestServer::start(handshake_responses("recovered")).await
    }

    pub(crate) async fn pinned_rejected_refresh_fixture() -> TestServer {
        let server = TestServer::start(vec![]).await;
        let mut rejection = json_doc(&serde_json::json!({"error": "invalid_grant"}));
        rejection.status = 400;
        server.route("/token", rejection);
        server
    }

    async fn connect_http(server: &TestServer, auth: HttpAuth) -> Result<crate::McpServer, String> {
        McpClientManager::connect_one(
            "remote",
            &http_config(&server.url, auth),
            Arc::new(RwLock::new(HashMap::new())),
            Arc::default(),
            crate::OAuthHandshakeAction::Refresh,
            None,
        )
        .await
        .map_err(|failure| failure.message)
    }

    #[cfg(unix)]
    fn synthetic_desktop_transport(
        server: &TestServer,
        canonical: &str,
        auth: &HttpAuth,
        bearer: &SharedBearer,
        sink: &Arc<dyn ServerMessageSink>,
    ) -> HttpTransport {
        let connect = |url| {
            HttpTransport::connect(
                "gmail",
                url,
                &HashMap::new(),
                auth,
                bearer.clone(),
                sink.clone(),
            )
        };
        assert!(
            connect(canonical).is_err(),
            "missing synthetic route must not fall back to the provider"
        );
        DESKTOP_TEST_RESOURCE.sync_scope(server.url.clone(), || {
            assert!(
                connect(&server.url).is_err(),
                "unrelated destinations are rejected"
            );
            connect(canonical).unwrap()
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gmail_desktop_transport_refuses_stale_or_ordinary_bearers() {
        let (dir, config, desktop) = crate::gmail_desktop::tests::bound_bearer_fixture().await;
        let McpServerConfig::Http { auth, url, .. } = config else {
            panic!("fixture uses HTTP");
        };
        let redirected = TestServer::start(vec![]).await;
        let redirect = status_response(307, &[("location", &redirected.url)]);
        let server = TestServer::start(vec![
            echo_id_response(&serde_json::json!({"tools": []})),
            accepted(),
            redirect.clone(),
        ])
        .await;
        let cell: SharedBearer = Arc::default();
        *cell.write().unwrap() = Some(desktop);
        let sink = discard_sink();
        let connect = || synthetic_desktop_transport(&server, &url, &auth, &cell, &sink);
        let transport = connect();
        let timeout = Duration::from_secs(5);
        let params = serde_json::json!({});
        let note = serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert_eq!(
            transport
                .request("tools/list", params.clone(), timeout, sink.as_ref())
                .await
                .unwrap(),
            serde_json::json!({"tools": []})
        );
        transport.notify(&note).await.unwrap();
        assert!(transport
            .request("tools/list", params.clone(), timeout, sink.as_ref())
            .await
            .is_err());
        assert!(redirected.recorded().is_empty());
        let stream = transport.server_stream();
        assert_eq!(stream.open(None).await.unwrap().status().as_u16(), 405);
        let get = server.get_recorded();
        assert_eq!(get.len(), 1);
        assert_eq!(get[0].header("authorization"), Some("Bearer old-access"));
        {
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.len(), 3);
            assert!(requests
                .iter()
                .all(|r| r.header("authorization") == Some("Bearer old-access")));
        }

        std::fs::remove_file(dir.path().join("gmail-desktop-client.json")).unwrap();
        for replacement in [
            None,
            Some(OAuthBearer::expiring(
                "ordinary".into(),
                crate::McpOAuthGrantId::generate(),
                i64::MAX,
            )),
        ] {
            if replacement.is_some() {
                *cell.write().unwrap() = replacement;
            }
            assert!(matches!(
                transport
                    .request("tools/list", params.clone(), timeout, sink.as_ref())
                    .await,
                Err(TransportError::Unauthorized { .. })
            ));
            assert!(matches!(
                transport.notify(&note).await,
                Err(TransportError::Unauthorized { .. })
            ));
            assert!(stream.open(None).await.is_err());
            let retiring = connect();
            *retiring.session_id.lock().unwrap() = Some("still-local".into());
            retiring.shutdown().await.unwrap();
            assert_eq!(server.recorded().len(), 3);
        }
        assert_eq!(
            server.recorded().len(),
            3,
            "neither retry, notification nor DELETE reached the server"
        );
        assert!(
            server.get_recorded().is_empty(),
            "SSE reconnect did not reach the server"
        );
    }

    #[tokio::test]
    async fn bound_request_and_notification_reject_rotation_during_authorization() {
        let server = TestServer::start(vec![accepted()]).await;
        let grant = crate::McpOAuthGrantId::generate();
        let shared: crate::SharedBearer = Arc::default();
        let mut transport = HttpTransport::connect(
            "remote",
            &server.url,
            &HashMap::new(),
            &HttpAuth::None,
            shared.clone(),
            discard_sink(),
        )
        .unwrap();
        let guard = NativeDispatchGuard {
            grant,
            verify: Arc::new({
                let shared = shared.clone();
                move || {
                    let shared = shared.clone();
                    Box::pin(async move {
                        let mut current = shared.write().unwrap();
                        let installed = current.as_mut().unwrap();
                        installed.access_token = "synthetic-next".into();
                        installed.generation += 1;
                        Ok(true)
                    })
                }
            }),
        };
        *shared.write().unwrap() = Some(OAuthBearer::new("synthetic-first".into(), grant));
        let result = transport
            .request_bound(
                "tools/list",
                serde_json::json!({}),
                Duration::from_secs(2),
                discard_sink().as_ref(),
                &guard,
            )
            .await;
        assert!(matches!(result, Err(TransportError::NotDispatched(_))));
        let result = transport
            .notify_bound(
                &serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                &guard,
            )
            .await;
        assert!(matches!(result, Err(TransportError::NotDispatched(_))));
        assert_eq!(shared.read().unwrap().as_ref().unwrap().generation, 2);
        assert!(server.recorded().is_empty());
        let stable = NativeDispatchGuard {
            grant,
            verify: Arc::new(|| Box::pin(async { Ok(true) })),
        };
        transport
            .notify_bound(
                &serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                &stable,
            )
            .await
            .unwrap();
        assert_eq!(server.recorded().len(), 1);
        assert_eq!(
            server.requests.lock().unwrap()[0].header("authorization"),
            Some("Bearer synthetic-next")
        );

        transport.bearer_policy = BearerPolicy::Required;
        shared.write().unwrap().as_mut().unwrap().expires_at =
            Some(crate::oauth::now_unix() + 3600);
        let concurrent_rejection = NativeDispatchGuard {
            grant,
            verify: Arc::new({
                let shared = shared.clone();
                move || {
                    let shared = shared.clone();
                    Box::pin(async move {
                        shared.write().unwrap().as_mut().unwrap().rejected = true;
                        Ok(true)
                    })
                }
            }),
        };
        let result = transport
            .request_bound(
                "tools/list",
                serde_json::json!({}),
                Duration::from_secs(2),
                discard_sink().as_ref(),
                &concurrent_rejection,
            )
            .await;
        assert!(matches!(result, Err(TransportError::NotDispatched(_))));
        assert_eq!(server.recorded().len(), 1);
    }

    #[tokio::test]
    async fn ordinary_http_worker_cannot_select_a_bearer_rotated_after_its_actor_admission() {
        let server = TestServer::start(vec![]).await;
        let grant = crate::McpOAuthGrantId::generate();
        let shared: crate::SharedBearer = Arc::default();
        let before_admission = OAuthBearer::new("synthetic-first".into(), grant);
        let mut rotated = OAuthBearer::new("synthetic-next".into(), grant);
        rotated.generation = 1;
        *shared.write().unwrap() = Some(rotated);
        let transport = HttpTransport::connect(
            "remote",
            &server.url,
            &HashMap::new(),
            &HttpAuth::None,
            shared,
            discard_sink(),
        )
        .unwrap();
        let error = transport
            .request_admitted(
                "tools/call",
                serde_json::json!({}),
                Duration::from_secs(2),
                discard_sink().as_ref(),
                Some(&before_admission),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, TransportError::NotDispatched(_)));
        assert!(server.recorded().is_empty());
    }

    #[tokio::test]
    async fn delayed_bound_timeout_does_not_retire_rotated_transport() {
        let server = TestServer::start(vec![]).await;
        let grant = crate::McpOAuthGrantId::generate();
        let shared: crate::SharedBearer = Arc::default();
        let sent = OAuthBearer::new("synthetic-first".into(), grant);
        let mut current = OAuthBearer::new("synthetic-next".into(), grant);
        current.generation = 1;
        *shared.write().unwrap() = Some(current.clone());
        let transport = HttpTransport::connect(
            "remote",
            &server.url,
            &HashMap::new(),
            &HttpAuth::None,
            shared,
            discard_sink(),
        )
        .unwrap();
        let timeout = Err(TransportError::Timeout("synthetic timeout".into()));
        transport.observe_bound_failure(&sent, &timeout);
        assert!(transport.is_alive());
        transport.observe_bound_failure(&current, &timeout);
        assert!(!transport.is_alive());
        assert!(server.recorded().is_empty());
    }

    #[tokio::test]
    async fn request_bound_requires_current_guard_and_matching_grant_before_dispatch() {
        let server = TestServer::start(vec![]).await;
        let grant = crate::McpOAuthGrantId::generate();
        let bearer: crate::SharedBearer = Arc::default();
        *bearer.write().unwrap() = Some(OAuthBearer::new("access-token".into(), grant));
        let transport = HttpTransport::connect(
            "remote",
            &server.url,
            &HashMap::new(),
            &HttpAuth::None,
            bearer.clone(),
            discard_sink(),
        )
        .unwrap();
        let sink = discard_sink();
        let timeout = Duration::from_secs(2);

        let denied = NativeDispatchGuard {
            grant,
            verify: Arc::new(|| Box::pin(async { Ok(false) })),
        };
        let error = transport
            .request_bound(
                "tools/list",
                serde_json::json!({}),
                timeout,
                sink.as_ref(),
                &denied,
            )
            .await
            .expect_err("stale authorization must be rejected before dispatch");
        assert!(matches!(error, TransportError::NotDispatched(_)));
        assert!(server.requests.lock().unwrap().is_empty());

        let other_grant = crate::McpOAuthGrantId::generate();
        let mismatched = NativeDispatchGuard {
            grant: other_grant,
            verify: Arc::new(|| Box::pin(async { Ok(true) })),
        };
        let error = transport
            .request_bound(
                "tools/list",
                serde_json::json!({}),
                timeout,
                sink.as_ref(),
                &mismatched,
            )
            .await
            .expect_err("bearer from a different saved grant must not dispatch");
        assert!(matches!(error, TransportError::NotDispatched(_)));
        assert!(server.requests.lock().unwrap().is_empty());

        server.push_responses(vec![echo_id_response(&serde_json::json!({"tools": []}))]);
        let current = NativeDispatchGuard {
            grant,
            verify: Arc::new(|| Box::pin(async { Ok(true) })),
        };
        let result = transport
            .request_bound(
                "tools/list",
                serde_json::json!({}),
                timeout,
                sink.as_ref(),
                &current,
            )
            .await
            .expect("current matching grant is dispatched");
        assert_eq!(result, serde_json::json!({"tools": []}));
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].header("authorization"),
            Some("Bearer access-token")
        );
        assert_eq!(requests[0].rpc_method(), "tools/list");
    }

    #[tokio::test]
    async fn ordinary_requests_keep_redirect_policy_on_a_pinned_session() {
        let server = TestServer::start(handshake_responses("recovered")).await;
        let grant = crate::McpOAuthGrantId::generate();
        let bearer: crate::SharedBearer = Arc::default();
        *bearer.write().unwrap() = Some(OAuthBearer::new("access-token".into(), grant));
        let guard = NativeDispatchGuard {
            grant,
            verify: Arc::new(|| Box::pin(async { Ok(true) })),
        };
        let mcp = crate::McpServer::connect_with_routing(
            "remote",
            http_config(&server.url, HttpAuth::None),
            Arc::default(),
            bearer,
            crate::HttpRouting::Pinned(guard.clone()),
        )
        .await
        .unwrap();
        mcp.handshake_guarded(Some(&guard)).await.unwrap();

        let redirect = status_response(307, &[("location", "/redirected")]);
        server.push_responses(vec![redirect.clone(), redirect.clone(), redirect]);
        server.route_seq(
            "/redirected",
            vec![
                echo_id_response(&serde_json::json!({"tools": []})),
                status_response(401, &[]),
            ],
        );
        assert!(mcp
            .list_tools_for(crate::ToolListing::Native(&guard))
            .await
            .is_err());
        assert!(server.recorded_for_path("/redirected").is_empty());
        assert!(mcp.list_tools().await.unwrap().is_empty());
        assert!(mcp.list_tools().await.is_err());
        assert_eq!(server.recorded_for_path("/redirected").len(), 2);
        assert_eq!(mcp.installed_grant(), Some(grant));

        server.set_get_responses(vec![
            status_response(307, &[("location", "/stream")]),
            sse_response(concat!(
                "id: 7\n",
                "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
            )),
            status_response(405, &[]),
        ]);
        let before_publication = server.recorded().len();
        mcp.transport.on_published();
        // Open, redirected stream, then resume after consuming the notification.
        server.wait_for_requests(before_publication + 3).await;
        assert!(mcp.tools_changed.load(Ordering::Acquire));
        let requests = server.get_recorded();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].path(), "/mcp");
        assert_eq!(requests[1].path(), "/stream");
        assert_eq!(requests[1].header("mcp-session-id"), Some("recovered"));
        assert_eq!(requests[2].header("last-event-id"), Some("7"));
    }

    #[tokio::test]
    async fn expired_required_bearer_requests_recovery_only_for_the_matching_grant() {
        let grant = crate::McpOAuthGrantId::generate();
        let bearer: crate::SharedBearer = Arc::default();
        let guard = NativeDispatchGuard {
            grant,
            verify: Arc::new(|| Box::pin(async { Ok(true) })),
        };
        *bearer.write().unwrap() = Some(OAuthBearer::expiring("fixture-token".into(), grant, 0));
        assert!(matches!(
            required_bearer(Some(&bearer), BearerPolicy::Required),
            Err(TransportError::Unauthorized { .. })
        ));
        assert!(matches!(
            guarded_bearer(Some(&bearer), &guard, BearerPolicy::Required).await,
            Err(TransportError::Unauthorized { .. })
        ));
        assert!(
            guarded_bearer(Some(&bearer), &guard, BearerPolicy::Optional)
                .await
                .is_ok()
        );
        *bearer.write().unwrap() = Some(OAuthBearer::expiring(
            "fixture-token".into(),
            crate::McpOAuthGrantId::generate(),
            i64::MAX,
        ));
        assert!(matches!(
            guarded_bearer(Some(&bearer), &guard, BearerPolicy::Required).await,
            Err(TransportError::NotDispatched(_))
        ));
    }

    #[tokio::test]
    async fn only_ordinary_teardown_of_a_published_pinned_session_deletes_remotely() {
        for (published, ordinary_shutdown, expected_deletes) in
            [(false, true, 0), (true, false, 0), (true, true, 1)]
        {
            let server = TestServer::start(handshake_responses("recovered")).await;
            let grant = crate::McpOAuthGrantId::generate();
            let bearer: crate::SharedBearer = Arc::default();
            *bearer.write().unwrap() = Some(OAuthBearer::new("access-token".into(), grant));
            let guard = NativeDispatchGuard {
                grant,
                verify: Arc::new(|| Box::pin(async { Ok(true) })),
            };
            let mcp = crate::McpServer::connect_with_routing(
                "remote",
                http_config(&server.url, HttpAuth::None),
                Arc::default(),
                bearer,
                crate::HttpRouting::Pinned(guard.clone()),
            )
            .await
            .unwrap();
            mcp.handshake_guarded(Some(&guard)).await.unwrap();
            server.push_responses(vec![status_response(307, &[("location", "/other")])]);
            if published {
                mcp.transport.on_published();
            }
            if ordinary_shutdown {
                mcp.terminate().await.unwrap();
            } else {
                mcp.transport.shutdown_pinned().await.unwrap();
            }
            mcp.terminate().await.unwrap();
            let requests = server.requests.lock().unwrap();
            let deletes: Vec<_> = requests
                .iter()
                .filter(|request| request.http_method() == "DELETE")
                .collect();
            assert_eq!(deletes.len(), expected_deletes);
            if let Some(request) = deletes.first() {
                assert_eq!(request.path(), "/mcp");
                assert_eq!(request.header("mcp-session-id"), Some("recovered"));
                assert_eq!(request.header("authorization"), Some("Bearer access-token"));
            }
        }
    }

    #[tokio::test]
    async fn pinned_refresh_redirect_is_not_a_grant_rejection() {
        let server = TestServer::start(vec![]).await;
        server.route(
            "/token",
            status_response(307, &[("location", "/other-token")]),
        );
        let registration = crate::oauth::OAuthRegistrationRecord {
            auth_server: server.base(),
            client_id: "fixture-client".into(),
            client_secret: None,
            token_endpoint_auth_method: "none".into(),
            redirect_uri: None,
        };
        let Err(error) = crate::oauth::refresh_grant(
            &crate::oauth::pinned_oauth_http_client().unwrap(),
            &format!("{}/token", server.base()),
            &registration,
            "fixture-refresh",
            &server.base(),
        )
        .await
        else {
            panic!("a redirect is not a token response");
        };
        assert!(matches!(
            error,
            crate::oauth::OAuthRequestError::Permanent(_)
        ));
        assert_eq!(server.recorded_for_path("/token").len(), 1);
        assert!(server.recorded_for_path("/other-token").is_empty());
    }

    #[tokio::test]
    async fn http_initialize_negotiates_session_and_protocol_version() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");

        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);

        // initialize: advertises both response framings and a Streamable
        // HTTP protocol revision, no session yet.
        assert_eq!(requests[0].rpc_method(), "initialize");
        assert_eq!(
            requests[0].header("accept"),
            Some("application/json, text/event-stream")
        );
        assert_eq!(requests[0].header("mcp-session-id"), None);
        assert_eq!(requests[0].header("x-org"), Some("acme"));
        let init_body: Value = serde_json::from_str(&requests[0].body).expect("json body");
        assert_eq!(
            init_body
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str),
            Some("2025-03-26"),
            "HTTP must not advertise the stdio-era HTTP+SSE revision"
        );

        // Every request after initialize echoes the session id and the
        // negotiated protocol version.
        for request in &requests[1..] {
            assert_eq!(request.header("mcp-session-id"), Some("sess-1"));
            assert_eq!(request.header("mcp-protocol-version"), Some("2025-03-26"));
        }
        assert_eq!(requests[1].rpc_method(), "notifications/initialized");
        assert_eq!(requests[2].rpc_method(), "tools/list");
    }

    #[tokio::test]
    async fn http_call_tool_parses_sse_response_and_forwards_notifications() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");

        // ids: initialize=1, tools/list=2, tools/call=3.
        let sse_body = concat!(
            ": keepalive\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":",
            "{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n\n",
        );
        server.push_responses(vec![sse_response(sse_body)]);

        let output = mcp
            .call_tool("report", serde_json::json!({}), &CancellationToken::new())
            .await
            .expect("tools/call over SSE");

        assert_eq!(output, "hi");
        assert!(
            mcp.tools_changed.load(std::sync::atomic::Ordering::Acquire),
            "the in-stream list_changed notification must reach the protocol layer"
        );
    }

    #[tokio::test]
    async fn http_static_bearer_is_attached_to_every_request() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        connect_http(
            &server,
            HttpAuth::Static(StaticCred::Bearer("tok".to_string())),
        )
        .await
        .expect("connect");

        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        for request in requests.iter() {
            assert_eq!(request.header("authorization"), Some("Bearer tok"));
        }
    }

    #[tokio::test]
    async fn http_session_expired_404_reinitializes_and_retries() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // The call 404s (session expired), recovery re-runs the handshake
        // with a fresh session, then the retried call succeeds.
        server.push_responses(vec![status_response(404, &[]), delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        server.push_responses(vec![json_response(
            3,
            &serde_json::json!({"content": [{"type": "text", "text": "ok"}]}),
            &[],
        )]);

        let output = manager
            .call_tool("remote", "report", serde_json::json!({}))
            .await
            .expect("retried call");
        assert_eq!(output, "ok");

        let recorded = server.recorded();
        let methods: Vec<&str> = recorded.iter().map(|(_, rpc)| rpc.as_str()).collect();
        assert_eq!(
            methods,
            vec![
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call",
                "", // DELETE ending the expired session
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call",
            ]
        );
        assert_eq!(recorded[4].0, "DELETE");

        // The retried call rides the fresh session, not the expired one.
        let requests = server.requests.lock().unwrap();
        let last = requests.last().expect("requests recorded");
        assert_eq!(last.header("mcp-session-id"), Some("sess-2"));
    }

    #[tokio::test]
    async fn http_session_expiry_during_tool_refresh_reestablishes() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");
        mcp.tools_changed
            .store(true, std::sync::atomic::Ordering::Release);
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // The lazy list_changed refresh 404s (session expired); the refresh
        // path must re-establish (fresh handshake) instead of leaving the
        // server with a stale tool list.
        server.push_responses(vec![status_response(404, &[]), delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));

        let defs = manager.tool_definitions().await;
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].0, "remote");
        assert_eq!(defs[0].1.name, "report");

        let recorded = server.recorded();
        let methods: Vec<&str> = recorded.iter().map(|(_, rpc)| rpc.as_str()).collect();
        assert_eq!(
            methods,
            vec![
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/list", // the refresh that 404s
                "",           // DELETE ending the expired session
                "initialize",
                "notifications/initialized",
                "tools/list",
            ]
        );
        assert_eq!(recorded[4].0, "DELETE");
    }

    #[tokio::test]
    async fn http_aborted_connect_deletes_the_created_session() {
        // initialize succeeds and creates a session, but the first
        // tools/list fails: the connect must end the session with a DELETE
        // instead of leaking it server-side until expiry.
        let server = TestServer::start(vec![
            json_response(
                1,
                &serde_json::json!({"protocolVersion": "2025-03-26", "capabilities": {}}),
                &[("mcp-session-id", "sess-1")],
            ),
            accepted(),
            status_response(500, &[]),
            status_response(200, &[]), // DELETE ack
        ])
        .await;

        let err = connect_http(&server, HttpAuth::None)
            .await
            .expect_err("handshake must fail");
        assert!(err.contains("HTTP 500"), "got: {err}");

        let requests = server.requests.lock().unwrap();
        let last = requests.last().expect("requests recorded");
        assert_eq!(last.http_method(), "DELETE");
        assert_eq!(last.header("mcp-session-id"), Some("sess-1"));
    }

    #[tokio::test]
    async fn http_call_during_refresh_recovery_joins_the_claim() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");
        mcp.tools_changed
            .store(true, std::sync::atomic::Ordering::Release);
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // The list_changed refresh 404s and escalates into a recovery whose
        // re-initialize is held open for 300ms. A tool call STARTING at
        // 100ms -- while the refresh holds the server out of the map -- must
        // wait on the parked claim and succeed, not fail "not connected".
        let call_result = serde_json::json!({"content": [{"type": "text", "text": "ok"}]});
        server.push_responses(vec![status_response(404, &[]), delete_ack()]);
        let mut recovery = handshake_responses("sess-2");
        recovery[0] = delayed(recovery[0].clone(), 300);
        server.push_responses(recovery);
        server.push_responses(vec![echo_id_response(&call_result)]);

        let (defs, call) = tokio::join!(manager.tool_definitions(), async {
            phoenix_time::timer::sleep(Duration::from_millis(100)).await;
            manager
                .call_tool("remote", "report", serde_json::json!({}))
                .await
        });

        assert_eq!(defs.len(), 1, "refresh recovery must serve fresh defs");
        assert_eq!(call.expect("call joins the refresh hold"), "ok");
    }

    #[test]
    fn transport_managed_config_headers_are_rejected() {
        let generic = HttpTransport::connect(
            "s",
            "http://127.0.0.1:1/mcp",
            &HashMap::from([("Mcp-Session-Id".to_string(), "boo".to_string())]),
            &HttpAuth::None,
            Arc::default(),
            discard_sink(),
        );
        let err = generic.err().expect("generic header must be rejected");
        assert!(err.contains("transport-managed"), "got: {err}");

        let auth = HttpTransport::connect(
            "s",
            "http://127.0.0.1:1/mcp",
            &HashMap::new(),
            &HttpAuth::Static(StaticCred::Headers(HashMap::from([(
                "MCP-Protocol-Version".to_string(),
                "boo".to_string(),
            )]))),
            Arc::default(),
            discard_sink(),
        );
        let err = auth.err().expect("auth header must be rejected");
        assert!(err.contains("transport-managed"), "got: {err}");

        // Last-Event-ID is the GET stream's runtime resume cursor; a config
        // copy would ride the initial open and duplicate on reconnect.
        let resume = HttpTransport::connect(
            "s",
            "http://127.0.0.1:1/mcp",
            &HashMap::from([("Last-Event-ID".to_string(), "42".to_string())]),
            &HttpAuth::None,
            Arc::default(),
            discard_sink(),
        );
        let err = resume.err().expect("Last-Event-ID must be rejected");
        assert!(err.contains("transport-managed"), "got: {err}");

        // Authorization is a credential: as a generic header it would dodge
        // the auth classification and collide with an OAuth bearer. The SAME
        // key under auth.headers is the explicit static-credential form and
        // stays accepted.
        let smuggled = HttpTransport::connect(
            "s",
            "http://127.0.0.1:1/mcp",
            &HashMap::from([("Authorization".to_string(), "Bearer tok".to_string())]),
            &HttpAuth::None,
            Arc::default(),
            discard_sink(),
        );
        let Err(err) = smuggled else {
            panic!("generic Authorization must be rejected");
        };
        assert!(err.contains("auth.bearer or auth.headers"), "got: {err}");

        let explicit = HttpTransport::connect(
            "s",
            "http://127.0.0.1:1/mcp",
            &HashMap::new(),
            &HttpAuth::Static(StaticCred::Headers(HashMap::from([(
                "Authorization".to_string(),
                "Bearer tok".to_string(),
            )]))),
            Arc::default(),
            discard_sink(),
        );
        assert!(explicit.is_ok(), "auth.headers Authorization stays valid");
    }

    #[derive(Default)]
    struct RecordingSink(Mutex<Vec<Value>>);

    impl ServerMessageSink for RecordingSink {
        fn on_message(&self, message: Value) {
            self.0.lock().unwrap().push(message);
        }
    }

    /// A throwaway sink for transports whose server-initiated stream the test
    /// does not observe.
    fn discard_sink() -> Arc<dyn ServerMessageSink> {
        Arc::new(RecordingSink::default())
    }

    #[tokio::test]
    async fn http_server_request_with_colliding_id_goes_to_the_sink() {
        // The server-initiated `ping` reuses id 1 -- the same id as our
        // first request. It must reach the sink, not be parsed as a
        // result-less reply that aborts the call.
        let server = TestServer::start(vec![sse_response(concat!(
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\n\n",
        ))])
        .await;
        let transport = HttpTransport::connect(
            "remote",
            &server.url,
            &HashMap::new(),
            &HttpAuth::None,
            Arc::default(),
            discard_sink(),
        )
        .expect("connect");

        let sink = RecordingSink::default();
        let result = transport
            .request(
                "tools/call",
                serde_json::json!({}),
                Duration::from_secs(5),
                &sink,
            )
            .await
            .expect("the real reply must still be correlated");

        assert_eq!(result, serde_json::json!({"ok": true}));
        let messages = sink.0.lock().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].get("method").and_then(Value::as_str),
            Some("ping")
        );
    }

    #[tokio::test]
    async fn server_initiated_stream_delivers_list_changed_and_resumes() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        // The GET stream serves one list_changed carrying an event id, then
        // closes; the reconnect is answered 405 to park the task. The
        // responses must be queued before connect, since the stream opens as
        // soon as `initialize` returns.
        server.set_get_responses(vec![
            sse_response(concat!(
                "id: 7\n",
                "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n",
            )),
            status_response(405, &[]),
        ]);

        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");

        // The second GET proves the first stream response was consumed and its
        // event cursor triggered a resume.
        server.wait_for_requests(5).await;
        assert!(mcp.tools_changed.load(Ordering::Acquire));
        let gets = server.get_recorded();
        assert_eq!(gets.len(), 2, "open then resume");
        assert_eq!(gets[0].http_method(), "GET");
        assert_eq!(gets[0].header("accept"), Some("text/event-stream"));
        assert_eq!(gets[0].header("mcp-session-id"), Some("sess-1"));
        assert_eq!(gets[0].header("mcp-protocol-version"), Some("2025-03-26"));
        // A generic config header rides the GET like any other request.
        assert_eq!(gets[0].header("x-org"), Some("acme"));
        assert_eq!(
            gets[0].header("last-event-id"),
            None,
            "the first open does not resume"
        );
        // The reconnect resumes past the last delivered event (REQ-MCP-006).
        assert_eq!(gets[1].header("last-event-id"), Some("7"));
    }

    #[tokio::test]
    async fn server_initiated_stream_stops_on_non_sse_response() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        // A 200 application/json health page is not a stream. The task must
        // stop rather than frame it as empty and reconnect forever.
        server.set_get_responses(vec![json_response(
            0,
            &serde_json::json!({"status": "ok"}),
            &[],
        )]);
        let _mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");

        server.wait_for_requests(4).await;
        // Past one local backoff interval a buggy poll loop would have issued a
        // second GET; a stopped stream stays at one.
        // test-timing-allow: crossing the retry interval proves a terminal response stops polling
        phoenix_time::timer::sleep(Duration::from_millis(1200)).await;
        assert_eq!(
            server.get_requests.lock().unwrap().len(),
            1,
            "a non-SSE 2xx response must stop the stream, not poll"
        );
    }

    #[tokio::test]
    async fn server_initiated_stream_404_flags_session_reset() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        // The session-bearing GET stream observes the session expired (404). It
        // flags the raw server and notifies its owning manager (REQ-MCP-005).
        server.set_get_responses(vec![status_response(404, &[])]);
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");

        server.wait_for_requests(4).await;
        phoenix_time::timer::timeout(Duration::from_secs(5), async {
            while !mcp.tools_changed.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("session-reset flag set from a GET-stream 404");

        // The GET carried the negotiated session, and the stream stopped rather
        // than re-GETting a dead session in a loop.
        // test-timing-allow: crossing the reconnect interval proves a dead session is not retried
        phoenix_time::timer::sleep(Duration::from_millis(300)).await;
        let gets = server.get_recorded();
        assert_eq!(gets.len(), 1, "a dead session must not be re-GETted");
        assert_eq!(gets[0].header("mcp-session-id"), Some("sess-1"));
    }

    #[tokio::test]
    async fn idle_stream_expiry_recovers_without_a_consumer_and_does_not_retain_the_manager() {
        let mut responses = handshake_responses("sess-1");
        responses.push(delete_ack());
        responses.extend(handshake_responses("sess-2"));
        let server = TestServer::start(responses).await;
        server.set_get_responses(vec![status_response(404, &[]), status_response(405, &[])]);
        let manager = McpClientManager::new();
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&server.url, HttpAuth::None),
            )])
            .await;
        phoenix_time::timer::timeout(Duration::from_secs(5), async {
            loop {
                let handle = manager.servers.read().await.get("remote").cloned().unwrap();
                if handle.snapshot().epoch > 0 && handle.snapshot().is_ready() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect(
            "idle GET expiry recovers without definitions, tool calls, reload, or status API reads",
        );
        manager.await_background_tasks().await;
        assert_eq!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.rpc_method() == "initialize")
                .count(),
            2
        );
        let gets = server.get_recorded();
        assert_eq!(
            gets.iter()
                .filter(|r| r.header("mcp-session-id") == Some("sess-1"))
                .count(),
            1
        );
        let weak_servers = Arc::downgrade(&manager.servers);
        let weak_transport = {
            let snapshot = manager
                .servers
                .read()
                .await
                .get("remote")
                .unwrap()
                .snapshot();
            let crate::supervisor::SupervisorState::Ready(connection) = snapshot.state else {
                panic!("ready");
            };
            Arc::downgrade(&connection.transport)
        };
        server.push_responses(vec![delete_ack()]);
        drop(manager);
        phoenix_time::timer::timeout(Duration::from_secs(5), async {
            while weak_servers.upgrade().is_some() || weak_transport.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("idle observer holds neither the manager map nor the supervisor mailbox alive");
    }

    #[tokio::test]
    async fn server_initiated_stream_handles_batched_notifications() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        // A JSON-RPC batch (array) on the stream carrying list_changed must
        // flip tools_changed, not be dropped as a non-object payload.
        server.set_get_responses(vec![
            sse_response(
                "data: [{\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}]\n\n",
            ),
            status_response(405, &[]),
        ]);
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");

        server.wait_for_requests(5).await;
        assert!(mcp.tools_changed.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn server_initiated_stream_carries_the_oauth_bearer() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        server.set_get_responses(vec![status_response(405, &[])]);
        let manager = Arc::new(McpClientManager::new());
        // A stored, unexpired token resumes the connection silently and seeds
        // the bearer the GET stream must also carry (REQ-MCP-012).
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-live",
                Some("rt-1"),
                &["read"],
                far_future(),
            ))
            .await
            .unwrap();
        let _mcp = connect_http_managed(
            &manager,
            &server,
            HttpAuth::OAuth(crate::OAuthConfig::default()),
        )
        .await
        .expect("connect");

        server.wait_for_requests(4).await;
        let gets = server.get_recorded();
        assert_eq!(gets[0].header("authorization"), Some("Bearer at-live"));
    }

    #[tokio::test]
    async fn http_stale_error_does_not_tear_down_a_fresh_connection() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // Two concurrent calls 404. One failure is held open for 400ms; the
        // other fails instantly and completes its recovery (~ms) long before
        // the held one lands. The stale failure must observe the fresh
        // generation and just retry -- exactly one recovery handshake total,
        // and no teardown of the newly established session.
        let call_result = serde_json::json!({"content": [{"type": "text", "text": "ok"}]});
        server.push_responses(vec![
            delayed(status_response(404, &[]), 400),
            status_response(404, &[]),
            delete_ack(),
        ]);
        server.push_responses(handshake_responses("sess-2"));
        server.push_responses(vec![
            echo_id_response(&call_result),
            echo_id_response(&call_result),
        ]);

        let (first, second) = tokio::join!(
            manager.call_tool("remote", "report", serde_json::json!({})),
            manager.call_tool("remote", "report", serde_json::json!({})),
        );

        assert_eq!(first.expect("call must succeed"), "ok");
        assert_eq!(second.expect("call must succeed"), "ok");

        let initializes = server
            .recorded()
            .iter()
            .filter(|(_, rpc)| rpc == "initialize")
            .count();
        assert_eq!(
            initializes, 2,
            "connect + one recovery; the stale error must not re-reconnect"
        );
    }

    #[tokio::test]
    async fn http_session_expiry_during_first_tools_list_retries_handshake() {
        // The server issues a session at initialize but loses it before the
        // first tools/list: one fresh-connection retry must connect the
        // server instead of skipping it (REQ-MCP-005).
        let server = TestServer::start(vec![
            json_response(
                1,
                &serde_json::json!({"protocolVersion": "2025-03-26", "capabilities": {}}),
                &[("mcp-session-id", "sess-1")],
            ),
            accepted(),
            status_response(404, &[]), // tools/list: session gone
            delete_ack(),              // dead session's terminate
        ])
        .await;
        server.push_responses(handshake_responses("sess-2"));

        let manager = McpClientManager::new();
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&server.url, HttpAuth::None),
            )])
            .await;
        phoenix_time::timer::timeout(Duration::from_secs(12), manager.await_background_tasks())
            .await
            .unwrap();
        assert_eq!(manager.status().await[0].tool_count, 1);

        let initializes = server
            .recorded()
            .iter()
            .filter(|(_, rpc)| rpc == "initialize")
            .count();
        assert_eq!(initializes, 2, "exactly one fresh-connection retry");
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn http_failed_refresh_recovery_drops_the_server() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");
        mcp.tools_changed
            .store(true, std::sync::atomic::Ordering::Release);
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // The refresh 404s (recoverable), but the recovery handshake fails:
        // the server must be dropped, not reinserted with stale definitions
        // over a torn-down transport.
        server.push_responses(vec![
            status_response(404, &[]),
            delete_ack(),
            status_response(500, &[]),
        ]);

        let defs = manager.tool_definitions().await;
        assert!(defs.is_empty(), "stale definitions must not be advertised");
        // Dropped from the connected map, but retained in status as failed with
        // its cause rather than vanishing (REQ-MCP-018).
        let status = manager.status().await;
        assert_eq!(status.len(), 1);
        assert!(matches!(status[0].state, McpConnState::Recovering));
        assert!(status[0].next_retry_at.is_some());
        assert!(status[0].last_error.is_some());
    }

    #[tokio::test]
    async fn http_call_arriving_mid_recovery_joins_it() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // The first call 404s and leads a recovery whose re-initialize is
        // held open for 300ms. The second call STARTS at 100ms -- while the
        // server is out of the map -- and must join the in-flight recovery
        // at the initial lookup instead of failing with "not connected".
        let call_result = serde_json::json!({"content": [{"type": "text", "text": "ok"}]});
        server.push_responses(vec![status_response(404, &[]), delete_ack()]);
        let mut recovery = handshake_responses("sess-2");
        recovery[0] = delayed(recovery[0].clone(), 300);
        server.push_responses(recovery);
        server.push_responses(vec![
            echo_id_response(&call_result),
            echo_id_response(&call_result),
        ]);

        let (first, second) = tokio::join!(
            manager.call_tool("remote", "report", serde_json::json!({})),
            async {
                phoenix_time::timer::sleep(Duration::from_millis(100)).await;
                manager
                    .call_tool("remote", "report", serde_json::json!({}))
                    .await
            },
        );

        assert_eq!(first.expect("leading call recovers"), "ok");
        assert_eq!(second.expect("late call joins the recovery"), "ok");

        let initializes = server
            .recorded()
            .iter()
            .filter(|(_, rpc)| rpc == "initialize")
            .count();
        assert_eq!(initializes, 2, "connect + one shared recovery");
    }

    #[tokio::test]
    async fn http_concurrent_expired_calls_share_one_recovery() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // Two concurrent calls both 404. The delays order the race: the first
        // failure claims the recovery immediately; the second failure lands
        // (100ms) while the leader's re-initialize is still pending (300ms),
        // so it must join the in-flight recovery rather than failing with
        // "not connected". Retried call ids depend on scheduling order, so
        // those responses echo the request id.
        let call_result = serde_json::json!({"content": [{"type": "text", "text": "ok"}]});
        server.push_responses(vec![
            status_response(404, &[]),
            delayed(status_response(404, &[]), 100),
            delete_ack(),
        ]);
        let mut recovery = handshake_responses("sess-2");
        recovery[0] = delayed(recovery[0].clone(), 300);
        server.push_responses(recovery);
        server.push_responses(vec![
            echo_id_response(&call_result),
            echo_id_response(&call_result),
        ]);

        let (first, second) = tokio::join!(
            manager.call_tool("remote", "report", serde_json::json!({})),
            manager.call_tool("remote", "report", serde_json::json!({})),
        );

        assert_eq!(first.expect("first call recovers"), "ok");
        assert_eq!(second.expect("second call joins the recovery"), "ok");

        // Exactly one recovery handshake ran for the two failing calls.
        let initializes = server
            .recorded()
            .iter()
            .filter(|(_, rpc)| rpc == "initialize")
            .count();
        assert_eq!(initializes, 2, "connect + one shared recovery");
        assert!(matches!(
            manager
                .servers
                .read()
                .await
                .get("remote")
                .expect("supervisor retained")
                .snapshot()
                .state,
            crate::supervisor::SupervisorState::Ready(_)
        ));
    }

    #[tokio::test]
    async fn http_unauthorized_401_is_surfaced_not_retried() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        server.push_responses(vec![status_response(
            401,
            &[("www-authenticate", "Bearer realm=\"mcp\"")],
        )]);

        let err = manager
            .call_tool("remote", "report", serde_json::json!({}))
            .await
            .expect_err("401 must surface");
        assert!(err.contains("unauthorized (HTTP 401)"), "got: {err}");

        // Exactly one tools/call went out -- no blind retry of an auth failure.
        let calls = server
            .recorded()
            .iter()
            .filter(|(_, rpc)| rpc == "tools/call")
            .count();
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn http_shutdown_deletes_the_session() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let mcp = connect_http(&server, HttpAuth::None)
            .await
            .expect("connect");

        server.push_responses(vec![status_response(200, &[])]);
        mcp.terminate().await.expect("shutdown succeeds");

        let requests = server.requests.lock().unwrap();
        let last = requests.last().expect("requests recorded");
        assert_eq!(last.http_method(), "DELETE");
        assert_eq!(last.header("mcp-session-id"), Some("sess-1"));
        assert_eq!(
            last.header("mcp-protocol-version"),
            Some("2025-03-26"),
            "the negotiated version rides the session DELETE too"
        );
    }

    #[tokio::test]
    async fn request_failure_diagnostics_do_not_expose_endpoint_credentials() {
        let error = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get("http://127.0.0.1:0/mcp?access_token=diagnostic-secret")
            .send()
            .await
            .unwrap_err();
        assert!(error
            .url()
            .unwrap()
            .query()
            .unwrap()
            .contains("diagnostic-secret"));
        let message = HttpTransport::classify_request_error(error, "initialize").to_string();
        assert!(!message.contains("diagnostic-secret"), "{message}");
        assert!(!message.contains("access_token"), "{message}");
    }

    #[tokio::test]
    async fn redirect_loops_are_permanent_connection_failures() {
        let server = TestServer::start(vec![]).await;
        server.route("/mcp", status_response(302, &[("location", &server.url)]));
        let manager = McpClientManager::new();
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&server.url, HttpAuth::None),
            )])
            .await;
        manager.await_background_tasks().await;
        let status = &manager.status().await[0];
        assert_eq!(status.state, crate::McpConnState::Failed);
        assert!(status
            .last_error
            .as_ref()
            .unwrap()
            .contains("redirect rejected"));
        assert!(status.next_retry_at.is_none());
        assert!(status.pending_oauth_url.is_none());
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn malformed_challenge_metadata_does_not_expose_its_url_in_status() {
        let server = TestServer::start(vec![]).await;
        let private_path = "/private-metadata?access_token=metadata-secret";
        let challenge = format!(
            "Bearer resource_metadata=\"{}{private_path}\"",
            server.base()
        );
        server.push_responses(vec![status_response(
            401,
            &[("www-authenticate", &challenge)],
        )]);
        server.route("/private-metadata", json_doc(&serde_json::json!({})));
        for path in [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-authorization-server",
            "/.well-known/openid-configuration",
        ] {
            server.route(path, status_response(404, &[]));
        }
        let manager = McpClientManager::new();
        manager.set_oauth_redirect_base(REDIRECT_BASE.into());
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&server.url, HttpAuth::None),
            )])
            .await;
        manager.await_background_tasks().await;
        let status = &manager.status().await[0];
        assert_eq!(status.state, crate::McpConnState::Failed);
        let error = status.last_error.as_ref().unwrap();
        assert!(error.contains("no authorization_servers"), "{error}");
        for private in [
            "metadata-secret",
            "access_token",
            "private-metadata",
            server.base().as_str(),
        ] {
            assert!(!error.contains(private), "{error}");
        }
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn http_remote_delete_is_attempted_once_and_never_blocks_local_retirement() {
        for status in [200, 401, 403, 404, 405, 429, 500, 503] {
            let server = TestServer::start(handshake_responses("old-session")).await;
            let mcp = connect_http(&server, HttpAuth::None).await.unwrap();
            server.push_responses(vec![status_response(status, &[])]);
            mcp.terminate().await.unwrap();
            mcp.terminate().await.unwrap();
            assert_eq!(
                server
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|r| r.http_method() == "DELETE")
                    .count(),
                1,
                "HTTP {status}"
            );
        }
    }

    async fn prepare_legacy_origin_fallback(
        headers: &[(&str, &str)],
        bound_proxy: bool,
        configured_scope: Option<&str>,
    ) -> Result<crate::PendingAuthFlow, crate::oauth::OAuthRequestError> {
        let server = TestServer::start(vec![]).await;
        let origin = server.base();
        install_oauth_discovery(&server, false);
        for path in [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
        ] {
            server.route(path, status_response(404, &[]));
        }
        server.route("/mcp", status_response(401, headers));
        let manager = McpClientManager::new();
        manager.set_oauth_redirect_base(REDIRECT_BASE.into());
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&origin))
            .await
            .unwrap();
        let config = if bound_proxy {
            McpClientManager::classify_native_config_entry(
                "remote",
                &serde_json::json!({
                    "type": "http", "url": server.url,
                    "oauth": {"legacyGoogleIdentityScopes": {
                        "issuer": origin,
                        "authorizationEndpoint": format!("{origin}/authorize"),
                        "tokenEndpoint": format!("{origin}/token"),
                        "clientId": none_registration(&origin).client_id,
                    }},
                }),
            )
            .unwrap()
        } else {
            let auth = configured_scope.map_or(HttpAuth::None, |scope| {
                HttpAuth::OAuth(crate::OAuthConfig {
                    scopes: vec![scope.into()],
                    ..crate::OAuthConfig::default()
                })
            });
            http_config(&server.url, auth)
        };
        let result = crate::prepare_oauth_flow(
            &manager.oauth,
            "remote",
            &config,
            None,
            vec![],
            Some(crate::RetainedOAuthRequest {
                issuer: None,
                scope_request: crate::RetainedScopeRequest::Discover,
                loopback_registration_id: None,
            }),
        )
        .await;
        assert_eq!(server.recorded_for_path("/mcp").len(), 1);
        result.map(|(flow, _)| flow)
    }

    #[tokio::test]
    async fn legacy_origin_fallback_preserves_scope_only_bearer_challenge() {
        use phoenix_core::domain::mcp_consent::EffectiveScopeV1;
        let flow = prepare_legacy_origin_fallback(
            &[("www-authenticate", r#"Bearer scope="mcp.read mcp.list""#)],
            false,
            None,
        )
        .await
        .unwrap();
        assert_eq!(flow.scopes, ["mcp.read", "mcp.list"]);
        let request = flow.consent_request.unwrap();
        assert_eq!(
            request.scope,
            EffectiveScopeV1::Explicit("mcp.read mcp.list".into())
        );
        assert_eq!(
            request.source,
            crate::ConsentSource::Ordinary {
                configured: false,
                challenge: true,
                metadata: false,
                prior: false,
            }
        );
    }

    #[tokio::test]
    async fn legacy_origin_fallback_refuses_invalid_or_ambiguous_scope_only_challenges() {
        use crate::oauth::OAuthRequestError;
        use phoenix_core::domain::mcp_consent::EffectiveScopeV1;

        for challenge in [r#"Bearer scope="mcp.read  mcp.list""#, r#"Bearer scope="""#] {
            let flow = prepare_legacy_origin_fallback(
                &[("www-authenticate", challenge)],
                false,
                Some("mcp.read"),
            )
            .await
            .unwrap();
            assert_eq!(
                flow.consent_request.unwrap().scope,
                EffectiveScopeV1::Unproven
            );
        }
        for headers in [
            &[("www-authenticate", "Bearer,")][..],
            &[
                ("www-authenticate", "Bearer"),
                ("www-authenticate", "Bearer"),
            ][..],
            &[(
                "www-authenticate",
                r#"Bearer scope="mcp.read", Scope="mcp.list""#,
            )][..],
            &[(
                "www-authenticate",
                r#"Bearer scope="mcp.read", Basic realm="fixture""#,
            )][..],
            &[
                ("www-authenticate", r#"Bearer scope="mcp.read""#),
                ("www-authenticate", r#"Bearer scope="mcp.list""#),
            ][..],
        ] {
            assert!(matches!(
                prepare_legacy_origin_fallback(headers, false, None).await,
                Err(OAuthRequestError::AmbiguousLegacyChallenge)
            ));
        }
    }

    #[tokio::test]
    async fn legacy_origin_fallback_does_not_replace_bound_proxy_metadata() {
        for challenge in ["Bearer", "Bearer scope=mcp.read"] {
            let result =
                prepare_legacy_origin_fallback(&[("www-authenticate", challenge)], true, None)
                    .await;
            assert!(result.is_err());
        }
    }

    #[tokio::test]
    async fn legacy_origin_fallback_keeps_configured_scope_without_challenge_scope() {
        use phoenix_core::domain::mcp_consent::EffectiveScopeV1;

        for challenge in [
            "Bearer",
            "bEaReR ",
            r#"Bearer realm="fixture realm, west""#,
            r#"Bearer error=invalid_token, realm="fixture""#,
        ] {
            let flow = prepare_legacy_origin_fallback(
                &[("www-authenticate", challenge)],
                false,
                Some("mcp.read"),
            )
            .await
            .unwrap_or_else(|_| panic!("valid challenge refused: {challenge:?}"));
            assert_eq!(flow.scopes, ["mcp.read"]);
            let request = flow.consent_request.unwrap();
            assert_eq!(request.scope, EffectiveScopeV1::Explicit("mcp.read".into()));
            assert_eq!(
                request.source,
                crate::ConsentSource::Ordinary {
                    configured: true,
                    challenge: false,
                    metadata: false,
                    prior: false,
                }
            );
        }
        let token_scope = prepare_legacy_origin_fallback(
            &[("www-authenticate", "BeArEr realm=fixture, scope = mcp.list")],
            false,
            Some("mcp.read"),
        )
        .await
        .unwrap();
        assert_eq!(token_scope.scopes, ["mcp.read", "mcp.list"]);
        assert_eq!(
            token_scope.consent_request.unwrap().scope,
            EffectiveScopeV1::Explicit("mcp.read mcp.list".into())
        );

        let unconfigured =
            prepare_legacy_origin_fallback(&[("www-authenticate", "Bearer")], false, None)
                .await
                .unwrap();
        assert!(unconfigured.scopes.is_empty());
        assert_eq!(
            unconfigured.consent_request.unwrap().scope,
            EffectiveScopeV1::Omitted
        );
    }

    #[tokio::test]
    async fn ready_replacement_requires_resource_advertisement_of_the_retained_issuer() {
        use crate::oauth::OAuthRequestError;
        use crate::{prepare_oauth_flow, RetainedOAuthRequest};

        const AS_METADATA: &str = "/.well-known/oauth-authorization-server";
        const LINKED_METADATA: &str = "/linked-metadata";
        for advertises_retained in [None, Some(false), Some(true)] {
            let server = TestServer::start(vec![]).await;
            let origin = server.base();
            install_oauth_discovery(&server, true);
            for path in [
                "/.well-known/oauth-protected-resource/mcp",
                "/.well-known/oauth-protected-resource",
            ] {
                server.route(path, status_response(404, &[]));
            }
            let challenge = advertises_retained.map_or_else(
                || "Bearer".to_owned(),
                |includes_retained| {
                    let mut issuers = vec![format!("{origin}/sibling")];
                    if includes_retained {
                        issuers.push(origin.clone());
                    }
                    server.route(
                        LINKED_METADATA,
                        json_doc(&serde_json::json!({ "authorization_servers": issuers })),
                    );
                    format!("Bearer resource_metadata=\"{origin}{LINKED_METADATA}\"")
                },
            );
            server.route(
                "/mcp",
                status_response(401, &[("www-authenticate", &challenge)]),
            );
            let manager = McpClientManager::new();
            manager.set_oauth_redirect_base(REDIRECT_BASE.into());
            manager
                .oauth
                .store()
                .upsert_registration(&none_registration(&origin))
                .await
                .unwrap();
            let config = http_config(&server.url, HttpAuth::None);
            let prepare = |retained| {
                prepare_oauth_flow(&manager.oauth, "remote", &config, None, vec![], retained)
            };
            let retained = |issuer| RetainedOAuthRequest {
                issuer,

                scope_request: crate::RetainedScopeRequest::Explicit {
                    scopes: vec!["mcp.read".into()],
                    source: crate::ConsentSource::SavedGrant,
                },
                loopback_registration_id: None,
            };

            assert!(prepare(None).await.is_ok(), "ordinary fallback");
            assert!(
                prepare(Some(retained(None))).await.is_ok(),
                "legacy fallback"
            );
            assert!(server.recorded_for_path("/mcp").is_empty());
            let as_requests = server.recorded_for_path(AS_METADATA).len();
            assert!(as_requests > 0);

            let result = prepare(Some(retained(Some(origin.clone())))).await;
            match advertises_retained {
                None => assert!(result.is_err(), "AS metadata alone is not advertisement"),
                Some(false) => assert!(matches!(result, Err(OAuthRequestError::Rejected(_)))),
                Some(true) => {
                    let (flow, _) = result.expect("a genuinely advertised retained issuer works");
                    assert_eq!(flow.issuer, origin);
                }
            }
            let posts = server
                .recorded()
                .into_iter()
                .filter(|(method, _)| method == "POST")
                .map(|(_, rpc)| rpc)
                .collect::<Vec<_>>();
            assert_eq!(posts, ["initialize"]);
            assert_eq!(
                server.recorded_for_path(LINKED_METADATA).len(),
                usize::from(advertises_retained.is_some())
            );
            assert_eq!(
                server.recorded_for_path(AS_METADATA).len(),
                as_requests + usize::from(advertises_retained == Some(true))
            );
            for path in [
                "/.well-known/oauth-authorization-server/sibling",
                "/.well-known/openid-configuration/sibling",
                "/sibling/.well-known/openid-configuration",
            ] {
                assert!(
                    server.recorded_for_path(path).is_empty(),
                    "unexpected request to {path}"
                );
            }
        }
    }

    #[tokio::test]
    async fn oauth_metadata_alternatives_survive_temporary_primary_failures() {
        for status in [408, 429, 500, 502, 503, 504] {
            for resource_metadata in [true, false] {
                let server = TestServer::start(vec![]).await;
                install_oauth_discovery(&server, true);
                let client = crate::oauth::oauth_http_client().unwrap();
                if resource_metadata {
                    server.route(
                        "/.well-known/oauth-protected-resource/mcp",
                        status_response(status, &[("Retry-After", "90")]),
                    );
                    server.route(
                        "/.well-known/oauth-protected-resource",
                        json_doc(&serde_json::json!({ "authorization_servers": [server.base()] })),
                    );
                    let metadata = crate::oauth::fetch_protected_resource_metadata(
                        &client,
                        &server.url,
                        &HashMap::new(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(metadata.authorization_servers, vec![server.base()]);
                } else {
                    server.route(
                        "/.well-known/oauth-authorization-server",
                        status_response(status, &[("Retry-After", "90")]),
                    );
                    server.route("/.well-known/openid-configuration", json_doc(&serde_json::json!({
                        "issuer": server.base(), "authorization_endpoint": format!("{}/authorize",server.base()),
                        "token_endpoint": format!("{}/token",server.base()), "code_challenge_methods_supported": ["S256"],
                    })));
                    let metadata = crate::oauth::fetch_auth_server_metadata(
                        &client,
                        &server.base(),
                        crate::oauth::IssuerTrust::ResourceAdvertised,
                    )
                    .await
                    .unwrap();
                    assert_eq!(metadata.issuer, server.base());
                }
            }
        }
    }

    #[tokio::test]
    async fn fresh_oauth_metadata_outage_recovers_without_reload_or_a_stored_grant() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server), unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route(
            "/.well-known/oauth-protected-resource",
            status_response(404, &[]),
        );
        server.route(
            "/.well-known/openid-configuration",
            status_response(404, &[]),
        );
        server.route_seq("/.well-known/oauth-protected-resource/mcp", vec![status_response(503, &[]), json_doc(&serde_json::json!({ "authorization_servers": [server.base()], "scopes_supported": ["mcp.read"] }))]);
        server.route_seq("/.well-known/oauth-authorization-server", vec![status_response(503, &[]), json_doc(&serde_json::json!({
            "issuer": server.base(), "authorization_endpoint": format!("{}/authorize",server.base()),
            "token_endpoint": format!("{}/token",server.base()), "code_challenge_methods_supported": ["S256"],
        }))]);
        let manager = McpClientManager::new();
        manager.set_oauth_redirect_base(REDIRECT_BASE.into());
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&server.base()))
            .await
            .unwrap();
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&server.url, HttpAuth::None),
            )])
            .await;
        let settled =
            phoenix_time::timer::timeout(Duration::from_secs(12), manager.await_background_tasks())
                .await;
        assert!(
            settled.is_ok(),
            "status={:?}; requests={:?}",
            manager.status().await,
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.request_line.clone())
                .collect::<Vec<_>>()
        );
        let status = &manager.status().await[0];
        assert_eq!(status.state, crate::McpConnState::Unauthorized);
        assert!(status.pending_oauth_url.is_some());
        {
            let flows = manager.oauth.pending.lock().unwrap();
            assert!(flows.get("remote").unwrap().owner.is_some());
        }
        assert_eq!(
            server
                .recorded_for_path("/.well-known/oauth-protected-resource/mcp")
                .len(),
            2
        );
        assert!(server.recorded_for_path("/token").is_empty());
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn fresh_oauth_metadata_throttle_keeps_retry_after_without_starting_browser_flow() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        for path in [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-authorization-server",
            "/.well-known/openid-configuration",
        ] {
            server.route(path, status_response(429, &[("Retry-After", "90")]));
        }
        let manager = McpClientManager::new();
        manager.set_oauth_redirect_base(REDIRECT_BASE.into());
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&server.url, HttpAuth::None),
            )])
            .await;
        phoenix_time::timer::timeout(Duration::from_secs(3), async {
            loop {
                if manager.status().await[0].next_retry_at.is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let status = &manager.status().await[0];
        assert_eq!(status.state, crate::McpConnState::Recovering);
        assert!(status.next_retry_at.unwrap() >= phoenix_time::utc_now().timestamp() + 88);
        assert!(status.pending_oauth_url.is_none());
        assert_eq!(
            server
                .recorded_for_path("/.well-known/oauth-protected-resource/mcp")
                .len(),
            1
        );
        manager.reload_from_configs(vec![]).await;
        phoenix_time::timer::timeout(Duration::from_secs(3), manager.await_background_tasks())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn throttled_lifecycle_preserves_deadline_and_unchanged_reload_joins_it() {
        for phase in ["connection", "grant", "metadata"] {
            let refreshing = phase != "connection";
            let server = TestServer::start(vec![]).await;
            let mut throttled = status_response(429, &[]);
            throttled.headers.push(("Retry-After".into(), "90".into()));
            let manager = McpClientManager::new();
            if refreshing {
                server.push_responses(vec![unauthorized(&server)]);
                install_oauth_discovery(&server, true);
                if phase == "metadata" {
                    for path in [
                        "/.well-known/oauth-protected-resource/mcp",
                        "/.well-known/oauth-protected-resource",
                        "/.well-known/oauth-authorization-server",
                        "/.well-known/openid-configuration",
                    ] {
                        server.route(path, status_response(429, &[("Retry-After", "90")]));
                    }
                } else {
                    server.route("/token", throttled);
                }
                manager.set_oauth_redirect_base(REDIRECT_BASE.into());
                manager
                    .oauth
                    .store()
                    .upsert_registration(&none_registration(&server.base()))
                    .await
                    .unwrap();
                manager
                    .oauth
                    .store()
                    .replace_token(&stored_token(
                        &server,
                        "expired",
                        Some("refresh"),
                        &["mcp.read"],
                        1,
                    ))
                    .await
                    .unwrap();
            } else {
                server.push_responses(vec![throttled]);
            }
            let config = http_config(&server.url, HttpAuth::None);
            manager
                .reload_from_configs(vec![("remote".into(), config.clone())])
                .await;
            let handle = manager.servers.read().await.get("remote").unwrap().clone();
            phoenix_time::timer::timeout(Duration::from_secs(3), async {
                while handle.snapshot().next_retry_at.is_none() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let deadline = handle.snapshot().next_retry_at.unwrap();
            assert!(deadline >= phoenix_time::utc_now().timestamp() + 88);
            assert_eq!(
                manager
                    .reload_from_configs(vec![("remote".into(), config)])
                    .await
                    .unchanged,
                vec!["remote"]
            );
            assert_eq!(manager.status().await[0].next_retry_at, Some(deadline));
            assert_eq!(
                server.recorded_for_path("/token").len(),
                usize::from(phase == "grant")
            );
            if refreshing {
                assert!(manager
                    .oauth
                    .store()
                    .token("remote")
                    .await
                    .unwrap()
                    .is_some());
            }
            manager.reload_from_configs(vec![]).await;
            phoenix_time::timer::timeout(Duration::from_secs(3), manager.await_background_tasks())
                .await
                .unwrap();
            assert!(manager.status().await.is_empty());
        }
    }

    #[tokio::test]
    async fn invalid_oauth_metadata_stops_recovery_without_discarding_grant_or_prompting() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, false);
        server.route("/.well-known/oauth-authorization-server", json_doc(&serde_json::json!({
            "issuer": server.base(), "authorization_endpoint": format!("{}/authorize", server.base()),
            "token_endpoint": format!("{}/token", server.base()), "code_challenge_methods_supported": ["plain"],
        })));
        let manager = McpClientManager::new();
        manager.set_oauth_redirect_base(REDIRECT_BASE.into());
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&server.base()))
            .await
            .unwrap();
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "expired",
                Some("refresh"),
                &["mcp.read"],
                1,
            ))
            .await
            .unwrap();
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&server.url, HttpAuth::None),
            )])
            .await;
        phoenix_time::timer::timeout(Duration::from_secs(3), manager.await_background_tasks())
            .await
            .unwrap();
        let status = &manager.status().await[0];
        assert_eq!(status.state, crate::McpConnState::Failed);
        assert!(status.next_retry_at.is_none());
        assert!(status.last_error.as_ref().unwrap().contains("S256"));
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_some());
        assert!(server.recorded_for_path("/token").is_empty());
        assert!(pending_auth_url(&manager).await.is_none());
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn diagnostic_catalog_does_not_perform_io_or_expose_known_stale_definitions() {
        let server = TestServer::start(handshake_responses("original")).await;
        let manager = ready_refreshable_manager(&server).await;
        let before = server.requests.lock().unwrap().len();
        let catalogs = manager.cached_tool_catalogs().await;
        assert_eq!(catalogs.len(), 1);
        assert_eq!(catalogs[0].0, "remote");
        assert_eq!(catalogs[0].1.as_ref().unwrap()[0].name, "report");
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        if let crate::supervisor::SupervisorState::Ready(serving) = handle.snapshot().state {
            serving.tools_changed.store(true, Ordering::Release);
        } else {
            panic!("fixture must be ready");
        }
        let stale = manager.cached_tool_catalogs().await;
        assert_eq!(stale.len(), 1);
        assert!(stale[0].1.is_none());
        assert_eq!(server.requests.lock().unwrap().len(), before);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn http_quiescence_cancels_and_drains_local_exchanges_and_refuses_new_ones() {
        let server = TestServer::start(handshake_responses("old")).await;
        let (started, mut observed) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        *server.routes.initialize_gate.lock().unwrap() = Some((started, release.clone()));
        let transport = Arc::new(
            HttpTransport::connect(
                "remote",
                &server.url,
                &HashMap::new(),
                &HttpAuth::None,
                Arc::new(std::sync::RwLock::new(None)),
                Arc::new(NullSink),
            )
            .unwrap(),
        );
        let request = tokio::spawn({
            let transport = transport.clone();
            async move {
                transport
                    .request(
                        "initialize",
                        serde_json::json!({}),
                        Duration::from_secs(30),
                        &NullSink,
                    )
                    .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), observed.recv())
            .await
            .unwrap()
            .unwrap();
        phoenix_time::timer::timeout(Duration::from_secs(5), transport.quiesce())
            .await
            .unwrap()
            .unwrap();
        assert!(
            transport.active_requests.try_write().is_ok(),
            "every exchange future released its guard before quiescence returned"
        );
        assert!(matches!(
            request.await.unwrap(),
            Err(TransportError::Disconnected(_))
        ));
        let before = server.requests.lock().unwrap().len();
        assert!(transport
            .request(
                "tools/list",
                serde_json::json!({}),
                Duration::from_secs(5),
                &NullSink
            )
            .await
            .is_err());
        assert!(transport
            .notify(&serde_json::json!({"method":"notifications/initialized"}))
            .await
            .is_err());
        assert_eq!(server.requests.lock().unwrap().len(), before);
        release.add_permits(1);
        transport.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_recovery_cancels_old_call_before_a_replacement_becomes_callable() {
        let server = TestServer::start(handshake_responses("old")).await;
        let manager = ready_refreshable_manager(&server).await;
        *server.routes.delete_bearer.lock().unwrap() = None;
        let (started, mut observed) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        *server.routes.tool_call_gate.lock().unwrap() = Some((started, release.clone()));
        server.push_responses(vec![
            echo_id_response(
                &serde_json::json!({"content":[{"type":"text","text":"late old answer"}]}),
            ),
            status_response(404, &[]),
            delete_ack(),
        ]);
        server.push_responses(handshake_responses("new"));
        let old_call = tokio::spawn({
            let manager = manager.clone();
            async move {
                manager
                    .call_tool_once(
                        "remote",
                        "report",
                        serde_json::json!({}),
                        serde_json::json!({"type":"object"}),
                    )
                    .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), observed.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            manager
                .call_tool_once(
                    "remote",
                    "report",
                    serde_json::json!({}),
                    serde_json::json!({"type":"object"})
                )
                .await,
            Err(crate::McpOneShotError::Uncertain(_))
        ));
        phoenix_time::timer::timeout(Duration::from_secs(5), manager.await_background_tasks())
            .await
            .unwrap();
        // The original server has not replied. Its local caller must already
        // be cancelled, with no stale success and no replay of either request.
        assert!(matches!(
            phoenix_time::timer::timeout(Duration::from_secs(5), old_call)
                .await
                .unwrap()
                .unwrap(),
            Err(crate::McpOneShotError::Uncertain(_))
        ));
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        server.push_responses(vec![echo_id_response(
            &serde_json::json!({"content":[{"type":"text","text":"new answer"}]}),
        )]);
        assert!(manager
            .call_tool_once(
                "remote",
                "report",
                serde_json::json!({}),
                serde_json::json!({"type":"object"})
            )
            .await
            .unwrap()
            .contains("new answer"));
        {
            let requests = server.requests.lock().unwrap();
            assert_eq!(
                requests
                    .iter()
                    .filter(|r| r.rpc_method() == "tools/call")
                    .count(),
                3
            );
            assert_eq!(
                requests
                    .iter()
                    .filter(|r| r.rpc_method() == "initialize")
                    .count(),
                2
            );
        }
        release.add_permits(1);
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn tool_throttling_preserves_the_connection_and_does_not_replay() {
        for status in [429, 503] {
            let server = TestServer::start(handshake_responses("original")).await;
            let manager = ready_refreshable_manager(&server).await;
            server.push_responses(vec![status_response(status, &[("Retry-After", "90")])]);
            let error = manager
                .call_tool("remote", "report", serde_json::json!({}))
                .await
                .unwrap_err();
            assert!(error.contains("Retry-After: 90"), "{error}");
            assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
            manager.await_background_tasks().await;
            {
                let requests = server.requests.lock().unwrap();
                assert_eq!(
                    requests
                        .iter()
                        .filter(|r| r.rpc_method() == "tools/call")
                        .count(),
                    1
                );
                assert_eq!(
                    requests
                        .iter()
                        .filter(|r| r.rpc_method() == "initialize")
                        .count(),
                    1
                );
                assert!(!requests.iter().any(|r| r.http_method() == "DELETE"));
            }
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn originating_deadline_bounds_an_active_recovery_without_stopping_it() {
        let server = TestServer::start(handshake_responses("original")).await;
        let manager = Arc::new(McpClientManager::new());
        let mut config = http_config(&server.url, HttpAuth::None);
        if let McpServerConfig::Http {
            tool_call_timeout, ..
        } = &mut config
        {
            *tool_call_timeout = Duration::from_millis(100);
        }
        manager
            .reload_from_configs(vec![("remote".into(), config)])
            .await;
        manager.await_background_tasks().await;
        server.push_responses(vec![status_response(404, &[]), delete_ack()]);
        let mut replacement = handshake_responses("recovered").into_iter();
        server.push_responses(vec![delayed(replacement.next().unwrap(), 500)]);
        server.push_responses(replacement.collect());
        let result = phoenix_time::timer::timeout(
            Duration::from_millis(400),
            manager.call_tool("remote", "report", serde_json::json!({})),
        )
        .await
        .expect("an active handshake must not extend the original 100ms call budget");
        assert!(result.unwrap_err().contains("deadline"));
        phoenix_time::timer::timeout(Duration::from_secs(3), manager.await_background_tasks())
            .await
            .unwrap();
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        assert_eq!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.rpc_method() == "tools/call")
                .count(),
            1
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn tool_call_does_not_wait_through_scheduled_background_recovery() {
        let server = TestServer::start(handshake_responses("original")).await;
        let manager = ready_refreshable_manager(&server).await;
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![
            status_response(404, &[]),
            delete_ack(),
            status_response(503, &[]),
        ]);
        server.push_responses(handshake_responses("recovered"));
        let result = phoenix_time::timer::timeout(
            Duration::from_secs(2),
            manager.call_tool("remote", "report", serde_json::json!({})),
        )
        .await
        .expect("the caller must not wait for the five-second retry timer");
        assert!(result.is_err());
        assert!(manager.status().await[0].next_retry_at.is_some());
        phoenix_time::timer::timeout(Duration::from_secs(12), manager.await_background_tasks())
            .await
            .unwrap();
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        assert_eq!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.rpc_method() == "tools/call")
                .count(),
            1
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn uncertain_one_shot_recovers_connection_without_replaying_operation() {
        let server = TestServer::start(handshake_responses("original")).await;
        let manager = ready_refreshable_manager(&server).await;
        let schema = manager.tool_definitions().await[0].1.input_schema.clone();
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![
            status_response(404, &[]),
            status_response(401, &[]),
            status_response(503, &[]),
        ]);
        server.push_responses(handshake_responses("recovered"));
        let result = manager
            .call_tool_once("remote", "report", serde_json::json!({}), schema)
            .await;
        assert!(matches!(result, Err(crate::McpOneShotError::Uncertain(_))));
        phoenix_time::timer::timeout(Duration::from_secs(12), manager.await_background_tasks())
            .await
            .unwrap();
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        assert_eq!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.rpc_method() == "tools/call")
                .count(),
            1
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn local_credential_removal_failure_survives_restart_and_finishes_without_remote_auth() {
        let server = TestServer::start(handshake_responses("original")).await;
        let manager = ready_refreshable_manager(&server).await;
        let durable = manager.oauth.store();
        manager.set_oauth_store(Arc::new(FailOnceDeleteStore {
            inner: Arc::clone(&durable),
            fail_next: std::sync::atomic::AtomicBool::new(true),
            fail_cancellation: false,
        }));
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![status_response(401, &[])]);
        let result = manager.reload_from_configs(vec![]).await;
        assert_eq!(result.failed.len(), 1);
        assert_eq!(durable.pending_removals().await.unwrap(), vec!["remote"]);
        assert!(durable.token("remote").await.unwrap().is_some());
        manager.shutdown().await;
        let restarted = McpClientManager::new();
        restarted.set_oauth_store(Arc::clone(&durable));
        assert!(restarted
            .reload_from_configs(vec![])
            .await
            .failed
            .is_empty());
        assert!(durable.pending_removals().await.unwrap().is_empty());
        assert!(durable.token("remote").await.unwrap().is_none());
        assert!(server.recorded_for_path("/token").is_empty());
        assert!(pending_auth_url(&restarted).await.is_none());
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn initial_http_outage_recovers_without_call_reload_or_status_reader() {
        let server = TestServer::start(vec![status_response(503, &[])]).await;
        server.push_responses(handshake_responses("recovered"));
        let manager = McpClientManager::new();
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&server.url, HttpAuth::None),
            )])
            .await;
        phoenix_time::timer::timeout(Duration::from_secs(12), manager.await_background_tasks())
            .await
            .unwrap();
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        {
            let requests = server.requests.lock().unwrap();
            assert_eq!(
                requests
                    .iter()
                    .filter(|r| r.rpc_method() == "initialize")
                    .count(),
                2
            );
            assert!(!requests.iter().any(|r| r.rpc_method() == "tools/call"));
        }
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn removal_ignores_remote_cleanup_rejection_without_refreshing_expired_credentials() {
        for status in [401, 403, 405, 503] {
            let server = TestServer::start(handshake_responses("old-session")).await;
            let manager = ready_refreshable_manager(&server).await;
            let mut token = manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .unwrap();
            token.token.expires_at = 1;
            assert!(manager
                .oauth
                .store()
                .refresh_token(token.grant_id, &token.token)
                .await
                .unwrap());
            server.push_responses(vec![status_response(status, &[])]);
            let removed = manager.reload_from_configs(vec![]).await;
            assert!(removed.failed.is_empty(), "{:?}", removed.failed);
            assert_eq!(removed.removed, vec!["remote"]);
            assert!(manager.status().await.is_empty());
            assert!(manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .is_none());
            assert!(manager
                .oauth
                .store()
                .pending_removals()
                .await
                .unwrap()
                .is_empty());
            assert!(server.recorded_for_path("/token").is_empty());
            assert!(pending_auth_url(&manager).await.is_none());
        }
    }

    #[tokio::test]
    async fn live_oauth_refresh_reconnects_despite_failed_remote_delete() {
        let server = TestServer::start(handshake_responses("old-session")).await;
        let manager = ready_refreshable_manager(&server).await;
        server.route("/token", token_response("at-2", Some("rotated"), None));
        server.push_responses(vec![unauthorized(&server), status_response(503, &[])]);
        server.push_responses(handshake_responses("replacement"));
        server.push_responses(vec![echo_id_response(
            &serde_json::json!({"content":[{"type":"text","text":"recovered"}]}),
        )]);
        assert_eq!(
            manager
                .call_tool("remote", "report", serde_json::json!({}))
                .await
                .unwrap(),
            "recovered"
        );
        assert_eq!(server.recorded_for_path("/token").len(), 1);
        assert_eq!(
            manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .unwrap()
                .token
                .refresh_token
                .as_deref(),
            Some("rotated")
        );
        assert!(pending_auth_url(&manager).await.is_none());
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn failed_configuration_invalidation_fences_old_owner_and_keeps_retryable_config_delta() {
        let old = TestServer::start(handshake_responses("old")).await;
        let new = TestServer::start(handshake_responses("new")).await;
        let manager = ready_refreshable_manager(&old).await;
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        let initial = handle.snapshot();
        manager.set_oauth_store(Arc::new(FailOnceDeleteStore {
            inner: manager.oauth.store(),
            fail_next: std::sync::atomic::AtomicBool::new(true),
            fail_cancellation: false,
        }));
        *old.routes.delete_bearer.lock().unwrap() = None;
        old.push_responses(vec![status_response(401, &[])]);
        let config = http_config(&new.url, HttpAuth::None);
        let result = manager
            .reload_from_configs(vec![("remote".into(), config.clone())])
            .await;
        assert_eq!(result.failed.len(), 1);
        let failed = handle.snapshot();
        assert!(failed.epoch > initial.epoch);
        assert_eq!(failed.config, initial.config);
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Failed);
        assert!(new.requests.lock().unwrap().is_empty());
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_some());
        assert!(manager
            .reload_from_configs(vec![("remote".into(), config)])
            .await
            .failed
            .is_empty());
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_none());
        assert!(!new
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.header("authorization").is_some()));
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn reconfiguration_cancels_a_scheduled_connection_retry() {
        let old = TestServer::start(vec![status_response(503, &[])]).await;
        let new = TestServer::start(handshake_responses("new-session")).await;
        let manager = McpClientManager::new();
        manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&old.url, HttpAuth::None),
            )])
            .await;
        phoenix_time::timer::timeout(Duration::from_secs(3), async {
            loop {
                let handle = manager.servers.read().await.get("remote").unwrap().clone();
                if handle.snapshot().next_retry_at.is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let changed = manager
            .reload_from_configs(vec![(
                "remote".into(),
                http_config(&new.url, HttpAuth::None),
            )])
            .await;
        assert!(changed.failed.is_empty(), "{:?}", changed.failed);
        phoenix_time::timer::timeout(Duration::from_secs(3), manager.await_background_tasks())
            .await
            .unwrap();
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        assert_eq!(
            old.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.rpc_method() == "initialize")
                .count(),
            1
        );
        manager.shutdown().await;
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates_without_turning_bad_values_into_deadlines() {
        assert_eq!(parse_retry_after("7"), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after("-1"), None);
        assert_eq!(parse_retry_after("later"), None);
        let future = phoenix_time::utc_now() + chrono::Duration::seconds(120);
        for format in [
            "%a, %d %b %Y %H:%M:%S GMT",
            "%A, %d-%b-%y %H:%M:%S GMT",
            "%a %b %e %H:%M:%S %Y",
        ] {
            let date = future.format(format).to_string();
            let delay =
                parse_retry_after(&date).unwrap_or_else(|| panic!("valid HTTP date: {date}"));
            assert!((118..=120).contains(&delay.as_secs()), "{date}: {delay:?}");
        }
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(Duration::ZERO)
        );
    }

    #[tokio::test]
    async fn stream_quiescence_failure_blocks_handshake_oauth_cleanup() {
        for status in [401, 403] {
            let server = TestServer::start(vec![status_response(
                status,
                &[(
                    "www-authenticate",
                    "Bearer error=\"insufficient_scope\", scope=\"cleanup\"",
                )],
            )])
            .await;
            let bearer: crate::SharedBearer = Arc::default();
            *bearer.write().unwrap() = Some(OAuthBearer::for_test("expired"));
            let transport = Arc::new(
                HttpTransport::connect(
                    "remote",
                    &server.url,
                    &HashMap::new(),
                    &HttpAuth::None,
                    Arc::clone(&bearer),
                    discard_sink(),
                )
                .unwrap(),
            );
            *transport.session_id.lock().unwrap() = Some("retained-session".into());
            let task = tokio::spawn(async { panic!("fixture stream panic") });
            phoenix_time::timer::timeout(Duration::from_secs(5), async {
                while !task.is_finished() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            *transport.stream_task.lock().unwrap() = Some(task);
            let error = transport.shutdown().await.unwrap_err();
            assert!(matches!(error, TransportError::Quiescence(_)));
            assert!(error.to_string().contains("fixture stream panic"));
            assert!(server.requests.lock().unwrap().is_empty());
            assert_eq!(
                transport.session_id.lock().unwrap().as_deref(),
                Some("retained-session")
            );
            let mcp = crate::McpServer {
                name: "remote".into(),
                transport: transport.clone(),
                config: http_config(&server.url, HttpAuth::None),
                tools: <_>::default(),
                tools_changed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                session_reset: Arc::new(crate::SessionReset::default()),
                pending_oauth_urls: Arc::new(RwLock::new(HashMap::new())),
                legacy_without_bearer: None,
                oauth_bearer: bearer,
            };
            let failure = crate::HandshakeFailure::Unauthorized {
                www_authenticate: None,
                message: "handshake 401".into(),
            }
            .with_teardown(error)
            .into_connect_failure(
                Some(mcp),
                crate::OAuthHandshakeAction::Refresh,
                None,
            );
            let Some(crate::ConnectTeardown::Quiescence {
                server: retained,
                oauth_plan,
            }) = failure.teardown_retry
            else {
                panic!("quiescence failure handoff");
            };
            let handle = crate::supervisor::SupervisorHandle::connecting(retained.config.clone());
            handle
                .retain_quiescence_failure(0, failure.message, retained, oauth_plan)
                .await;
            assert!(matches!(
                handle.snapshot().state,
                crate::supervisor::SupervisorState::Failed
            ));
            assert!(handle
                .snapshot()
                .last_error
                .unwrap()
                .contains("fixture stream panic"));
            assert!(server.requests.lock().unwrap().is_empty());
            assert!(
                handle.retry_oauth().await.is_some(),
                "explicit OAuth retry retains its cleanup plan"
            );
            assert!(server.requests.lock().unwrap().is_empty());
            transport
                .shutdown()
                .await
                .expect("explicit local retry ignores remote DELETE rejection");
            assert_eq!(server.requests.lock().unwrap().len(), 1);
            server.push_responses(vec![delete_ack()]);
            handle.remove().await.unwrap();
        }
    }

    struct NullSink;

    impl ServerMessageSink for NullSink {
        fn on_message(&self, _message: Value) {}
    }

    #[tokio::test]
    async fn http_concurrent_404s_both_classify_as_session_expired() {
        let server =
            TestServer::start(vec![status_response(404, &[]), status_response(404, &[])]).await;
        let transport = HttpTransport::connect(
            "remote",
            &server.url,
            &HashMap::new(),
            &HttpAuth::None,
            Arc::default(),
            discard_sink(),
        )
        .expect("connect");
        *transport.session_id.lock().unwrap() = Some("sess-1".to_string());

        // Both in-flight requests carried the expired session id; the first
        // 404 clearing the shared state must not demote the second to a
        // generic protocol error.
        let (first, second) = tokio::join!(
            transport.request(
                "tools/call",
                serde_json::json!({}),
                Duration::from_secs(5),
                &NullSink,
            ),
            transport.request(
                "tools/call",
                serde_json::json!({}),
                Duration::from_secs(5),
                &NullSink,
            ),
        );

        assert_eq!(
            first.expect_err("404 must fail"),
            TransportError::SessionExpired
        );
        assert_eq!(
            second.expect_err("404 must fail"),
            TransportError::SessionExpired
        );
        // The expired id stays visible on the doomed transport so calls
        // racing in before recovery still classify as SessionExpired;
        // recovery replaces the transport wholesale.
        assert_eq!(
            *transport.session_id.lock().unwrap(),
            Some("sess-1".to_string())
        );
    }

    #[test]
    fn sse_framer_priming_event_updates_id_without_dispatching() {
        let mut framer = SseFramer::new();
        assert!(framer
            .push_ok(b"id: 1\ndata:\n\nid: 2\ndata\n\n")
            .is_empty());
        assert_eq!(framer.last_id().map(String::as_str), Some("2"));
        assert_eq!(
            framer.push_ok(b"data: {\"a\":1}\r\n\r\n"),
            vec!["{\"a\":1}"]
        );
    }

    #[test]
    fn sse_framer_yields_event_per_blank_line() {
        let mut framer = SseFramer::new();
        let events = framer.push_ok(b"data: {\"a\":1}\n\ndata: {\"b\":2}\n\n");
        assert_eq!(events, vec!["{\"a\":1}", "{\"b\":2}"]);
    }

    #[test]
    fn sse_framer_handles_split_chunks_and_crlf() {
        let mut framer = SseFramer::new();
        assert!(framer.push_ok(b"event: message\r\ndata: {\"a\"").is_empty());
        let events = framer.push_ok(b":1}\r\n\r\n");
        assert_eq!(events, vec!["{\"a\":1}"]);
    }

    #[test]
    fn sse_framer_joins_multiline_data_and_flushes_on_finish() {
        let mut framer = SseFramer::new();
        assert!(framer.push_ok(b"data: line1\ndata: line2\n").is_empty());
        assert_eq!(framer.finish(), Ok(Some("line1\nline2".to_string())));
        assert_eq!(framer.finish(), Ok(None));
    }

    #[test]
    fn sse_framer_flushes_an_unterminated_final_data_line() {
        // A server may close the response right after the last data line,
        // with no trailing newline; EOF must act as the terminator.
        let mut framer = SseFramer::new();
        assert!(framer.push_ok(b"data: {\"a\":1}").is_empty());
        assert_eq!(framer.finish(), Ok(Some("{\"a\":1}".to_string())));
        assert_eq!(framer.finish(), Ok(None));
    }

    #[test]
    fn sse_framer_tracks_id_and_retry_and_ignores_comments() {
        // `id:` sets the persistent last event id buffer and `retry:` the
        // reconnect hint (REQ-MCP-006); comments are ignored.
        let mut framer = SseFramer::new();
        let events = framer.push_ok(b": keepalive\nid: 7\nretry: 100\ndata: x\n\n");
        assert_eq!(events, vec!["x"]);
        assert_eq!(framer.last_id().map(String::as_str), Some("7"));
        assert_eq!(framer.retry(), Some(Duration::from_millis(100)));
        // The id persists across later events until the server changes it.
        framer.push_ok(b"data: y\n\n");
        assert_eq!(framer.last_id().map(String::as_str), Some("7"));
    }

    #[test]
    fn sse_framer_empty_or_bare_id_resets_the_cursor() {
        // An empty or bare `id` resets the last-event-id buffer (SSE spec), so
        // the next reconnect omits Last-Event-ID rather than resuming stale.
        let mut framer = SseFramer::new();
        framer.push_ok(b"id: 7\ndata: x\n\n");
        assert_eq!(framer.last_id().map(String::as_str), Some("7"));
        framer.push_ok(b"id:\ndata: y\n\n");
        assert_eq!(framer.last_id(), None, "empty id: resets");
        framer.push_ok(b"id: 9\ndata: z\n\n");
        assert_eq!(framer.last_id().map(String::as_str), Some("9"));
        framer.push_ok(b"id\ndata: w\n\n");
        assert_eq!(framer.last_id(), None, "bare id resets");
    }

    #[test]
    fn sse_framer_ignores_non_integer_retry() {
        let mut framer = SseFramer::new();
        framer.push_ok(b"retry: soon\ndata: x\n\n");
        assert_eq!(framer.retry(), None);
    }

    // -----------------------------------------------------------------------
    // OAuth 2.1 lifecycle (REQ-MCP-009..013) against the scripted server.
    // The TestServer doubles as the protected resource (/mcp), its RFC 9728
    // metadata, the authorization server's RFC 8414 metadata, and the
    // registration + token endpoints, via path routing.
    // -----------------------------------------------------------------------

    use crate::oauth::{
        self, McpOAuthGrantId, OAuthRegistrationRecord, OAuthTokenRecord, OAuthTokenWrite,
    };
    use base64::Engine as _;
    use sha2::Digest as _;

    const REDIRECT_BASE: &str = "http://localhost:7777";
    const CALLBACK: &str = "http://localhost:7777/api/mcp/oauth/callback";

    fn json_doc(value: &Value) -> CannedResponse {
        CannedResponse {
            status: 200,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: value.to_string(),
            delay_ms: 0,
            echo_result: None,
        }
    }

    /// A 401 whose Bearer challenge arrives SECOND, behind a Basic one --
    /// the multi-challenge shape real gateways produce. Every flow driven
    /// through this helper proves the Bearer challenge is selected rather
    /// than whichever header is first.
    fn unauthorized(server: &TestServer) -> CannedResponse {
        status_response(
            401,
            &[
                ("www-authenticate", "Basic realm=\"legacy\""),
                (
                    "www-authenticate",
                    &format!(
                        "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
                        server.base()
                    ),
                ),
            ],
        )
    }

    /// Wire up the discovery documents: PRM naming the server itself as the
    /// authorization server, and AS metadata with PKCE + iss support.
    fn install_oauth_discovery(server: &TestServer, with_registration_endpoint: bool) {
        let base = server.base();
        server.route(
            "/.well-known/oauth-protected-resource/mcp",
            json_doc(&serde_json::json!({
                "resource": server.url,
                "authorization_servers": [base],
                "scopes_supported": ["mcp.read"],
            })),
        );
        let mut metadata = serde_json::json!({
            "issuer": base,
            "authorization_endpoint": format!("{base}/authorize"),
            "token_endpoint": format!("{base}/token"),
            "code_challenge_methods_supported": ["S256"],
            "authorization_response_iss_parameter_supported": true,
        });
        if with_registration_endpoint {
            metadata["registration_endpoint"] = Value::String(format!("{base}/register"));
        }
        server.route(
            "/.well-known/oauth-authorization-server",
            json_doc(&metadata),
        );
    }

    fn token_response(access: &str, refresh: Option<&str>, scope: Option<&str>) -> CannedResponse {
        let mut body = serde_json::json!({
            "access_token": access,
            "token_type": "Bearer",
            "expires_in": 3600,
        });
        if let Some(refresh) = refresh {
            body["refresh_token"] = Value::String(refresh.to_string());
        }
        if let Some(scope) = scope {
            body["scope"] = Value::String(scope.to_string());
        }
        json_doc(&body)
    }

    /// A throwaway public-client registration (`cid-1`, no recorded
    /// `redirect_uri`) for seeding the OAuth store in tests.
    fn none_registration(auth_server: &str) -> OAuthRegistrationRecord {
        OAuthRegistrationRecord {
            auth_server: auth_server.to_string(),
            client_id: "cid-1".to_string(),
            client_secret: None,
            token_endpoint_auth_method: "none".to_string(),
            redirect_uri: None,
        }
    }

    #[test]
    fn stale_bearer_rejection_does_not_reject_the_rotated_token() {
        let sent = OAuthBearer::for_test("previous");
        let rotated = OAuthBearer::new("replacement".into(), sent.grant_id);
        let shared = Arc::new(std::sync::RwLock::new(Some(rotated.clone())));
        assert!(!mark_rejected(Some(&shared), Some(&sent)));
        assert!(!shared.read().unwrap().as_ref().unwrap().rejected);
        assert!(mark_rejected(Some(&shared), Some(&rotated)));
        assert!(!mark_rejected(Some(&shared), Some(&rotated)));
    }

    #[tokio::test]
    async fn suspended_bearer_sse_401_retries_and_rejects_only_the_sent_generation() {
        use tokio::io::{AsyncBufReadExt, BufReader};

        for rotated in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/mcp", listener.local_addr().unwrap());
            let sent = OAuthBearer::for_test("predecessor");
            let shared = Arc::new(std::sync::RwLock::new(Some(sent.clone())));
            let transport = HttpTransport::connect(
                "remote",
                &url,
                &HashMap::new(),
                &HttpAuth::None,
                Arc::clone(&shared),
                discard_sink(),
            )
            .unwrap();
            let stream = transport.server_stream();
            let respond = async {
                let (socket, _) = listener.accept().await.unwrap();
                let mut lines = BufReader::new(socket).lines();
                assert_eq!(
                    lines.next_line().await.unwrap().unwrap(),
                    "GET /mcp HTTP/1.1"
                );
                let mut authenticated = false;
                loop {
                    let line = lines.next_line().await.unwrap().unwrap();
                    if line.is_empty() {
                        break;
                    }
                    authenticated |= line.eq_ignore_ascii_case("authorization: Bearer predecessor");
                }
                assert!(authenticated);

                let mut installed = sent.clone();
                installed.suspended = true;
                installed.generation += u64::from(rotated);
                *shared.write().unwrap() = Some(installed);
                lines
                    .into_inner()
                    .into_inner()
                    .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                    .await
                    .unwrap();
            };
            let mut cursor = None;
            let (outcome, ()) = phoenix_time::timer::timeout(Duration::from_secs(5), async {
                tokio::join!(stream.connect_once(&mut cursor), respond)
            })
            .await
            .unwrap();
            assert!(matches!(outcome, StreamOutcome::Disconnected { reason, .. }
                if reason.starts_with("GET stream rejected with HTTP 401")));
            assert_eq!(shared.read().unwrap().as_ref().unwrap().rejected, !rotated);

            *shared.write().unwrap() = None;
            assert!(matches!(
                stream.classify_stream_status(reqwest::StatusCode::UNAUTHORIZED),
                Some(StreamOutcome::Fatal(_))
            ));
        }
    }

    #[tokio::test]
    async fn oauth_refresh_distinguishes_incomplete_body_from_invalid_json() {
        const MARKER: &str = "synthetic-provider-token-body";
        let client = crate::oauth::pinned_oauth_http_client().unwrap();
        for incomplete in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let registration = none_registration(&base);
            let fixture = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                assert_ne!(stream.read(&mut request).await.unwrap(), 0);
                let length = MARKER.len() + usize::from(incomplete);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Connection: close\r\nContent-Length: {length}\r\n\r\n{MARKER}"
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
                tokio::io::copy(&mut stream, &mut tokio::io::sink())
                    .await
                    .unwrap();
            });
            let Err(error) = crate::oauth::refresh_grant(
                &client,
                &format!("{base}/token"),
                &registration,
                "fixture-refresh",
                &base,
            )
            .await
            else {
                panic!("synthetic response did not contain a token");
            };
            fixture.await.unwrap();
            assert!(!error.to_string().contains(MARKER));
            if incomplete {
                assert!(matches!(
                    error,
                    crate::oauth::OAuthRequestError::Transport(_)
                ));
            } else {
                assert!(matches!(
                    error,
                    crate::oauth::OAuthRequestError::Permanent(_)
                ));
            }
        }
    }

    fn stored_token(
        server: &TestServer,
        access: &str,
        refresh: Option<&str>,
        scopes: &[&str],
        expires_at: i64,
    ) -> OAuthTokenWrite {
        OAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            refresh_target: None,
            loopback_registration_id: None,
            gmail_desktop_binding: None,
            server_name: "remote".to_string(),
            resource: oauth::canonical_resource(&server.url),
            scopes: scopes.iter().map(|s| (*s).to_string()).collect(),
            access_token: access.to_string(),
            refresh_token: refresh.map(str::to_string),
            expires_at,
        }
    }

    fn far_future() -> i64 {
        phoenix_time::utc_now().timestamp() + 3600
    }

    fn in_the_past() -> i64 {
        phoenix_time::utc_now().timestamp() - 3600
    }

    async fn connect_http_managed(
        manager: &McpClientManager,
        server: &TestServer,
        auth: HttpAuth,
    ) -> Result<crate::McpServer, String> {
        McpClientManager::connect_one(
            "remote",
            &http_config(&server.url, auth),
            Arc::clone(&manager.pending_oauth_urls),
            Arc::clone(&manager.oauth),
            crate::OAuthHandshakeAction::Refresh,
            None,
        )
        .await
        .map_err(|failure| failure.message)
    }

    async fn pending_auth_url(manager: &McpClientManager) -> Option<String> {
        if let Some(url) = manager
            .pending_oauth_urls
            .read()
            .await
            .get("remote")
            .cloned()
        {
            return Some(url);
        }
        manager
            .status()
            .await
            .into_iter()
            .find_map(|s| s.pending_oauth_url)
    }

    async fn next_pending_auth_url(
        manager: &McpClientManager,
        publications: &mut watch::Receiver<u64>,
    ) -> String {
        phoenix_time::timer::timeout(Duration::from_secs(10), publications.changed())
            .await
            .expect("OAuth URL published in time")
            .expect("OAuth runtime still active");
        pending_auth_url(manager)
            .await
            .expect("published OAuth URL")
    }

    fn query_params(url: &str) -> HashMap<String, String> {
        reqwest::Url::parse(url)
            .expect("valid url")
            .query_pairs()
            .into_owned()
            .collect()
    }

    /// Minimal x-www-form-urlencoded decoder for asserting token requests.
    fn parse_form(body: &str) -> HashMap<String, String> {
        fn decode(s: &str) -> String {
            let bytes = s.as_bytes();
            let mut out = Vec::new();
            let mut i = 0;
            while i < bytes.len() {
                match bytes[i] {
                    b'+' => out.push(b' '),
                    b'%' if i + 2 < bytes.len() => {
                        let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                        if let Ok(byte) = u8::from_str_radix(hex, 16) {
                            out.push(byte);
                            i += 2;
                        } else {
                            out.push(bytes[i]);
                        }
                    }
                    other => out.push(other),
                }
                i += 1;
            }
            String::from_utf8_lossy(&out).into_owned()
        }
        body.split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| (decode(k), decode(v)))
            .collect()
    }

    #[tokio::test]
    // reason: end-to-end assertion of one ordered flow (discovery → DCR →
    // PKCE URL → exchange → authenticated reconnect); splitting would
    // duplicate the scripted-server setup at every stage.
    #[allow(clippy::too_many_lines)]
    async fn oauth_full_flow_discovers_registers_authorizes_and_connects() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route(
            "/register",
            json_doc(&serde_json::json!({
                "client_id": "cid-1",
                "token_endpoint_auth_method": "none",
            })),
        );
        server.route(
            "/token",
            token_response("at-1", Some("rt-1"), Some("mcp.read")),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());

        // The 401 starts discovery; the connect fails with the surfaced URL.
        let err = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("unauthorized connect must not publish");
        assert!(err.contains("requires OAuth authorization"), "got: {err}");

        // The authorization URL is structured state (REQ-MCP-013), carrying
        // PKCE, state, the resource indicator, and the registered client.
        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        assert!(
            !err.contains(&auth_url),
            "authorization URL must remain available as structured state, not in the error"
        );
        let params = query_params(&auth_url);
        assert_eq!(
            params.get("response_type").map(String::as_str),
            Some("code")
        );
        assert_eq!(params.get("client_id").map(String::as_str), Some("cid-1"));
        assert_eq!(
            params.get("redirect_uri").map(String::as_str),
            Some(CALLBACK)
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            params.get("resource").map(String::as_str),
            Some(oauth::canonical_resource(&server.url).as_str())
        );
        assert_eq!(params.get("scope").map(String::as_str), Some("mcp.read"));
        let state = params.get("state").expect("state nonce").clone();
        let challenge = params
            .get("code_challenge")
            .expect("pkce challenge")
            .clone();

        // The registration request carried our redirect and a public client.
        let registrations = server.recorded_for_path("/register");
        assert_eq!(registrations.len(), 1);
        let reg_body: Value = serde_json::from_str(&registrations[0].1).expect("json");
        assert_eq!(
            reg_body.get("redirect_uris"),
            Some(&serde_json::json!([CALLBACK]))
        );

        // Operator completes the browser round trip; the callback exchanges
        // the code and reconnects with the token on every request.
        server.push_responses(handshake_responses("sess-1"));
        let name = manager
            .complete_oauth_authorization(&state, "code-1", Some(&server.base()))
            .await
            .expect("authorization completes");
        assert_eq!(name, "remote");

        phoenix_time::timer::timeout(Duration::from_secs(10), manager.await_background_tasks())
            .await
            .expect("server connected in background");
        assert!(manager.status().await.iter().any(|s| s.tool_count == 1));

        // The token request was a PKCE code exchange bound to the resource.
        let token_requests = server.recorded_for_path("/token");
        assert_eq!(token_requests.len(), 1);
        let form = parse_form(&token_requests[0].1);
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        assert_eq!(form.get("code").map(String::as_str), Some("code-1"));
        assert_eq!(form.get("client_id").map(String::as_str), Some("cid-1"));
        assert_eq!(form.get("redirect_uri").map(String::as_str), Some(CALLBACK));
        assert_eq!(
            form.get("resource").map(String::as_str),
            Some(oauth::canonical_resource(&server.url).as_str())
        );
        let verifier = form.get("code_verifier").expect("pkce verifier");
        let digest = sha2::Sha256::digest(verifier.as_bytes());
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
        assert_eq!(challenge, expected, "challenge must be S256(verifier)");

        // The bearer rides EVERY request, the reconnect initialize included
        // (REQ-MCP-012), and the URL is no longer pending.
        {
            let requests = server.requests.lock().unwrap();
            let last_init = requests
                .iter()
                .rfind(|r| r.rpc_method() == "initialize")
                .expect("reconnect initialize");
            assert_eq!(last_init.header("authorization"), Some("Bearer at-1"));
        }
        assert!(pending_auth_url(&manager).await.is_none());

        // The token and the AS-keyed registration persisted.
        let token = manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .expect("token persisted");
        assert_eq!(token.token.access_token, "at-1");
        assert_eq!(token.token.refresh_token.as_deref(), Some("rt-1"));
        assert_eq!(token.token.scopes, vec!["mcp.read"]);
        assert_eq!(token.token.resource, oauth::canonical_resource(&server.url));
        let registration = manager
            .oauth
            .store()
            .registration(&server.base())
            .await
            .unwrap()
            .expect("registration persisted");
        assert_eq!(registration.client_id, "cid-1");
    }

    #[tokio::test]
    async fn oauth_discovery_falls_back_to_same_origin_as_metadata_when_prm_missing() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![status_response(
            401,
            &[("www-authenticate", "Bearer realm=\"OAuth\"")],
        )]);
        let base = server.base();
        server.route(
            "/.well-known/oauth-protected-resource/mcp",
            status_response(404, &[]),
        );
        server.route(
            "/.well-known/oauth-protected-resource",
            status_response(404, &[]),
        );
        server.route(
            "/.well-known/oauth-authorization-server",
            json_doc(&serde_json::json!({
                // Atlassian serves this document from the MCP resource origin
                // while declaring a different issuer. Resource-advertised trust
                // must still accept the declared issuer as the registration key.
                "issuer": format!("{base}/issuer"),
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "registration_endpoint": format!("{base}/register"),
                "code_challenge_methods_supported": ["S256"],
            })),
        );
        server.route(
            "/register",
            json_doc(&serde_json::json!({
                "client_id": "cid-1",
                "token_endpoint_auth_method": "none",
            })),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());

        let err = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("unauthorized connect must surface auth URL");
        assert!(err.contains("requires OAuth authorization"), "got: {err}");

        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        let params = query_params(&auth_url);
        assert_eq!(params.get("client_id").map(String::as_str), Some("cid-1"));
        assert_eq!(
            params.get("resource").map(String::as_str),
            Some(oauth::canonical_resource(&server.url).as_str())
        );

        let registration = manager
            .oauth
            .store()
            .registration(&format!("{base}/issuer"))
            .await
            .unwrap()
            .expect("registration persisted under declared issuer");
        assert_eq!(registration.client_id, "cid-1");
    }

    #[tokio::test]
    async fn cached_registration_with_stale_redirect_is_reregistered() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route(
            "/register",
            json_doc(&serde_json::json!({
                "client_id": "cid-fresh",
                "token_endpoint_auth_method": "none",
            })),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());

        // A cached DCR registration whose recorded redirect_uri predates the
        // current canonical redirect base (REQ-MCP-020): the flow must
        // re-register rather than reuse a client the AS would reject on a
        // redirect mismatch (REQ-MCP-011).
        manager
            .oauth
            .store()
            .upsert_registration(&OAuthRegistrationRecord {
                auth_server: server.base(),
                client_id: "cid-stale".to_string(),
                client_secret: None,
                token_endpoint_auth_method: "none".to_string(),
                redirect_uri: Some("http://stale.example/api/mcp/oauth/callback".to_string()),
            })
            .await
            .unwrap();

        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("unauthorized connect must not publish");

        // Re-registration happened with the current redirect, and the flow
        // uses the freshly registered client.
        let registrations = server.recorded_for_path("/register");
        assert_eq!(
            registrations.len(),
            1,
            "stale redirect forces a re-register"
        );
        let reg_body: Value = serde_json::from_str(&registrations[0].1).expect("json");
        assert_eq!(
            reg_body.get("redirect_uris"),
            Some(&serde_json::json!([CALLBACK]))
        );
        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        assert_eq!(
            query_params(&auth_url).get("client_id").map(String::as_str),
            Some("cid-fresh")
        );

        // The persisted registration now records the current redirect.
        let stored = manager
            .oauth
            .store()
            .registration(&server.base())
            .await
            .unwrap()
            .expect("registration");
        assert_eq!(stored.client_id, "cid-fresh");
        assert_eq!(stored.redirect_uri.as_deref(), Some(CALLBACK));
    }

    #[tokio::test]
    async fn cached_registration_with_matching_redirect_is_reused() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        // The AS advertises DCR, but no /register route exists: a re-register
        // attempt would fail loudly, proving reuse.
        install_oauth_discovery(&server, true);

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        manager
            .oauth
            .store()
            .upsert_registration(&OAuthRegistrationRecord {
                auth_server: server.base(),
                client_id: "cid-cached".to_string(),
                client_secret: None,
                token_endpoint_auth_method: "none".to_string(),
                redirect_uri: Some(CALLBACK.to_string()),
            })
            .await
            .unwrap();

        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("unauthorized connect must not publish");

        assert!(
            server.recorded_for_path("/register").is_empty(),
            "a matching redirect reuses the cached client"
        );
        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        assert_eq!(
            query_params(&auth_url).get("client_id").map(String::as_str),
            Some("cid-cached")
        );
    }

    #[tokio::test]
    async fn static_auth_401_is_hard_failure_without_oauth_discovery() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());

        let err = connect_http_managed(
            &manager,
            &server,
            HttpAuth::Static(StaticCred::Bearer("bad".to_string())),
        )
        .await
        .expect_err("rejected static auth must fail");
        assert!(err.contains("unauthorized (HTTP 401)"), "got: {err}");

        // StaticAuthRejected: no discovery, no pending flow (REQ-MCP-008).
        assert!(server
            .recorded_for_path("/.well-known/oauth-protected-resource/mcp")
            .is_empty());
        assert!(pending_auth_url(&manager).await.is_none());
    }

    #[tokio::test]
    async fn stored_unexpired_token_restores_onto_first_initialize() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let expiry = far_future();
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-9",
                Some("rt-9"),
                &["mcp.read"],
                expiry,
            ))
            .await
            .unwrap();

        let mcp = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect("silent restore connects with no 401 round trip");
        assert_eq!(mcp.tools().len(), 1);
        let installed = mcp.oauth_bearer.read().unwrap();
        assert_eq!(installed.as_ref().unwrap().expires_at, Some(expiry));

        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        for request in requests.iter() {
            assert_eq!(request.header("authorization"), Some("Bearer at-9"));
        }
    }

    #[tokio::test]
    async fn repointed_url_discards_stored_token_instead_of_sending_it() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        let mut token = stored_token(&server, "at-9", None, &[], far_future());
        token.resource = "https://elsewhere.example/mcp".to_string();
        manager.oauth.store().replace_token(&token).await.unwrap();

        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect("connect (unauthenticated)");

        // The token bound to the old resource was neither sent nor kept.
        {
            let requests = server.requests.lock().unwrap();
            for request in requests.iter() {
                assert_eq!(request.header("authorization"), None);
            }
        }
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn expired_stored_token_refreshes_silently_on_first_401() {
        // The restored-but-expired bearer rides the first initialize, the
        // server 401s, and the refresh path reconnects -- no re-prompt
        // (REQ-MCP-012).
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route("/token", token_response("at-2", Some("rt-2"), None));
        server.push_responses(handshake_responses("sess-2"));

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&server.base()))
            .await
            .unwrap();
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-old",
                Some("rt-1"),
                &["mcp.read"],
                in_the_past(),
            ))
            .await
            .unwrap();

        let mcp = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect("silent refresh must connect without a prompt");
        assert_eq!(mcp.tools().len(), 1);
        assert!(pending_auth_url(&manager).await.is_none());

        // The refresh grant carried the resource indicator and rotated both
        // halves, persisted (REQ-MCP-012).
        let form = parse_form(&server.recorded_for_path("/token")[0].1);
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("refresh_token")
        );
        assert_eq!(form.get("refresh_token").map(String::as_str), Some("rt-1"));
        assert_eq!(
            form.get("resource").map(String::as_str),
            Some(oauth::canonical_resource(&server.url).as_str())
        );
        let token = manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(token.token.access_token, "at-2");
        assert_eq!(token.token.refresh_token.as_deref(), Some("rt-2"));

        // The post-refresh initialize carried the new bearer.
        let requests = server.requests.lock().unwrap();
        let last_init = requests
            .iter()
            .rfind(|r| r.rpc_method() == "initialize")
            .expect("post-refresh initialize");
        assert_eq!(last_init.header("authorization"), Some("Bearer at-2"));
    }

    #[tokio::test]
    async fn tool_call_401_refreshes_and_replays_the_call() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&server.base()))
            .await
            .unwrap();
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-1",
                Some("rt-1"),
                &["mcp.read"],
                far_future(),
            ))
            .await
            .unwrap();
        let mcp = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // The call 401s (revoked/expired server-side); the silent refresh
        // rotates the bearer and the executor replays the call
        // (TokenRefreshNeeded -> TokenRefreshed -> retry).
        *server.routes.delete_bearer.lock().unwrap() = Some("Bearer at-2".to_string());
        install_oauth_discovery(&server, true);
        server.route("/token", token_response("at-2", None, None));
        let call_result = serde_json::json!({"content": [{"type": "text", "text": "ok"}]});
        server.push_responses(vec![unauthorized(&server), delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        server.push_responses(vec![echo_id_response(&call_result)]);

        let output = manager
            .call_tool("remote", "report", serde_json::json!({}))
            .await
            .expect("call replays after silent refresh");
        assert_eq!(output, "ok");

        // Exactly two tools/call attempts; the replay carries the rotated
        // bearer on the still-live session.
        {
            let requests = server.requests.lock().unwrap();
            let deletion = requests
                .iter()
                .position(|r| r.http_method() == "DELETE")
                .expect("old session deleted");
            let refresh = requests
                .iter()
                .position(|r| r.path() == "/token")
                .expect("token refreshed");
            assert!(
                refresh < deletion,
                "refresh must precede authenticated cleanup"
            );
            assert_eq!(
                requests[deletion].header("authorization"),
                Some("Bearer at-2")
            );
            assert_eq!(requests[deletion].header("mcp-session-id"), Some("sess-1"));
            let calls: Vec<_> = requests
                .iter()
                .filter(|r| r.rpc_method() == "tools/call")
                .collect();
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].header("authorization"), Some("Bearer at-1"));
            assert_eq!(calls[1].header("authorization"), Some("Bearer at-2"));
            assert_eq!(calls[1].header("mcp-session-id"), Some("sess-2"));
        }
        let token = manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(token.token.access_token, "at-2");
        assert_eq!(
            token.token.refresh_token.as_deref(),
            Some("rt-1"),
            "a non-rotating server keeps the existing refresh token"
        );
    }

    async fn ready_refreshable_manager(server: &TestServer) -> Arc<McpClientManager> {
        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&server.base()))
            .await
            .unwrap();
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                server,
                "at-1",
                Some("rt-1"),
                &["mcp.read"],
                far_future(),
            ))
            .await
            .unwrap();
        let mcp = connect_http_managed(&manager, server, HttpAuth::None)
            .await
            .unwrap();
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));
        install_oauth_discovery(server, true);
        *server.routes.delete_bearer.lock().unwrap() = Some("Bearer at-2".to_string());
        manager
    }

    #[tokio::test]
    async fn concurrent_oauth_recovery_refreshes_once_and_cleans_up_with_fresh_bearer() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        server.route("/token", token_response("at-2", None, None));
        server.push_responses(vec![unauthorized(&server), unauthorized(&server)]);
        let cancel = CancellationToken::new();
        let (first, second) = tokio::join!(
            handle.call("report".to_string(), serde_json::json!({}), cancel.clone()),
            handle.call("report".to_string(), serde_json::json!({}), cancel),
        );
        let first = first.unwrap();
        let second = second.unwrap();
        let crate::supervisor::CallRecovery::OAuth(first_kind) = first.recovery else {
            panic!("OAuth recovery");
        };
        let crate::supervisor::CallRecovery::OAuth(second_kind) = second.recovery else {
            panic!("OAuth recovery");
        };
        server.push_responses(vec![delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        let (first, second) = tokio::join!(
            manager.recover_oauth("remote", &handle, first.epoch, first_kind),
            manager.recover_oauth("remote", &handle, second.epoch, second_kind),
        );
        first.unwrap();
        second.unwrap();
        assert!(handle.snapshot().is_ready());
        {
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.iter().filter(|r| r.path() == "/token").count(), 1);
            assert_eq!(
                requests
                    .iter()
                    .filter(|r| r.http_method() == "DELETE")
                    .count(),
                1
            );
        }
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn concurrent_scope_challenge_survives_refresh_and_replacement_handshake() {
        for during_handshake in [false, true] {
            let server = TestServer::start(handshake_responses("sess-1")).await;
            let manager = ready_refreshable_manager(&server).await;
            let handle = manager.servers.read().await.get("remote").unwrap().clone();
            let epoch = handle.snapshot().epoch;
            server.route(
                "/token",
                token_response("at-2", Some("rt-2"), Some("mcp.read")),
            );
            server.push_responses(vec![delete_ack()]);
            server.push_responses(handshake_responses("sess-2"));
            let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
            let release = Arc::new(tokio::sync::Semaphore::new(0));
            if during_handshake {
                *server.routes.initialize_gate.lock().unwrap() =
                    Some((started, Arc::clone(&release)));
            } else {
                *server.routes.token_gate.lock().unwrap() = Some((started, Arc::clone(&release)));
            }
            let leader = tokio::spawn({
                let manager = Arc::clone(&manager);
                let handle = handle.clone();
                async move {
                    manager
                        .recover_oauth(
                            "remote",
                            &handle,
                            epoch,
                            crate::OAuthRecoveryKind::Refresh {
                                www_authenticate: None,
                            },
                        )
                        .await
                }
            });
            phoenix_time::timer::timeout(Duration::from_secs(5), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let mut publications = manager.oauth.pending_publications.subscribe();
            let mut follower = Box::pin({
                let manager = Arc::clone(&manager);
                let handle = handle.clone();
                async move {
                    manager
                        .recover_oauth(
                            "remote",
                            &handle,
                            epoch,
                            crate::OAuthRecoveryKind::StepUp {
                                www_authenticate:
                                    "Bearer error=\"insufficient_scope\", scope=\"mcp.write\""
                                        .into(),
                            },
                        )
                        .await
                }
            });
            // Actor queries delimit the claim and plan publication while the leader is blocked.
            for _ in 0..3 {
                assert!(futures::poll!(follower.as_mut()).is_pending());
                handle.oauth_retry_plan(handle.snapshot().epoch).await;
            }
            if !during_handshake {
                assert!(handle
                    .oauth_retry_plan(handle.snapshot().epoch)
                    .await
                    .unwrap()
                    .scopes
                    .iter()
                    .any(|scope| scope == "mcp.write"));
            }
            let follower = tokio::spawn(follower);
            release.add_permits(1);
            let url = next_pending_auth_url(&manager, &mut publications).await;
            let params = query_params(&url);
            let scopes: std::collections::BTreeSet<_> =
                params["scope"].split_whitespace().collect();
            assert!(scopes.contains("mcp.read") && scopes.contains("mcp.write"));
            server.route(
                "/token",
                token_response("at-3", Some("rt-3"), Some("mcp.read mcp.write")),
            );
            *server.routes.delete_bearer.lock().unwrap() = Some("Bearer at-3".into());
            server.push_responses(vec![delete_ack()]);
            server.push_responses(handshake_responses("sess-3"));
            manager
                .complete_oauth_authorization(&params["state"], "code", Some(&server.base()))
                .await
                .unwrap();
            phoenix_time::timer::timeout(Duration::from_secs(5), leader)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            phoenix_time::timer::timeout(Duration::from_secs(5), follower)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            server.push_responses(vec![echo_id_response(
                &serde_json::json!({"content":[{"type":"text","text":"ok"}]}),
            )]);
            assert_eq!(
                manager
                    .call_tool("remote", "report", serde_json::json!({}))
                    .await
                    .unwrap(),
                "ok"
            );
            assert_eq!(server.recorded_for_path("/token").len(), 2);
            server.push_responses(vec![delete_ack()]);
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn stale_scope_challenge_cannot_mutate_replacement_oauth_plan() {
        let old = TestServer::start(vec![]).await;
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        let config = handle.snapshot().config;
        let crate::supervisor::RecoveryClaim::Leader(permit) =
            handle.claim_oauth_recovery(handle.snapshot().epoch).await
        else {
            panic!("recovery owner")
        };
        let challenge = format!(
            "Bearer scope=\"mcp.new\", resource_metadata=\"{}/new-metadata\"",
            server.base()
        );
        assert!(
            handle
                .retain_oauth_plan(
                    permit.epoch,
                    &config,
                    crate::supervisor::OAuthRetryPlan {
                        scopes: vec!["mcp.new".into()],
                        www_authenticate: Some(challenge.clone()),
                    }
                )
                .await
        );
        let stale_config = http_config(&old.url, HttpAuth::None);
        let stale_challenge = format!(
            "Bearer error=\"insufficient_scope\", scope=\"mcp.old\", resource_metadata=\"{}/old-metadata\"",
            old.base()
        );
        assert!(
            !handle
                .retain_oauth_plan(
                    permit.epoch,
                    &stale_config,
                    crate::supervisor::OAuthRetryPlan {
                        scopes: vec!["mcp.old".into()],
                        www_authenticate: Some(stale_challenge.clone()),
                    }
                )
                .await
        );
        let error = manager
            .recover_oauth_for_config(
                "remote",
                &handle,
                permit.epoch,
                crate::OAuthRecoveryKind::StepUp {
                    www_authenticate: stale_challenge,
                },
                &stale_config,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, crate::McpToolCallError::Failed(message) if message.contains("superseded"))
        );
        let plan = handle.oauth_retry_plan(permit.epoch).await.unwrap();
        assert_eq!(plan.scopes, vec!["mcp.new"]);
        assert_eq!(plan.www_authenticate.as_deref(), Some(challenge.as_str()));
        assert!(old.recorded_for_path("/old-metadata").is_empty());
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn hung_handshake_can_be_reconfigured_or_shutdown_without_releasing_rpc() {
        for (listing, shutdown) in [(false, false), (true, false), (false, true), (true, true)] {
            let old = TestServer::start(handshake_responses("old-session")).await;
            let manager = Arc::new(McpClientManager::default());
            let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
            let release = Arc::new(tokio::sync::Semaphore::new(0));
            if listing {
                *old.routes.tools_list_gate.lock().unwrap() = Some((started, Arc::clone(&release)));
            } else {
                *old.routes.initialize_gate.lock().unwrap() = Some((started, Arc::clone(&release)));
            }
            manager
                .reload_from_configs(vec![(
                    "remote".into(),
                    http_config(&old.url, HttpAuth::None),
                )])
                .await;
            phoenix_time::timer::timeout(Duration::from_secs(5), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let replacement = TestServer::start(handshake_responses("new-session")).await;
            let desired = http_config(
                &replacement.url,
                HttpAuth::Static(StaticCred::Bearer("static-token".into())),
            );
            if shutdown {
                phoenix_time::timer::timeout(Duration::from_secs(5), manager.shutdown())
                    .await
                    .unwrap();
                assert!(manager.servers.read().await.is_empty());
            } else {
                let result = phoenix_time::timer::timeout(
                    Duration::from_secs(5),
                    manager.reload_from_configs(vec![("remote".into(), desired.clone())]),
                )
                .await
                .unwrap();
                assert!(result.failed.is_empty(), "{:?}", result.failed);
                assert_eq!(
                    manager.servers.read().await["remote"].snapshot().config,
                    desired
                );
                assert!(manager.servers.read().await["remote"].snapshot().is_ready());
            }
            old.push_responses(vec![delete_ack()]);
            release.add_permits(1);
            manager.await_background_tasks().await;
            assert!(pending_auth_url(&manager).await.is_none());
            if !shutdown {
                replacement.push_responses(vec![delete_ack()]);
                manager.shutdown().await;
            }
            assert_eq!(
                old.requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|r| r.http_method() == "DELETE")
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn replacement_oauth_connection_cannot_publish_a_flow_after_reload() {
        let old = TestServer::start(handshake_responses("old-session")).await;
        let manager = ready_refreshable_manager(&old).await;
        old.route("/token", token_response("at-2", Some("rt-2"), None));
        old.push_responses(vec![unauthorized(&old), delete_ack(), unauthorized(&old)]);
        let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        *old.routes.initialize_gate.lock().unwrap() = Some((started, Arc::clone(&release)));
        let call = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .call_tool("remote", "report", serde_json::json!({}))
                    .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            manager.oauth.mutation_gate("remote").try_lock().is_ok(),
            "replacement initialize must allow configuration supersession"
        );

        let replacement = TestServer::start(handshake_responses("new-session")).await;
        let config = http_config(
            &replacement.url,
            HttpAuth::Static(StaticCred::Bearer("static-token".into())),
        );
        let reload = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .reload_from_configs(vec![("remote".into(), config)])
                    .await
            }
        });
        let result = phoenix_time::timer::timeout(Duration::from_secs(5), reload)
            .await
            .unwrap()
            .unwrap();
        assert!(result.failed.is_empty(), "{:?}", result.failed);
        release.add_permits(1);
        let _ = phoenix_time::timer::timeout(Duration::from_secs(5), call)
            .await
            .unwrap()
            .unwrap();
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_none());
        assert!(pending_auth_url(&manager).await.is_none());
        assert!(!manager.oauth.pending.lock().unwrap().contains_key("remote"));
        let statuses = manager.status().await;
        assert_eq!(statuses[0].state, crate::McpConnState::Ready);
        replacement.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn oauth_refresh_mutations_are_serialized_with_reload_for_success_and_rejection() {
        for (rejected, background_retry) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let server = TestServer::start(handshake_responses("sess-1")).await;
            let manager = ready_refreshable_manager(&server).await;
            *server.routes.delete_bearer.lock().unwrap() = None;
            let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
            let release = Arc::new(tokio::sync::Semaphore::new(0));

            let response = if rejected {
                let mut response = json_doc(&serde_json::json!({"error": "invalid_grant"}));
                response.status = 400;
                response
            } else {
                token_response("at-2", Some("rt-2"), None)
            };
            let responses = if background_retry {
                vec![status_response(503, &[]), response]
            } else {
                vec![response]
            };
            server.route_seq("/token", responses);
            server.push_responses(vec![unauthorized(&server), delete_ack()]);
            server.push_responses(handshake_responses("sess-2"));
            server.push_responses(vec![delete_ack()]);
            let call = if background_retry {
                let error = manager
                    .call_tool("remote", "report", serde_json::json!({}))
                    .await
                    .unwrap_err();
                assert!(error.contains("refresh failed"), "{error}");
                *server.routes.token_gate.lock().unwrap() = Some((started, Arc::clone(&release)));
                tokio::spawn({
                    let manager = Arc::clone(&manager);
                    async move {
                        manager.await_background_tasks().await;
                    }
                })
            } else {
                *server.routes.token_gate.lock().unwrap() = Some((started, Arc::clone(&release)));
                tokio::spawn({
                    let manager = Arc::clone(&manager);
                    async move {
                        let _ = manager
                            .call_tool("remote", "report", serde_json::json!({}))
                            .await;
                    }
                })
            };
            phoenix_time::timer::timeout(Duration::from_secs(15), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let handle = manager.servers.read().await.get("remote").unwrap().clone();
            let new_token = stored_token(
                &server,
                "new-config-token",
                Some("new-config-refresh"),
                &["mcp.read"],
                far_future(),
            );
            let reload = tokio::spawn({
                let manager = Arc::clone(&manager);
                let config = http_config(&server.url, HttpAuth::None);
                let handle = handle.clone();
                async move {
                    let gate = manager.oauth.mutation_gate("remote");
                    let _serial = gate.lock().await;
                    manager.cancel_pending_oauth_flow("remote").await;
                    handle.reconfigure(config).await.unwrap();
                    manager
                        .oauth
                        .store()
                        .replace_token(&new_token)
                        .await
                        .unwrap();
                }
            });
            assert!(
                manager.oauth.mutation_gate("remote").try_lock().is_err(),
                "in-flight recovery owns the mutation fence"
            );
            release.add_permits(1);
            phoenix_time::timer::timeout(Duration::from_secs(5), reload)
                .await
                .unwrap()
                .unwrap();
            phoenix_time::timer::timeout(Duration::from_secs(5), call)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                manager
                    .oauth
                    .store()
                    .token("remote")
                    .await
                    .unwrap()
                    .unwrap()
                    .token
                    .access_token,
                "new-config-token"
            );
            assert!(pending_auth_url(&manager).await.is_none());
            assert!(!manager.oauth.pending.lock().unwrap().contains_key("remote"));
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn transient_oauth_refresh_retries_before_session_cleanup() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        server.route_seq(
            "/token",
            vec![
                status_response(503, &[]),
                token_response("at-2", Some("rt-2"), None),
            ],
        );
        server.push_responses(vec![unauthorized(&server), delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        let error = manager
            .call_tool("remote", "report", serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(error.contains("refresh failed"), "{error}");
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        assert!(matches!(
            handle.snapshot().state,
            crate::supervisor::SupervisorState::Recovering
        ));
        assert!(server
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.http_method() != "DELETE"));
        phoenix_time::timer::timeout(Duration::from_secs(15), handle.wait_for_settled())
            .await
            .unwrap();
        assert!(handle.snapshot().is_ready());
        {
            let requests = server.requests.lock().unwrap();
            assert_eq!(requests.iter().filter(|r| r.path() == "/token").count(), 2);
            let deletion = requests
                .iter()
                .find(|r| r.http_method() == "DELETE")
                .unwrap();
            assert_eq!(deletion.header("authorization"), Some("Bearer at-2"));
        }
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn non_json_refresh_rejections_discard_the_grant_and_offer_owned_sign_in() {
        for status in [400, 401, 403] {
            for body in ["", "<html>grant rejected</html>"] {
                let server = TestServer::start(handshake_responses("sess-1")).await;
                let manager = ready_refreshable_manager(&server).await;
                let mut response = status_response(status, &[("content-type", "text/html")]);
                response.body = body.into();
                server.route("/token", response);
                server.push_responses(vec![unauthorized(&server)]);
                let error = manager
                    .call_tool("remote", "report", serde_json::json!({}))
                    .await
                    .unwrap_err();
                assert!(
                    error.contains("re-authorize from MCP status"),
                    "{status}: {error}"
                );
                assert!(manager
                    .oauth
                    .store()
                    .token("remote")
                    .await
                    .unwrap()
                    .is_none());
                assert!(pending_auth_url(&manager).await.is_some());
                assert!(manager
                    .oauth
                    .pending
                    .lock()
                    .unwrap()
                    .get("remote")
                    .unwrap()
                    .owner
                    .is_some());
                assert_eq!(server.recorded_for_path("/token").len(), 1);
                manager.shutdown().await;
            }
        }
    }

    #[tokio::test]
    async fn malformed_successful_refresh_keeps_the_grant_and_fails_without_sign_in() {
        for body in [
            "<html>not a token</html>",
            "{}",
            r#"{"access_token":"at-2","token_type":"DPoP"}"#,
        ] {
            let server = TestServer::start(handshake_responses("sess-1")).await;
            let manager = ready_refreshable_manager(&server).await;
            let mut response = status_response(200, &[("content-type", "application/json")]);
            response.body = body.into();
            server.route("/token", response);
            server.push_responses(vec![unauthorized(&server)]);
            manager
                .call_tool("remote", "report", serde_json::json!({}))
                .await
                .unwrap_err();
            assert_eq!(
                manager
                    .oauth
                    .store()
                    .token("remote")
                    .await
                    .unwrap()
                    .unwrap()
                    .token
                    .access_token,
                "at-1"
            );
            assert_eq!(manager.status().await[0].state, crate::McpConnState::Failed);
            assert!(pending_auth_url(&manager).await.is_none());
            assert_eq!(server.recorded_for_path("/token").len(), 1);
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn delayed_replacement_refreshes_only_after_expiry_or_a_new_challenge() {
        for case in ["expired", "changed_scope", "same_challenge"] {
            let server = TestServer::start(handshake_responses("sess-1")).await;
            let manager = ready_refreshable_manager(&server).await;
            let handle = manager.servers.read().await.get("remote").unwrap().clone();
            let crate::supervisor::RecoveryClaim::Leader(permit) =
                handle.claim_oauth_recovery(0).await
            else {
                panic!("OAuth recovery owner");
            };
            server.route_seq(
                "/token",
                vec![
                    token_response("at-2", Some("rt-2"), None),
                    token_response("at-3", Some("rt-3"), None),
                ],
            );
            let challenge = format!(
                "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\", scope=\"mcp.read\"",
                server.base()
            );
            server.push_responses(vec![delete_ack()]);
            let outcome = manager
                .refresh_authorized_server("remote", &handle, &permit, Some(&challenge))
                .await;
            server.push_responses(vec![status_response(503, &[])]);
            manager
                .finish_oauth_refresh("remote", &handle, &permit, outcome)
                .await
                .unwrap_err();
            assert!(handle.snapshot().next_retry_at.is_some());
            if case == "expired" {
                let mut token = manager
                    .oauth
                    .store()
                    .token("remote")
                    .await
                    .unwrap()
                    .unwrap();
                token.token.expires_at = 1;
                assert!(manager
                    .oauth
                    .store()
                    .refresh_token(token.grant_id, &token.token)
                    .await
                    .unwrap());
            }
            let next_challenge = if case == "changed_scope" {
                challenge.replace("mcp.read", "mcp.write")
            } else {
                challenge.clone()
            };
            server.push_responses(vec![status_response(
                401,
                &[("www-authenticate", &next_challenge)],
            )]);
            if case != "same_challenge" {
                server.push_responses(handshake_responses("sess-2"));
            }
            phoenix_time::timer::timeout(Duration::from_secs(15), manager.await_background_tasks())
                .await
                .unwrap();
            if case == "same_challenge" {
                assert_eq!(
                    manager.status().await[0].state,
                    crate::McpConnState::Unauthorized
                );
                assert!(pending_auth_url(&manager).await.is_some());
                assert_eq!(server.recorded_for_path("/token").len(), 1);
            } else {
                assert_eq!(
                    manager.status().await[0].state,
                    crate::McpConnState::Ready,
                    "{case}"
                );
                assert!(pending_auth_url(&manager).await.is_none());
                let grants = server.recorded_for_path("/token");
                assert_eq!(grants.len(), 2, "{case}");
                assert!(grants[1].1.contains("refresh_token=rt-2"));
            }
            *server.routes.delete_bearer.lock().unwrap() = None;
            server.push_responses(vec![delete_ack()]);
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn refresh_rejection_discards_token_and_reprompts() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&server.base()))
            .await
            .unwrap();
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-1",
                Some("rt-dead"),
                &["mcp.read"],
                far_future(),
            ))
            .await
            .unwrap();
        let mcp = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        *server.routes.delete_bearer.lock().unwrap() = Some("Bearer at-2".to_string());
        install_oauth_discovery(&server, true);
        server.route(
            "/token",
            CannedResponse {
                status: 400,
                headers: vec![("content-type".to_string(), "application/json".to_string())],
                body: serde_json::json!({"error": "invalid_grant"}).to_string(),
                delay_ms: 0,
                echo_result: None,
            },
        );
        server.push_responses(vec![unauthorized(&server), delete_ack()]);

        let err = manager
            .call_tool("remote", "report", serde_json::json!({}))
            .await
            .expect_err("dead grant chain must surface");
        assert!(err.contains("re-authorize from MCP status"), "got: {err}");

        // TokenRefreshFailed: row discarded, server unauthorized with a fresh
        // flow surfaced (REQ-MCP-012), and the server left the map.
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_none());
        assert!(pending_auth_url(&manager).await.is_some());
        assert!(matches!(
            manager
                .servers
                .read()
                .await
                .get("remote")
                .expect("supervisor retained")
                .snapshot()
                .state,
            crate::supervisor::SupervisorState::Recovering
        ));
        let auth_url = pending_auth_url(&manager).await.unwrap();
        let state = query_params(&auth_url).remove("state").unwrap();
        server.route("/token", token_response("at-2", Some("rt-2"), None));
        server.push_responses(handshake_responses("sess-2"));
        manager
            .complete_oauth_authorization(&state, "fresh-code", Some(&server.base()))
            .await
            .unwrap();
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        phoenix_time::timer::timeout(Duration::from_secs(5), handle.wait_for_settled())
            .await
            .unwrap();
        assert!(handle.snapshot().is_ready());
        let deletes: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.http_method() == "DELETE")
            .map(|r| r.header("authorization").map(str::to_string))
            .collect();
        assert_eq!(deletes, vec![Some("Bearer at-2".to_string())]);
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn queued_removal_uses_the_bearer_recovered_by_refresh() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        *server.routes.token_gate.lock().unwrap() = Some((started, Arc::clone(&release)));
        server.route("/token", token_response("at-2", Some("rt-2"), None));
        server.push_responses(vec![unauthorized(&server), delete_ack()]);
        let call = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move {
                manager
                    .call_tool("remote", "report", serde_json::json!({}))
                    .await
            }
        });
        phoenix_time::timer::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let mut removal = Box::pin(manager.reload_from_configs(vec![]));
        assert!(
            futures::poll!(removal.as_mut()).is_pending(),
            "removal waits behind token refresh"
        );
        release.add_permits(1);
        let result = phoenix_time::timer::timeout(Duration::from_secs(5), removal)
            .await
            .unwrap();
        assert!(result.failed.is_empty());
        assert_eq!(result.removed, vec!["remote"]);
        let _ = phoenix_time::timer::timeout(Duration::from_secs(5), call)
            .await
            .unwrap()
            .unwrap();
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_none());
        assert!(!manager.servers.read().await.contains_key("remote"));
        let requests = server.requests.lock().unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.rpc_method() == "initialize")
                .count(),
            1
        );
        let deletion = requests
            .iter()
            .find(|r| r.http_method() == "DELETE")
            .unwrap();
        assert_eq!(deletion.header("authorization"), Some("Bearer at-2"));
    }

    #[tokio::test]
    async fn slow_connection_does_not_block_another_servers_oauth_refresh() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        let slow = TestServer::start(handshake_responses("slow-session")).await;
        let (started, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Semaphore::new(0));
        *slow.routes.initialize_gate.lock().unwrap() = Some((started, Arc::clone(&release)));
        let config = manager
            .servers
            .read()
            .await
            .get("remote")
            .unwrap()
            .snapshot()
            .config;
        let result = manager
            .reload_from_configs(vec![
                ("remote".into(), config),
                ("slow".into(), http_config(&slow.url, HttpAuth::None)),
            ])
            .await;
        assert!(result.failed.is_empty());
        phoenix_time::timer::timeout(Duration::from_secs(5), started_rx.recv())
            .await
            .unwrap()
            .unwrap();
        server.route("/token", token_response("at-2", Some("rt-2"), None));
        server.push_responses(vec![unauthorized(&server), delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        server.push_responses(vec![echo_id_response(
            &serde_json::json!({"content": [{"type":"text","text":"ok"}]}),
        )]);
        let output = phoenix_time::timer::timeout(
            Duration::from_secs(5),
            manager.call_tool("remote", "report", serde_json::json!({})),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(output, "ok");
        release.add_permits(1);
        manager.await_background_tasks().await;
        server.push_responses(vec![delete_ack()]);
        slow.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn oauth_prompt_binds_cleanup_owner_before_recovery_returns() {
        for step_up in [false, true] {
            let server = TestServer::start(handshake_responses("sess-1")).await;
            let manager = ready_refreshable_manager(&server).await;
            let handle = manager.servers.read().await.get("remote").unwrap().clone();
            let crate::supervisor::RecoveryClaim::Leader(permit) =
                handle.claim_oauth_recovery(0).await
            else {
                panic!("OAuth recovery owner");
            };
            if step_up {
                manager
                    .step_up_authorization(
                        "remote",
                        &handle,
                        &permit,
                        "Bearer error=\"insufficient_scope\", scope=\"write\"",
                    )
                    .await
                    .unwrap();
            } else {
                let mut rejected = json_doc(&serde_json::json!({"error": "invalid_grant"}));
                rejected.status = 400;
                server.route("/token", rejected);
                let outcome = manager
                    .refresh_authorized_server("remote", &handle, &permit, None)
                    .await;
                assert!(matches!(outcome, crate::RefreshServerOutcome::Reprompt(_)));
            }
            let auth_url = pending_auth_url(&manager).await.unwrap();
            {
                let flows = manager.oauth.pending.lock().unwrap();
                let (owner, epoch) = flows
                    .get("remote")
                    .unwrap()
                    .owner
                    .as_ref()
                    .expect("published flow owns recovery");
                assert!(owner.same_actor(&handle));
                assert_eq!(*epoch, permit.epoch);
            }
            assert_eq!(
                handle.snapshot().pending_oauth_url.as_deref(),
                Some(auth_url.as_str())
            );
            let state = query_params(&auth_url).remove("state").unwrap();
            server.route("/token", token_response("at-2", Some("rt-2"), None));
            server.push_responses(vec![delete_ack()]);
            server.push_responses(handshake_responses("sess-2"));
            manager
                .complete_oauth_authorization(&state, "fast-code", Some(&server.base()))
                .await
                .unwrap();
            phoenix_time::timer::timeout(Duration::from_secs(5), handle.wait_for_settled())
                .await
                .unwrap();
            manager
                .wait_for_ready(
                    &handle,
                    &tokio_util::sync::CancellationToken::new(),
                    crate::McpCatalog::Ordinary,
                )
                .await
                .unwrap();
            assert!(pending_auth_url(&manager).await.is_none());
            let deletes: Vec<_> = server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.http_method() == "DELETE")
                .map(|request| request.header("authorization").map(str::to_string))
                .collect();
            assert_eq!(deletes, vec![Some("Bearer at-2".into())]);
            server.push_responses(vec![delete_ack()]);
            manager.shutdown().await;
        }
    }

    struct FailOnceDeleteStore {
        inner: Arc<dyn crate::OAuthStore>,
        fail_next: std::sync::atomic::AtomicBool,
        fail_cancellation: bool,
    }

    #[async_trait]
    impl crate::OAuthStore for FailOnceDeleteStore {
        async fn record_removal(&self, name: &str) -> Result<(), String> {
            self.inner.record_removal(name).await
        }
        async fn pending_removals(&self) -> Result<Vec<String>, String> {
            self.inner.pending_removals().await
        }
        async fn cancel_removal(&self, name: &str) -> Result<(), String> {
            if self.fail_cancellation && self.fail_next.swap(false, Ordering::SeqCst) {
                return Err("injected removal cancellation failure".into());
            }
            self.inner.cancel_removal(name).await
        }
        async fn complete_removal(&self, name: &str) -> Result<(), String> {
            if self.fail_next.swap(false, Ordering::SeqCst) {
                return Err("injected token deletion failure".into());
            }
            self.inner.complete_removal(name).await
        }
        async fn registration(
            &self,
            issuer: &str,
        ) -> Result<Option<OAuthRegistrationRecord>, String> {
            self.inner.registration(issuer).await
        }
        async fn upsert_registration(
            &self,
            record: &OAuthRegistrationRecord,
        ) -> Result<(), String> {
            self.inner.upsert_registration(record).await
        }
        async fn loopback_registration(
            &self,
            auth_server: &str,
            redirect_uri: &str,
        ) -> Result<Option<oauth::LoopbackRegistration>, String> {
            self.inner
                .loopback_registration(auth_server, redirect_uri)
                .await
        }

        async fn loopback_registration_by_id(
            &self,
            id: i64,
        ) -> Result<oauth::LoopbackRegistration, String> {
            self.inner.loopback_registration_by_id(id).await
        }

        async fn retain_loopback_registration(
            &self,
            record: &OAuthRegistrationRecord,
        ) -> Result<oauth::LoopbackRegistration, String> {
            self.inner.retain_loopback_registration(record).await
        }

        async fn token(&self, name: &str) -> Result<Option<OAuthTokenRecord>, String> {
            self.inner.token(name).await
        }
        async fn native_grant_candidate(
            &self,
            name: &str,
            resource: &str,
        ) -> Result<Option<oauth::NativeOAuthGrantCandidate>, String> {
            self.inner.native_grant_candidate(name, resource).await
        }
        async fn replace_token(&self, token: &OAuthTokenWrite) -> Result<McpOAuthGrantId, String> {
            self.inner.replace_token(token).await
        }
        async fn refresh_token(
            &self,
            predecessor: McpOAuthGrantId,
            token: &OAuthTokenWrite,
        ) -> Result<bool, String> {
            self.inner.refresh_token(predecessor, token).await
        }
        async fn delete_grant(
            &self,
            name: &str,
            predecessor: McpOAuthGrantId,
        ) -> Result<(), String> {
            self.inner.delete_grant(name, predecessor).await
        }
        async fn delete_token(&self, name: &str) -> Result<(), String> {
            if self.fail_next.swap(false, Ordering::SeqCst) {
                return Err("injected token deletion failure".into());
            }
            self.inner.delete_token(name).await
        }
    }

    struct FailingTokenStore {
        inner: Arc<dyn crate::OAuthStore>,
        fail_replace: bool,
        failures_remaining: std::sync::atomic::AtomicUsize,
        fail_lookup: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl crate::OAuthStore for FailingTokenStore {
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
        async fn registration(
            &self,
            issuer: &str,
        ) -> Result<Option<OAuthRegistrationRecord>, String> {
            self.inner.registration(issuer).await
        }
        async fn upsert_registration(
            &self,
            record: &OAuthRegistrationRecord,
        ) -> Result<(), String> {
            self.inner.upsert_registration(record).await
        }
        async fn loopback_registration(
            &self,
            auth_server: &str,
            redirect_uri: &str,
        ) -> Result<Option<oauth::LoopbackRegistration>, String> {
            self.inner
                .loopback_registration(auth_server, redirect_uri)
                .await
        }

        async fn loopback_registration_by_id(
            &self,
            id: i64,
        ) -> Result<oauth::LoopbackRegistration, String> {
            self.inner.loopback_registration_by_id(id).await
        }

        async fn retain_loopback_registration(
            &self,
            record: &OAuthRegistrationRecord,
        ) -> Result<oauth::LoopbackRegistration, String> {
            self.inner.retain_loopback_registration(record).await
        }

        async fn token(&self, name: &str) -> Result<Option<OAuthTokenRecord>, String> {
            if self.fail_lookup.load(Ordering::SeqCst) {
                return Err("injected token lookup failure".into());
            }
            self.inner.token(name).await
        }
        async fn native_grant_candidate(
            &self,
            name: &str,
            resource: &str,
        ) -> Result<Option<oauth::NativeOAuthGrantCandidate>, String> {
            self.inner.native_grant_candidate(name, resource).await
        }
        async fn replace_token(&self, token: &OAuthTokenWrite) -> Result<McpOAuthGrantId, String> {
            if self.fail_replace {
                return Err("fixture-private-storage-error".into());
            }
            self.inner.replace_token(token).await
        }
        async fn refresh_token(
            &self,
            predecessor: McpOAuthGrantId,
            token: &OAuthTokenWrite,
        ) -> Result<bool, String> {
            if self
                .failures_remaining
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                return Err("injected token persistence failure".into());
            }
            self.inner.refresh_token(predecessor, token).await
        }
        async fn delete_grant(
            &self,
            name: &str,
            predecessor: McpOAuthGrantId,
        ) -> Result<(), String> {
            self.inner.delete_grant(name, predecessor).await
        }
        async fn delete_token(&self, name: &str) -> Result<(), String> {
            self.inner.delete_token(name).await
        }
    }

    #[tokio::test]
    async fn oauth_refresh_persistence_retry_does_not_repeat_rotating_grant() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        manager.set_oauth_store(Arc::new(FailingTokenStore {
            fail_replace: false,
            inner: manager.oauth.store(),
            failures_remaining: std::sync::atomic::AtomicUsize::new(2),
            fail_lookup: std::sync::atomic::AtomicBool::new(false),
        }));
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        let crate::supervisor::RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await
        else {
            panic!("OAuth recovery owner");
        };
        server.route("/token", token_response("at-2", Some("rt-2"), None));
        let outcome = manager
            .refresh_authorized_server("remote", &handle, &permit, None)
            .await;
        assert!(matches!(
            outcome,
            crate::RefreshServerOutcome::Transient(..)
        ));
        let mut rejected = json_doc(&serde_json::json!({"error": "invalid_grant"}));
        rejected.status = 400;
        server.route("/token", rejected);
        let outcome = manager
            .refresh_authorized_server("remote", &handle, &permit, None)
            .await;
        assert!(matches!(
            outcome,
            crate::RefreshServerOutcome::Transient(..)
        ));
        assert_eq!(
            manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .unwrap()
                .token
                .access_token,
            "at-1"
        );
        assert!(!server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.http_method() == "DELETE"));
        server.push_responses(vec![delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        let outcome = manager
            .refresh_authorized_server("remote", &handle, &permit, None)
            .await;
        assert!(matches!(outcome, crate::RefreshServerOutcome::Refreshed(_)));
        manager
            .finish_oauth_refresh("remote", &handle, &permit, outcome)
            .await
            .unwrap();
        assert!(handle.snapshot().is_ready());
        assert!(pending_auth_url(&manager).await.is_none());
        let token = manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(token.token.access_token, "at-2");
        assert_eq!(token.token.refresh_token.as_deref(), Some("rt-2"));
        assert!(manager
            .oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .is_empty());
        assert_eq!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.request_line.starts_with("POST /token "))
                .count(),
            1
        );
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn retained_oauth_refresh_cannot_overwrite_a_replacement_grant() {
        for retry_with_stale_snapshot in [false, true] {
            let server = TestServer::start(vec![]).await;
            install_oauth_discovery(&server, false);
            server.route(
                "/token",
                token_response("rotated-at", Some("rotated-rt"), None),
            );
            let oauth = crate::OAuthRuntime::default();
            oauth
                .store()
                .upsert_registration(&none_registration(&server.base()))
                .await
                .unwrap();
            let original = stored_token(&server, "old-at", Some("old-rt"), &["read"], far_future());
            oauth.store().replace_token(&original).await.unwrap();
            let original = oauth.store().token("remote").await.unwrap().unwrap();
            let inner = oauth.store();
            *oauth.store.write().unwrap() = Arc::new(FailingTokenStore {
                fail_replace: false,
                inner,
                failures_remaining: std::sync::atomic::AtomicUsize::new(1),
                fail_lookup: std::sync::atomic::AtomicBool::new(false),
            });
            assert!(matches!(
                crate::oauth_refresh(&oauth, "remote", &server.url, None, &original, None).await,
                Err(crate::RefreshFailure::Transient(..))
            ));
            assert_eq!(
                oauth.unpersisted_refresh_tokens.lock().unwrap()["remote"].predecessor,
                original.grant_id
            );

            let replacement = OAuthTokenWrite {
                consent_request: None,
                scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
                access_token: "replacement-at".into(),
                refresh_token: None,
                ..original.token.clone()
            };
            let replacement_id = oauth.store().replace_token(&replacement).await.unwrap();
            assert_ne!(replacement_id, original.grant_id);
            let current = oauth.store().token("remote").await.unwrap().unwrap();
            let outcome = if retry_with_stale_snapshot {
                crate::oauth_refresh(&oauth, "remote", &server.url, None, &original, None).await
            } else {
                crate::oauth_refresh(&oauth, "remote", &server.url, None, &current, None).await
            };
            if retry_with_stale_snapshot {
                assert!(matches!(outcome, Err(crate::RefreshFailure::Transient(..))));
            } else {
                assert!(matches!(outcome, Err(crate::RefreshFailure::Rejected(_))));
            }
            assert!(oauth.unpersisted_refresh_tokens.lock().unwrap().is_empty());
            let saved = oauth.store().token("remote").await.unwrap().unwrap();
            assert_eq!(saved.grant_id, replacement_id);
            assert!(saved.token == replacement);
            assert_eq!(
                server
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|request| request.request_line.starts_with("POST /token "))
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn configuration_invalidates_unpersisted_refresh_even_when_store_lookup_fails() {
        let server = TestServer::start(vec![]).await;
        let manager = McpClientManager::new();
        let token = stored_token(&server, "at-2", Some("rt-2"), &["read"], far_future());
        manager
            .oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .insert(
                "remote".into(),
                crate::PendingTokenRefresh {
                    broker: None,
                    exact_scope_encoding: true,
                    predecessor: McpOAuthGrantId::generate(),
                    token,
                },
            );
        manager.set_oauth_store(Arc::new(FailingTokenStore {
            fail_replace: false,
            inner: manager.oauth.store(),
            failures_remaining: std::sync::atomic::AtomicUsize::new(0),
            fail_lookup: std::sync::atomic::AtomicBool::new(true),
        }));
        let old = http_config(&server.url, HttpAuth::None);
        let new = http_config(
            &server.url,
            HttpAuth::Static(crate::StaticCred::Bearer("configured".into())),
        );
        manager
            .invalidate_oauth_on_config_change("remote", &old, &new)
            .await
            .unwrap_err();
        assert!(manager
            .oauth
            .unpersisted_refresh_tokens
            .lock()
            .unwrap()
            .is_empty());
        assert!(server.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rejected_refresh_with_unstartable_authorization_settles_failed() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        *manager.oauth.redirect_base.lock().unwrap() = None;
        let mut rejected = json_doc(&serde_json::json!({"error": "invalid_grant"}));
        rejected.status = 400;
        server.route("/token", rejected);
        server.push_responses(vec![unauthorized(&server)]);
        let error = manager
            .call_tool("remote", "report", serde_json::json!({}))
            .await
            .unwrap_err();
        assert!(
            error.contains("re-authorization could not start"),
            "{error}"
        );
        assert!(pending_auth_url(&manager).await.is_none());
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Failed);
        phoenix_time::timer::timeout(Duration::from_secs(1), manager.await_background_tasks())
            .await
            .unwrap();
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        let config = handle.snapshot().config;
        manager
            .reload_from_configs(vec![("remote".into(), config)])
            .await;
        assert!(pending_auth_url(&manager).await.is_some());
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn unstartable_step_up_preserves_scope_union_for_explicit_retry() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        *manager.oauth.redirect_base.lock().unwrap() = None;
        let error = manager
            .recover_oauth(
                "remote",
                &handle,
                0,
                crate::OAuthRecoveryKind::StepUp {
                    www_authenticate: "Bearer error=\"insufficient_scope\", scope=\"write\"".into(),
                },
            )
            .await
            .unwrap_err();
        assert!(format!("{error:?}").contains("re-authorization could not start"));
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Failed);
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        manager
            .reload_from_configs(vec![("remote".into(), handle.snapshot().config)])
            .await;
        let params = query_params(&pending_auth_url(&manager).await.unwrap());
        let scopes = params["scope"]
            .split_whitespace()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(scopes, ["mcp.read", "write"].into_iter().collect());
        assert_eq!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.request_line.starts_with("DELETE "))
                .count(),
            1
        );
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn denied_authorization_retry_preserves_challenge_directed_discovery() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let issuer = TestServer::start(vec![]).await;
        install_oauth_discovery(&issuer, true);
        let manager = ready_refreshable_manager(&server).await;
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&issuer.base()))
            .await
            .unwrap();
        for path in [
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-protected-resource",
            "/.well-known/oauth-authorization-server",
            "/.well-known/openid-configuration",
        ] {
            server.route(path, status_response(404, &[]));
        }
        server.route("/custom-prm", json_doc(&serde_json::json!({
            "resource": server.url, "authorization_servers": [issuer.base()], "scopes_supported": ["mcp.read"]
        })));
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        let crate::supervisor::RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await
        else {
            panic!("OAuth owner");
        };
        manager
            .step_up_authorization(
                "remote",
                &handle,
                &permit,
                &format!(
                    "Bearer resource_metadata=\"{}/custom-prm\", scope=\"write\"",
                    server.base()
                ),
            )
            .await
            .unwrap();
        let first = query_params(&pending_auth_url(&manager).await.unwrap());
        manager
            .fail_oauth_authorization(&first["state"], Some(&issuer.base()))
            .await
            .unwrap();
        manager
            .reload_from_configs(vec![("remote".into(), permit.config)])
            .await;
        let second = query_params(&pending_auth_url(&manager).await.unwrap());
        assert_ne!(first["state"], second["state"]);
        assert_eq!(server.recorded_for_path("/custom-prm").len(), 2);
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn replacement_handshake_reauthorization_is_owned_and_visible() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        server.route_seq(
            "/token",
            vec![
                token_response("at-2", Some("rt-2"), None),
                token_response("at-3", Some("rt-3"), None),
            ],
        );
        server.push_responses(vec![
            unauthorized(&server),
            delete_ack(),
            unauthorized(&server),
        ]);
        manager
            .call_tool("remote", "report", serde_json::json!({}))
            .await
            .unwrap_err();
        assert_eq!(
            manager.status().await[0].state,
            crate::McpConnState::Unauthorized
        );
        let params = query_params(&pending_auth_url(&manager).await.unwrap());
        assert!(manager
            .oauth
            .pending
            .lock()
            .unwrap()
            .get("remote")
            .unwrap()
            .owner
            .is_some());
        server.push_responses(handshake_responses("sess-3"));
        manager
            .complete_oauth_authorization(&params["state"], "code", Some(&server.base()))
            .await
            .unwrap();
        phoenix_time::timer::timeout(Duration::from_secs(5), manager.await_background_tasks())
            .await
            .unwrap();
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn replacement_tools_list_401_and_failed_delete_can_reauthorize() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        let crate::supervisor::RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await
        else {
            panic!("OAuth recovery owner")
        };
        server.route("/token", token_response("at-2", Some("rt-2"), None));
        server.push_responses(vec![delete_ack()]);
        let outcome = manager
            .refresh_authorized_server("remote", &handle, &permit, None)
            .await;
        assert!(matches!(outcome, crate::RefreshServerOutcome::Refreshed(_)));
        let mut rejected = json_doc(&serde_json::json!({"error": "invalid_grant"}));
        rejected.status = 400;
        server.route("/token", rejected);
        *server.routes.delete_bearer.lock().unwrap() = None;
        let mut replacement = handshake_responses("sess-2");
        replacement[2] = unauthorized(&server);
        replacement.push(status_response(503, &[]));
        server.push_responses(replacement);
        assert!(manager
            .finish_oauth_refresh("remote", &handle, &permit, outcome)
            .await
            .is_err());
        assert_eq!(
            manager.status().await[0].state,
            crate::McpConnState::Unauthorized
        );
        let params = query_params(&pending_auth_url(&manager).await.unwrap());
        assert!(params["scope"]
            .split_whitespace()
            .any(|scope| scope == "mcp.read"));
        manager
            .fail_oauth_authorization(&params["state"], Some(&server.base()))
            .await
            .unwrap();
        manager
            .reload_from_configs(vec![("remote".into(), permit.config)])
            .await;
        let next = query_params(&pending_auth_url(&manager).await.unwrap());
        assert_ne!(next["state"], params["state"]);
        server.route("/token", token_response("at-3", Some("rt-3"), None));
        server.push_responses(handshake_responses("sess-3"));
        manager
            .complete_oauth_authorization(&next["state"], "code", Some(&server.base()))
            .await
            .unwrap();
        phoenix_time::timer::timeout(Duration::from_secs(5), manager.await_background_tasks())
            .await
            .unwrap();
        assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
        let deletes: Vec<_> = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.http_method() == "DELETE")
            .map(|request| request.header("authorization").map(str::to_owned))
            .collect();
        assert_eq!(
            deletes,
            vec![Some("Bearer at-2".into()), Some("Bearer at-2".into())]
        );
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn startup_refresh_after_successful_teardown_retries_transient_failure() {
        for persistence_failure in [false, true] {
            let server = TestServer::start(vec![]).await;
            server.push_responses(vec![unauthorized(&server)]);
            server.push_responses(handshake_responses("sess-2"));
            install_oauth_discovery(&server, true);
            server.route_seq(
                "/token",
                if persistence_failure {
                    vec![
                        token_response("at-2", Some("rt-2"), None),
                        status_response(400, &[]),
                    ]
                } else {
                    vec![
                        status_response(503, &[]),
                        status_response(503, &[]),
                        token_response("at-2", Some("rt-2"), None),
                    ]
                },
            );
            let manager = McpClientManager::new();
            manager.set_oauth_redirect_base(REDIRECT_BASE.into());
            manager
                .oauth
                .store()
                .upsert_registration(&none_registration(&server.base()))
                .await
                .unwrap();
            manager
                .oauth
                .store()
                .replace_token(&stored_token(
                    &server,
                    "at-1",
                    Some("rt-1"),
                    &["mcp.read"],
                    1,
                ))
                .await
                .unwrap();
            if persistence_failure {
                manager.set_oauth_store(Arc::new(FailingTokenStore {
                    fail_replace: false,
                    inner: manager.oauth.store(),
                    failures_remaining: std::sync::atomic::AtomicUsize::new(2),
                    fail_lookup: std::sync::atomic::AtomicBool::new(false),
                }));
            }
            manager
                .reload_from_configs(vec![(
                    "remote".into(),
                    http_config(&server.url, HttpAuth::None),
                )])
                .await;
            phoenix_time::timer::timeout(Duration::from_secs(25), manager.await_background_tasks())
                .await
                .unwrap();
            assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
            assert!(pending_auth_url(&manager).await.is_none());
            assert_eq!(
                server.recorded_for_path("/token").len(),
                if persistence_failure { 1 } else { 3 }
            );
            assert_eq!(
                manager
                    .oauth
                    .store()
                    .token("remote")
                    .await
                    .unwrap()
                    .unwrap()
                    .token
                    .refresh_token
                    .as_deref(),
                Some("rt-2")
            );
            server.push_responses(vec![delete_ack()]);
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Four refresh/teardown cases share the discovery fixture.
    async fn retained_refresh_continuation_preserves_discovery_and_scopes() {
        for transient in [false, true] {
            for failed_replacement_teardown in [false, true] {
                let server = TestServer::start(vec![]).await;
                let challenge = format!(
                    "Bearer resource_metadata=\"{}/original-metadata\", scope=\"mcp.write\"",
                    server.base()
                );
                let mut initial = handshake_responses("sess-1");
                initial[2] = status_response(401, &[("www-authenticate", &challenge)]);
                server.push_responses(initial);
                server.push_responses(vec![status_response(
                    401,
                    &[("www-authenticate", "Bearer scope=\"mcp.cleanup\"")],
                )]);
                if failed_replacement_teardown {
                    let mut replacement = handshake_responses("sess-2");
                    replacement[2] =
                        status_response(401, &[("www-authenticate", "Bearer scope=\"mcp.extra\"")]);
                    server.push_responses(replacement);
                    server.push_responses(vec![status_response(500, &[])]);
                } else {
                    server.push_responses(vec![status_response(
                        401,
                        &[("www-authenticate", "Bearer scope=\"mcp.extra\"")],
                    )]);
                }
                install_oauth_discovery(&server, true);
                server.route(
                    "/.well-known/oauth-protected-resource/mcp",
                    status_response(404, &[]),
                );
                server.route("/original-metadata",json_doc(&serde_json::json!({"resource":server.url,"authorization_servers":[server.base()],"scopes_supported":["mcp.read"]})));
                server.route_seq(
                    "/token",
                    if transient {
                        vec![
                            status_response(503, &[]),
                            token_response("at-2", Some("rt-2"), Some("mcp.read")),
                            // The later, different scope challenge may refresh
                            // once with rt-2 before falling back to sign-in.
                            status_response(400, &[]),
                        ]
                    } else {
                        vec![token_response("at-2", Some("rt-2"), Some("mcp.read"))]
                    },
                );
                let manager = McpClientManager::new();
                manager.set_oauth_redirect_base(REDIRECT_BASE.into());
                manager
                    .oauth
                    .store()
                    .upsert_registration(&none_registration(&server.base()))
                    .await
                    .unwrap();
                manager
                    .oauth
                    .store()
                    .replace_token(&stored_token(
                        &server,
                        "at-1",
                        Some("rt-1"),
                        &["mcp.read", "mcp.granted"],
                        1,
                    ))
                    .await
                    .unwrap();
                manager
                    .reload_from_configs(vec![(
                        "remote".into(),
                        http_config(&server.url, HttpAuth::None),
                    )])
                    .await;
                phoenix_time::timer::timeout(
                    Duration::from_secs(15),
                    manager.await_background_tasks(),
                )
                .await
                .unwrap();
                assert_eq!(
                    manager.status().await[0].state,
                    crate::McpConnState::Unauthorized
                );
                let params = query_params(&pending_auth_url(&manager).await.unwrap());
                assert_eq!(
                    params["scope"]
                        .split_whitespace()
                        .collect::<std::collections::BTreeSet<_>>(),
                    ["mcp.read", "mcp.write", "mcp.extra", "mcp.granted"]
                        .into_iter()
                        .collect()
                );
                assert_eq!(
                    server.recorded_for_path("/token").len(),
                    if transient { 3 } else { 1 }
                );
                assert!(server.recorded_for_path("/original-metadata").len() >= 2);
                let deletes: Vec<_> = server
                    .requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|request| request.http_method() == "DELETE")
                    .map(|request| request.header("authorization").map(str::to_owned))
                    .collect();
                assert_eq!(deletes[0], Some("Bearer at-1".into()));
                assert!(deletes[1..]
                    .iter()
                    .all(|bearer| bearer.as_deref() == Some("Bearer at-2")));
                server.push_responses(vec![delete_ack()]);
                manager.shutdown().await;
            }
        }
    }

    #[tokio::test]
    async fn startup_tools_list_401_and_failed_delete_refresh_silently() {
        for transient in [false, true] {
            let server = TestServer::start(vec![]).await;
            let mut initial = handshake_responses("sess-1");
            initial[2] = unauthorized(&server);
            server.push_responses(initial);
            server.push_responses(vec![delete_ack()]);
            server.push_responses(handshake_responses("sess-2"));
            install_oauth_discovery(&server, true);
            if transient {
                server.route_seq(
                    "/token",
                    vec![
                        status_response(503, &[]),
                        token_response("at-2", Some("rt-2"), None),
                    ],
                );
            } else {
                server.route("/token", token_response("at-2", Some("rt-2"), None));
            }
            *server.routes.delete_bearer.lock().unwrap() = None;
            let manager = McpClientManager::new();
            manager.set_oauth_redirect_base(REDIRECT_BASE.into());
            manager
                .oauth
                .store()
                .upsert_registration(&none_registration(&server.base()))
                .await
                .unwrap();
            manager
                .oauth
                .store()
                .replace_token(&stored_token(
                    &server,
                    "at-1",
                    Some("rt-1"),
                    &["mcp.read"],
                    1,
                ))
                .await
                .unwrap();
            let result = manager
                .reload_from_configs(vec![(
                    "remote".into(),
                    http_config(&server.url, HttpAuth::None),
                )])
                .await;
            assert_eq!(result.added, vec!["remote"]);
            phoenix_time::timer::timeout(Duration::from_secs(15), manager.await_background_tasks())
                .await
                .unwrap();
            assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
            assert!(pending_auth_url(&manager).await.is_none());
            let token = manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(token.token.access_token, "at-2");
            assert_eq!(token.token.refresh_token.as_deref(), Some("rt-2"));
            let deletes: Vec<_> = server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.http_method() == "DELETE")
                .map(|request| request.header("authorization").map(str::to_owned))
                .collect();
            assert_eq!(deletes, vec![Some("Bearer at-1".into())]);
            server.push_responses(vec![delete_ack()]);
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn refreshed_handshake_with_successful_teardown_does_not_repeat_grant() {
        for session_on_replacement in [false, true] {
            let server = TestServer::start(vec![]).await;
            let initial_challenge = format!(
                "Bearer resource_metadata=\"{}/original-metadata\", scope=\"mcp.original\"",
                server.base()
            );
            server.push_responses(vec![status_response(
                401,
                &[("www-authenticate", &initial_challenge)],
            )]);
            server.route("/original-metadata", json_doc(&serde_json::json!({"resource":server.url,"authorization_servers":[server.base()],"scopes_supported":["mcp.read"]})));
            let challenge = format!(
                "Bearer resource_metadata=\"{}/replacement-metadata\", scope=\"mcp.extra\"",
                server.base()
            );
            server.route("/replacement-metadata", json_doc(&serde_json::json!({"resource":server.url, "authorization_servers":[server.base()], "scopes_supported":["mcp.read"]})));
            let challenge = if session_on_replacement {
                challenge
            } else {
                "Bearer scope=\"mcp.extra\"".to_owned()
            };
            if session_on_replacement {
                let mut replacement = handshake_responses("sess-2");
                replacement[2] = status_response(401, &[("www-authenticate", &challenge)]);
                server.push_responses(replacement);
                server.push_responses(vec![delete_ack()]);
            } else {
                server.push_responses(vec![status_response(
                    401,
                    &[("www-authenticate", &challenge)],
                )]);
            }
            install_oauth_discovery(&server, true);
            server.route(
                "/.well-known/oauth-protected-resource/mcp",
                status_response(404, &[]),
            );
            server.route("/token", token_response("at-2", Some("rt-2"), None));
            *server.routes.delete_bearer.lock().unwrap() = Some("Bearer at-2".into());
            let manager = Arc::new(McpClientManager::new());
            manager.set_oauth_redirect_base(REDIRECT_BASE.into());
            manager
                .oauth
                .store()
                .upsert_registration(&none_registration(&server.base()))
                .await
                .unwrap();
            manager
                .oauth
                .store()
                .replace_token(&stored_token(
                    &server,
                    "at-1",
                    Some("rt-1"),
                    &["mcp.read", "mcp.write"],
                    1,
                ))
                .await
                .unwrap();
            manager
                .reload_from_configs(vec![(
                    "remote".into(),
                    http_config(&server.url, HttpAuth::None),
                )])
                .await;
            phoenix_time::timer::timeout(Duration::from_secs(5), manager.await_background_tasks())
                .await
                .unwrap();
            assert_eq!(server.recorded_for_path("/token").len(), 1);
            assert_eq!(
                manager.status().await[0].state,
                crate::McpConnState::Unauthorized
            );
            let params = query_params(&pending_auth_url(&manager).await.unwrap());
            assert_eq!(
                params["scope"]
                    .split_whitespace()
                    .collect::<std::collections::BTreeSet<_>>(),
                ["mcp.read", "mcp.write", "mcp.extra", "mcp.original"]
                    .into_iter()
                    .collect()
            );
            server.route("/token", token_response("at-3", Some("rt-3"), None));
            server.push_responses(handshake_responses("sess-3"));
            manager
                .complete_oauth_authorization(&params["state"], "code", Some(&server.base()))
                .await
                .unwrap();
            phoenix_time::timer::timeout(Duration::from_secs(5), manager.await_background_tasks())
                .await
                .unwrap();
            assert_eq!(manager.status().await[0].state, crate::McpConnState::Ready);
            *server.routes.delete_bearer.lock().unwrap() = Some("Bearer at-3".into());
            server.push_responses(vec![delete_ack()]);
            manager.shutdown().await;
        }
    }

    #[derive(Clone, Default)]
    struct OAuthTraceBuffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for OAuthTraceBuffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn denied_step_up_can_reauthorize_on_unchanged_reload() {
        const CODE: &str = "fixture-step-up-authorization-code";
        const DESCRIPTION: &str = "fixture-provider-step-up-description";
        let logs = OAuthTraceBuffer::default();
        let writer = logs.clone();
        let _subscriber = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::DEBUG)
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish(),
        );
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        let handle = manager.servers.read().await.get("remote").unwrap().clone();
        let crate::supervisor::RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await
        else {
            panic!("OAuth recovery owner");
        };
        manager
            .step_up_authorization(
                "remote",
                &handle,
                &permit,
                &format!(
                    "Bearer error=\"insufficient_scope\", scope=\"write\", error_description=\"{DESCRIPTION}\""
                ),
            )
            .await
            .unwrap();
        let old_url = pending_auth_url(&manager).await.unwrap();
        let old = query_params(&old_url);
        manager
            .fail_oauth_authorization(&old["state"], Some(&server.base()))
            .await
            .unwrap();
        assert!(matches!(
            handle.snapshot().state,
            crate::supervisor::SupervisorState::Failed
        ));
        assert!(pending_auth_url(&manager).await.is_none());
        manager
            .reload_from_configs(vec![("remote".into(), permit.config)])
            .await;
        let new_url = pending_auth_url(&manager).await.unwrap();
        let new = query_params(&new_url);
        let scope_set = |scopes: &str| {
            scopes
                .split_whitespace()
                .map(str::to_owned)
                .collect::<std::collections::BTreeSet<_>>()
        };
        assert_eq!(scope_set(&new["scope"]), scope_set(&old["scope"]));
        assert_eq!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.request_line.starts_with("DELETE "))
                .count(),
            1
        );
        assert!(new["scope"]
            .split_whitespace()
            .any(|scope| scope == "write"));
        assert_ne!(new["state"], old["state"]);
        assert_eq!(
            manager
                .complete_oauth_authorization(&old["state"], "old", Some(&server.base()))
                .await,
            Err(crate::OAuthCallbackError::StateMismatch)
        );
        assert_eq!(
            manager
                .fail_oauth_authorization(&old["state"], Some(&server.base()))
                .await,
            Err(crate::OAuthCallbackError::StateMismatch)
        );
        assert_eq!(
            pending_auth_url(&manager).await.as_deref(),
            Some(new_url.as_str())
        );
        server.route("/token", token_response("at-2", Some("rt-2"), None));
        server.push_responses(handshake_responses("sess-2"));
        manager
            .complete_oauth_authorization(&new["state"], CODE, Some(&server.base()))
            .await
            .unwrap();
        handle.wait_for_settled().await;
        assert!(handle.snapshot().is_ready());
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;

        let requests = server.recorded_for_path("/token");
        assert_eq!(requests.len(), 1);
        let exchange = parse_form(&requests[0].1);
        assert_eq!(exchange["code"], CODE);
        let logs = logs.0.lock().unwrap();
        let logs = std::str::from_utf8(&logs).unwrap();
        assert!(logs.contains("Tool call needs additional scopes; awaiting re-authorization"));
        assert!(logs.contains("MCP server requires OAuth authorization; waiting for the operator"));
        for (kind, secret) in [
            ("superseded authorization URL", old_url.as_str()),
            ("current authorization URL", new_url.as_str()),
            ("superseded state", old["state"].as_str()),
            ("current state", new["state"].as_str()),
            ("authorization code", CODE),
            ("PKCE verifier", exchange["code_verifier"].as_str()),
            ("provider error description", DESCRIPTION),
            ("old access token", "at-1"),
            ("old refresh token", "rt-1"),
            ("new access token", "at-2"),
            ("new refresh token", "rt-2"),
        ] {
            assert!(
                !secret.is_empty() && !logs.contains(secret),
                "{kind} leaked"
            );
        }
    }

    #[tokio::test]
    async fn startup_readdition_cancellation_failure_remains_visible_until_retry() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = ready_refreshable_manager(&server).await;
        let config = manager
            .servers
            .read()
            .await
            .get("remote")
            .unwrap()
            .snapshot()
            .config;
        let durable = manager.oauth.store();
        durable.record_removal("remote").await.unwrap();
        *server.routes.delete_bearer.lock().unwrap() = None;
        server.push_responses(vec![delete_ack()]);
        manager.shutdown().await;
        let restarted = Arc::new(McpClientManager::new());
        restarted.set_oauth_store(Arc::new(FailOnceDeleteStore {
            inner: Arc::clone(&durable),
            fail_next: std::sync::atomic::AtomicBool::new(true),
            fail_cancellation: true,
        }));
        let result = restarted
            .reload_from_configs(vec![("remote".into(), config.clone())])
            .await;
        assert_eq!(result.failed.len(), 1);
        assert!(restarted.servers.read().await.is_empty());
        let statuses = restarted.status().await;
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].state, crate::McpConnState::Failed);
        assert_eq!(statuses[0].tool_count, 0);
        assert!(statuses[0]
            .last_error
            .as_ref()
            .unwrap()
            .contains("cancellation"));
        assert_eq!(durable.pending_removals().await.unwrap(), vec!["remote"]);
        assert_eq!(
            durable
                .token("remote")
                .await
                .unwrap()
                .unwrap()
                .token
                .access_token,
            "at-1"
        );
        server.push_responses(handshake_responses("sess-2"));
        assert!(restarted
            .reload_from_configs(vec![("remote".into(), config)])
            .await
            .failed
            .is_empty());
        restarted.await_background_tasks().await;
        assert_eq!(restarted.status().await.len(), 1);
        assert_eq!(
            restarted.status().await[0].state,
            crate::McpConnState::Ready
        );
        assert!(durable.pending_removals().await.unwrap().is_empty());
        assert_eq!(
            durable
                .token("remote")
                .await
                .unwrap()
                .unwrap()
                .token
                .access_token,
            "at-1"
        );
        server.push_responses(vec![delete_ack()]);
        restarted.shutdown().await;
    }

    #[tokio::test]
    async fn oauth_claim_quiesces_http_stream_without_deleting_the_session() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        server.set_get_responses(vec![delayed(sse_response(": keepalive\n\n"), 30_000)]);
        let bearer: crate::SharedBearer = Arc::default();
        *bearer.write().unwrap() = Some(OAuthBearer::for_test("expired"));
        let transport = Arc::new(
            HttpTransport::connect(
                "remote",
                &server.url,
                &HashMap::new(),
                &HttpAuth::None,
                Arc::clone(&bearer),
                discard_sink(),
            )
            .unwrap(),
        );
        let mut mcp = crate::McpServer {
            name: "remote".into(),
            transport: transport.clone(),
            config: http_config(&server.url, HttpAuth::None),
            tools: <_>::default(),
            tools_changed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            session_reset: Arc::new(crate::SessionReset::default()),
            pending_oauth_urls: Arc::new(RwLock::new(HashMap::new())),
            legacy_without_bearer: None,
            oauth_bearer: bearer,
        };
        mcp.initialize().await.unwrap();
        mcp.list_tools().await.unwrap();
        let abort = transport
            .stream_task
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .abort_handle();
        let handle = crate::supervisor::SupervisorHandle::connected(mcp);
        let crate::supervisor::RecoveryClaim::Leader(permit) = handle.claim_oauth_recovery(0).await
        else {
            panic!("OAuth recovery owner");
        };
        assert!(abort.is_finished());
        assert!(transport.stream_task.lock().unwrap().is_none());
        assert_eq!(
            transport.session_id.lock().unwrap().as_deref(),
            Some("sess-1")
        );
        assert!(!server
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.http_method() == "DELETE"));
        *server.routes.delete_bearer.lock().unwrap() = Some("Bearer fresh".into());
        server.push_responses(vec![delete_ack()]);
        assert!(handle
            .finish_oauth_recovery(permit.epoch, OAuthBearer::for_test("fresh"))
            .await
            .unwrap());
        assert!(transport.session_id.lock().unwrap().is_none());
        handle.remove().await.unwrap();
    }

    // One end-to-end lifecycle: trigger step-up, inspect the union, complete
    // authorization, and prove the held call replays with the upgraded token.
    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn insufficient_scope_steps_up_with_union_and_replays_the_call() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        manager
            .oauth
            .store()
            .upsert_registration(&none_registration(&server.base()))
            .await
            .unwrap();
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-1",
                Some("rt-1"),
                &["read"],
                far_future(),
            ))
            .await
            .unwrap();
        let mcp = connect_http_managed(
            &manager,
            &server,
            HttpAuth::OAuth(crate::OAuthConfig {
                client_id: None,
                callback: None,
                scopes: vec!["configured".to_string()],
                ..crate::OAuthConfig::default()
            }),
        )
        .await
        .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        *server.routes.delete_bearer.lock().unwrap() = Some("Bearer at-up".to_string());
        install_oauth_discovery(&server, true);
        // The 403 step-up challenge names the missing scope -- delivered
        // behind a Basic challenge, which must not mask the step-up
        // classification.
        server.push_responses(vec![
            status_response(
                403,
                &[
                    ("www-authenticate", "Basic realm=\"legacy\""),
                    (
                        "www-authenticate",
                        "Bearer error=\"insufficient_scope\", scope=\"write\"",
                    ),
                ],
            ),
            delete_ack(),
        ]);

        // The triggering call parks on the step-up claim and replays once the
        // operator re-authorizes (deferred ReAuthCallRetry).
        let mut publications = manager.oauth.pending_publications.subscribe();
        let caller = Arc::clone(&manager);
        let held_call = tokio::spawn(async move {
            caller
                .call_tool("remote", "report", serde_json::json!({}))
                .await
        });

        let auth_url = next_pending_auth_url(&manager, &mut publications).await;
        let params = query_params(&auth_url);
        let scopes: Vec<&str> = params
            .get("scope")
            .map(|s| s.split(' ').collect())
            .unwrap_or_default();
        assert!(
            scopes.contains(&"configured") && scopes.contains(&"read") && scopes.contains(&"write"),
            "step-up must request configured, prior, and challenged scopes, got: {scopes:?}"
        );
        // The narrow token is gone before re-authorization (OneTokenPerServer).
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_none());

        // Operator re-authorizes; the call replays with the upgraded token.
        server.route(
            "/token",
            token_response("at-up", Some("rt-up"), Some("read write")),
        );
        let call_result = serde_json::json!({"content": [{"type": "text", "text": "ok"}]});
        server.push_responses(handshake_responses("sess-2"));
        server.push_responses(vec![echo_id_response(&call_result)]);

        let state = params.get("state").expect("state").clone();
        manager
            .complete_oauth_authorization(&state, "code-up", Some(&server.base()))
            .await
            .expect("step-up authorization completes");

        let output = held_call
            .await
            .expect("join")
            .expect("held call must replay after step-up");
        assert_eq!(output, "ok");

        let token = manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(token.token.access_token, "at-up");
        assert_eq!(token.token.scopes, vec!["read", "write"]);
    }

    #[tokio::test]
    async fn callback_rejects_state_mismatch_and_iss_mismatch() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route(
            "/register",
            json_doc(&serde_json::json!({"client_id": "cid-1"})),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("connect blocks on authorization");
        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        let state = query_params(&auth_url).get("state").unwrap().clone();

        // A callback whose state matches no pending flow is rejected before
        // any exchange (REQ-MCP-011)...
        let err = manager
            .complete_oauth_authorization("wrong-state", "code-1", Some(&server.base()))
            .await
            .expect_err("state mismatch must be rejected");
        assert_eq!(err, crate::OAuthCallbackError::StateMismatch);

        // ...as is a state-valid callback from the wrong issuer...
        let err = manager
            .complete_oauth_authorization(&state, "code-1", Some("https://evil.example"))
            .await
            .expect_err("iss mismatch must be rejected");
        assert_eq!(err, crate::OAuthCallbackError::IssuerMismatch);

        // ...and one omitting iss when the server advertises it.
        let err = manager
            .complete_oauth_authorization(&state, "code-1", None)
            .await
            .expect_err("missing iss must be rejected");
        assert_eq!(err, crate::OAuthCallbackError::MissingIssuer);

        for (issuer, expected) in [
            (
                Some("https://other-issuer.example"),
                crate::OAuthCallbackError::IssuerMismatch,
            ),
            (None, crate::OAuthCallbackError::MissingIssuer),
        ] {
            assert_eq!(
                manager.fail_oauth_authorization(&state, issuer).await,
                Err(expected)
            );
            assert_eq!(
                pending_auth_url(&manager).await.as_deref(),
                Some(auth_url.as_str())
            );
        }

        // No code ever reached the token endpoint, and the flow is intact for
        // a correct callback.
        assert!(server.recorded_for_path("/token").is_empty());
        manager
            .fail_oauth_authorization(&state, Some(&server.base()))
            .await
            .expect("matching issuer may resolve a provider denial");
        assert!(pending_auth_url(&manager).await.is_none());
    }

    #[tokio::test]
    async fn callback_token_exchange_classifies_only_bounded_allowlisted_errors() {
        use crate::OAuthCallbackError::{TokenEndpoint, Transport};
        use oauth::StandardTokenError::{
            InvalidClient, InvalidGrant, InvalidRequest, ReportedMissingClientSecret,
        };
        use oauth::TokenHttpClass::{ClientError, Redirect, ServerError};

        let server = TestServer::start(vec![]).await;
        let client = oauth::oauth_http_client().unwrap();
        let registration = none_registration(&server.base());
        let endpoint = format!("{}/token", server.base());
        let oversized = format!(
            r#"{{"error":"invalid_grant","extra":"{}"}}"#,
            "x".repeat(4096)
        );
        for (status, body, expected) in [
            (
                401,
                r#"{"error":"invalid_client","error_description":"fixture-private","error_uri":"https://fixture-private.test"}"#,
                TokenEndpoint(ClientError, Some(InvalidClient)),
            ),
            (
                400,
                r#"{"error":"invalid_request","error_description":"client_secret is missing.","extra":"fixture-private"}"#,
                TokenEndpoint(ClientError, Some(ReportedMissingClientSecret)),
            ),
            (
                400,
                r#"{"error":"invalid_request","error_description":"client_secret is missing. fixture-private"}"#,
                TokenEndpoint(ClientError, Some(InvalidRequest)),
            ),
            (
                400,
                r#"{"error":"invalid_grant","error_description":"client_secret is missing."}"#,
                TokenEndpoint(ClientError, Some(InvalidGrant)),
            ),
            (
                400,
                r#"{"error":"fixture-private","error_description":"client_secret is missing."}"#,
                TokenEndpoint(ClientError, None),
            ),
            (
                400,
                r#"{"error":"reported_missing_client_secret"}"#,
                TokenEndpoint(ClientError, None),
            ),
            (
                400,
                "not JSON fixture-private",
                TokenEndpoint(ClientError, None),
            ),
            (400, &oversized, TokenEndpoint(ClientError, None)),
            (
                302,
                r#"{"error":"invalid_grant"}"#,
                TokenEndpoint(Redirect, None),
            ),
            (503, "fixture-private", TokenEndpoint(ServerError, None)),
        ] {
            let mut response = status_response(status, &[]);
            response.body = body.to_string();
            server.route("/token", response);
            let err = oauth::exchange_code(
                &client,
                &endpoint,
                &registration,
                CALLBACK,
                "fixture-private-code",
                "fixture-private-verifier",
                &server.url,
            )
            .await
            .unwrap_err();
            assert_eq!(err, expected);
            let diagnostic = err.to_string();
            assert!(!diagnostic.contains("fixture-private"));
            assert!(!diagnostic.contains("client_secret is missing."));
            assert!(!diagnostic.contains(&server.url));
        }
        let err = oauth::exchange_code(
            &client,
            "fixture://private",
            &registration,
            CALLBACK,
            "fixture-private-code",
            "fixture-private-verifier",
            &server.url,
        )
        .await
        .unwrap_err();
        assert_eq!(err, Transport);
    }

    #[tokio::test]
    async fn callback_distinguishes_grant_validation_and_persistence() {
        use crate::OAuthCallbackError::{GrantValidation, Persistence};

        for (scope, expected) in [("wrong-scope", GrantValidation), ("mcp.read", Persistence)] {
            let server = TestServer::start(vec![]).await;
            install_oauth_discovery(&server, false);
            let manager = Arc::new(McpClientManager::new());
            manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
            manager.set_oauth_store(Arc::new(FailingTokenStore {
                fail_replace: true,
                inner: manager.oauth.store(),
                failures_remaining: std::sync::atomic::AtomicUsize::new(0),
                fail_lookup: std::sync::atomic::AtomicBool::new(false),
            }));
            let config = http_config(
                &server.url,
                HttpAuth::OAuth(crate::OAuthConfig {
                    client_id: Some("fixture-app".into()),
                    scopes: vec!["mcp.read".into()],
                    require_sign_in: true,
                    callback: None,
                    ..crate::OAuthConfig::default()
                }),
            );
            let auth_url = crate::begin_oauth_flow(
                &manager.oauth,
                &manager.pending_oauth_urls,
                "remote",
                &config,
                None,
                vec![],
            )
            .await
            .unwrap();
            let state = query_params(&auth_url);
            server.route(
                "/token",
                token_response("fixture-private-token", None, Some(scope)),
            );
            let err = manager
                .complete_oauth_authorization(
                    &state["state"],
                    "fixture-private-code",
                    Some(&server.base()),
                )
                .await
                .unwrap_err();
            assert_eq!(err, expected);
            assert!(!err.to_string().contains("fixture-private"));
            assert!(manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .is_none());
        }
    }

    #[tokio::test]
    async fn authorization_server_without_pkce_support_is_refused() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        let base = server.base();
        server.route(
            "/.well-known/oauth-protected-resource/mcp",
            json_doc(&serde_json::json!({
                "authorization_servers": [base],
            })),
        );
        // Metadata WITHOUT code_challenge_methods_supported.
        server.route(
            "/.well-known/oauth-authorization-server",
            json_doc(&serde_json::json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "registration_endpoint": format!("{base}/register"),
            })),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        let err = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("PKCE-less authorization server must be refused");
        assert!(
            err.contains("code_challenge_methods_supported"),
            "got: {err}"
        );

        // Refused before the browser round trip: no flow, no registration.
        assert!(pending_auth_url(&manager).await.is_none());
        assert!(server.recorded_for_path("/register").is_empty());
    }

    #[tokio::test]
    async fn preconfigured_client_seeds_registration_and_skips_dcr() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        // No registration endpoint advertised, and no /register route: DCR
        // would fail loudly if attempted.
        install_oauth_discovery(&server, false);

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        // The authorization server is discovered from the resource metadata;
        // the pre-configured client is seeded under that issuer post-discovery.
        let auth = HttpAuth::OAuth(crate::OAuthConfig {
            client_id: Some("pre-1".to_string()),
            callback: None,
            scopes: vec![
                "configured.read".to_string(),
                "configured.write".to_string(),
            ],
            ..crate::OAuthConfig::default()
        });
        connect_http_managed(&manager, &server, auth)
            .await
            .expect_err("connect blocks on authorization");

        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        let params = query_params(&auth_url);
        assert_eq!(
            params.get("client_id").map(String::as_str),
            Some("pre-1"),
            "the pre-configured client must be reused (OAuthClientReused)"
        );
        assert!(server.recorded_for_path("/register").is_empty());
        assert_eq!(
            params.get("scope").map(String::as_str),
            Some("configured.read configured.write"),
            "configured scopes must override the protected-resource fallback"
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Covers each redirect shape through registration and token exchange.
    async fn loopback_callback_preserves_uri_through_browser_and_code_exchange() {
        // REQ-MCP-020: exercise discovery, registration, the listener, and code exchange.
        for shape in ["slack", "snowflake", "root-slash", "custom-path", "dynamic"] {
            let dynamic = shape == "dynamic";
            let server = TestServer::start(vec![]).await;
            server.push_responses(vec![unauthorized(&server)]);
            install_oauth_discovery(&server, dynamic);
            if dynamic {
                server.route(
                    "/register",
                    json_doc(&serde_json::json!({"client_id": "loopback-client"})),
                );
            }
            server.route("/token", token_response("at-1", Some("rt-1"), None));
            let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = reservation.local_addr().unwrap().port();
            let uri = match shape {
                "slack" => format!("http://localhost:{port}/callback"),
                "snowflake" => format!("http://127.0.0.1:{port}"),
                "root-slash" => format!("http://127.0.0.1:{port}/"),
                _ => format!("http://127.0.0.1:{port}/custom/callback"),
            };
            let mut oauth = if dynamic {
                serde_json::json!({})
            } else {
                serde_json::json!({"clientId": "LOCAL_APPLICATION"})
            };
            if shape == "slack" {
                oauth["callbackPort"] = port.into();
            } else {
                oauth["callbackUrl"] = uri.clone().into();
            }
            let config = serde_json::json!({"type": "http", "url": server.url, "oauth": oauth});
            let Some(McpServerConfig::Http { auth, .. }) =
                McpClientManager::classify_config_entry("remote", &config)
            else {
                panic!("valid {shape} config");
            };
            drop(reservation);
            let manager = Arc::new(McpClientManager::new());
            manager.set_oauth_redirect_base(REDIRECT_BASE.into());
            if dynamic {
                let mut previous = none_registration(&server.base());
                previous.redirect_uri = Some(CALLBACK.to_string());
                manager
                    .oauth
                    .store()
                    .upsert_registration(&previous)
                    .await
                    .unwrap();
            }
            connect_http_managed(&manager, &server, auth)
                .await
                .unwrap_err();
            let params = query_params(&pending_auth_url(&manager).await.unwrap());
            assert_eq!(params["redirect_uri"], uri);
            let client_id = if dynamic {
                "loopback-client"
            } else {
                "LOCAL_APPLICATION"
            };
            assert_eq!(params["client_id"], client_id);
            let registration_requests = server.recorded_for_path("/register");
            if dynamic {
                assert_eq!(registration_requests.len(), 1);
                let body: Value = serde_json::from_str(&registration_requests[0].1).unwrap();
                assert_eq!(body["redirect_uris"], serde_json::json!([uri]));
                assert_eq!(body["token_endpoint_auth_method"], "none");
                let cached = manager
                    .oauth
                    .store()
                    .loopback_registration(&server.base(), &uri)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(cached.credentials.client_id, client_id);
                assert_eq!(
                    cached.credentials.redirect_uri.as_deref(),
                    Some(uri.as_str())
                );
            } else {
                assert!(registration_requests.is_empty());
            }

            let mut browser_url = reqwest::Url::parse(&uri).unwrap();
            browser_url
                .query_pairs_mut()
                .append_pair("code", "code+1")
                .append_pair("state", &params["state"]);
            let browser = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap();
            let response = browser.get(browser_url).send().await.unwrap();
            assert_eq!(response.status(), reqwest::StatusCode::FOUND);
            let location = response
                .headers()
                .get("location")
                .unwrap()
                .to_str()
                .unwrap();
            assert!(location.starts_with(CALLBACK));
            let forwarded = query_params(location);
            assert_eq!(forwarded["code"], "code+1");
            assert_eq!(forwarded["state"], params["state"]);
            server.push_responses(handshake_responses("sess-1"));
            manager
                .complete_oauth_authorization(
                    &forwarded["state"],
                    &forwarded["code"],
                    Some(&server.base()),
                )
                .await
                .unwrap();
            phoenix_time::timer::timeout(Duration::from_secs(10), manager.await_background_tasks())
                .await
                .unwrap();
            assert_eq!(manager.status().await[0].state, McpConnState::Ready);
            let requests = server.recorded_for_path("/token");
            let form = parse_form(&requests[0].1);
            assert_eq!(form["redirect_uri"], uri);
            assert_eq!(form["client_id"], client_id);
            assert_eq!(form["code"], "code+1");
            assert!(!form.contains_key("client_secret"));
            if dynamic {
                let store = manager.oauth.store();
                let shared = store.registration(&server.base()).await.unwrap().unwrap();
                assert_eq!(shared.client_id, "cid-1");
                let token = store.token("remote").await.unwrap().unwrap();
                let cached = store
                    .loopback_registration(&server.base(), &uri)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(token.token.loopback_registration_id, Some(cached.id));
                crate::oauth_refresh(&manager.oauth, "remote", &server.url, None, &token, None)
                    .await
                    .unwrap_or_else(|_| panic!("bound token refresh should succeed"));
                let refreshed = store.token("remote").await.unwrap().unwrap();
                assert_eq!(refreshed.token.loopback_registration_id, Some(cached.id));
                assert_eq!(refreshed.grant_id, token.grant_id);
                let requests = server.recorded_for_path("/token");
                let refresh_form = parse_form(&requests[1].1);
                assert_eq!(refresh_form["client_id"], client_id);
                assert_eq!(refresh_form["grant_type"], "refresh_token");
            }
            assert!(manager.oauth.loopback_listeners.lock().unwrap().is_empty());
            server.push_responses(vec![delete_ack()]);
            manager.shutdown().await;
        }
    }

    #[tokio::test]
    async fn dynamic_loopback_requires_a_matching_registration_when_dcr_is_unavailable() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server), unauthorized(&server)]);
        install_oauth_discovery(&server, false);
        let base = server.base();
        let alternate_issuer = format!("{base}/tenant");
        server.route(
            "/.well-known/oauth-protected-resource/mcp",
            json_doc(&serde_json::json!({
                "authorization_servers": [base, alternate_issuer],
            })),
        );
        server.route(
            "/.well-known/oauth-authorization-server/tenant",
            json_doc(&serde_json::json!({
                "issuer": alternate_issuer,
                "authorization_endpoint": format!("{alternate_issuer}/authorize"),
                "token_endpoint": format!("{alternate_issuer}/token"),
                "code_challenge_methods_supported": ["S256"],
            })),
        );
        let reservation = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/callback", reservation.local_addr().unwrap());
        let auth = HttpAuth::OAuth(crate::OAuthConfig {
            callback: crate::LoopbackCallback::parse(&uri),
            ..crate::OAuthConfig::default()
        });
        drop(reservation);
        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.into());
        let mut registration = none_registration(&server.base());
        let store = manager.oauth.store();
        store.upsert_registration(&registration).await.unwrap();

        let error = connect_http_managed(&manager, &server, auth.clone())
            .await
            .unwrap_err();
        assert!(error.contains("no matching client registration"), "{error}");
        assert!(pending_auth_url(&manager).await.is_none());
        assert!(manager.oauth.loopback_listeners.lock().unwrap().is_empty());

        registration.auth_server = alternate_issuer.clone();
        registration.redirect_uri = Some(uri.clone());
        store
            .retain_loopback_registration(&registration)
            .await
            .unwrap();
        connect_http_managed(&manager, &server, auth)
            .await
            .unwrap_err();
        let url = pending_auth_url(&manager).await.unwrap();
        assert!(url.starts_with(&format!("{alternate_issuer}/authorize")));
        let params = query_params(&url);
        assert_eq!(params["redirect_uri"], uri);
        assert_eq!(params["client_id"], registration.client_id);
        assert!(server.recorded_for_path("/register").is_empty());
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn dynamic_loopback_rejects_a_substituted_callback() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route(
            "/register",
            json_doc(&serde_json::json!({
                "client_id": "changed-callback",
                "redirect_uris": [CALLBACK],
            })),
        );
        let manager = McpClientManager::new();
        manager.set_oauth_redirect_base(REDIRECT_BASE.into());
        let uri = "http://127.0.0.1:49173/callback";
        let auth = HttpAuth::OAuth(crate::OAuthConfig {
            callback: crate::LoopbackCallback::parse(uri),
            ..crate::OAuthConfig::default()
        });
        let error = connect_http_managed(&manager, &server, auth)
            .await
            .unwrap_err();
        assert!(error.contains("did not accept the configured OAuth callback URI"));
        assert!(pending_auth_url(&manager).await.is_none());
        assert!(manager
            .oauth
            .store()
            .loopback_registration(&server.base(), uri)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn callback_url_with_occupied_port_never_publishes_sign_in() {
        let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, false);
        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.into());
        let auth = HttpAuth::OAuth(crate::OAuthConfig {
            client_id: Some("LOCAL_APPLICATION".into()),
            callback: crate::LoopbackCallback::parse(&format!(
                "http://127.0.0.1:{}/",
                occupied.local_addr().unwrap().port()
            )),
            scopes: vec![],
            ..crate::OAuthConfig::default()
        });
        // The IPv6 listener can bind even though this callback's IPv4 address
        // is occupied: a usable callback must bind its own address family.
        let result = connect_http_managed(&manager, &server, auth).await;
        assert!(result
            .unwrap_err()
            .contains("cannot bind OAuth callback port"));
        assert!(pending_auth_url(&manager).await.is_none());
        assert!(server.recorded_for_path("/token").is_empty());
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn authorization_flow_skips_an_unusable_advertised_server() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        let base = server.base();
        // The PRM advertises a dead issuer first; its metadata candidates all
        // 404. The flow must fall through to the live sibling instead of
        // failing (REQ-MCP-009).
        server.route(
            "/.well-known/oauth-protected-resource/mcp",
            json_doc(&serde_json::json!({
                "authorization_servers": [format!("{base}/down"), base],
            })),
        );
        let not_found = CannedResponse {
            status: 404,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: "{}".to_string(),
            delay_ms: 0,
            echo_result: None,
        };
        server.route(
            "/.well-known/oauth-authorization-server/down",
            not_found.clone(),
        );
        server.route("/.well-known/openid-configuration/down", not_found.clone());
        server.route("/down/.well-known/openid-configuration", not_found);
        server.route(
            "/.well-known/oauth-authorization-server",
            json_doc(&serde_json::json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "registration_endpoint": format!("{base}/register"),
                "code_challenge_methods_supported": ["S256"],
            })),
        );
        server.route(
            "/register",
            json_doc(&serde_json::json!({"client_id": "cid-live"})),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("connect blocks on authorization");

        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        assert_eq!(
            query_params(&auth_url).get("client_id").map(String::as_str),
            Some("cid-live"),
            "the live advertised issuer must be used"
        );
    }

    #[tokio::test]
    async fn authorization_flow_prefers_the_issuer_with_a_registration() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        let base = server.base();
        // Two usable issuers; only the SECOND has a client registration. It
        // must be chosen — picking the first would force DCR even though the
        // user pre-registered a client with its sibling (REQ-MCP-010).
        server.route(
            "/.well-known/oauth-protected-resource/mcp",
            json_doc(&serde_json::json!({
                "authorization_servers": [base, format!("{base}/tenant")],
            })),
        );
        server.route(
            "/.well-known/oauth-authorization-server",
            json_doc(&serde_json::json!({
                "issuer": base,
                "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"),
                "registration_endpoint": format!("{base}/register"),
                "code_challenge_methods_supported": ["S256"],
            })),
        );
        server.route(
            "/.well-known/oauth-authorization-server/tenant",
            json_doc(&serde_json::json!({
                "issuer": format!("{base}/tenant"),
                "authorization_endpoint": format!("{base}/tenant/authorize"),
                "token_endpoint": format!("{base}/tenant/token"),
                "code_challenge_methods_supported": ["S256"],
            })),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        manager
            .oauth
            .store()
            .upsert_registration(&OAuthRegistrationRecord {
                auth_server: format!("{base}/tenant"),
                client_id: "ten-1".to_string(),
                client_secret: None,
                token_endpoint_auth_method: "none".to_string(),
                redirect_uri: None,
            })
            .await
            .unwrap();
        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("connect blocks on authorization");

        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        let params = query_params(&auth_url);
        assert_eq!(params.get("client_id").map(String::as_str), Some("ten-1"));
        assert!(
            auth_url.starts_with(&format!("{base}/tenant/authorize")),
            "the registered issuer's endpoints must be used, got: {auth_url}"
        );
        assert!(
            server.recorded_for_path("/register").is_empty(),
            "no DCR when a sibling issuer already has a registration"
        );
    }

    #[tokio::test]
    async fn non_bearer_token_type_fails_the_flow() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route(
            "/register",
            json_doc(&serde_json::json!({"client_id": "cid-1"})),
        );
        server.route(
            "/token",
            json_doc(&serde_json::json!({
                "access_token": "dpop-tok",
                "token_type": "DPoP",
            })),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("connect blocks on authorization");
        let auth_url = pending_auth_url(&manager).await.expect("pending url");
        let state = query_params(&auth_url).get("state").unwrap().clone();

        let err = manager
            .complete_oauth_authorization(&state, "code-1", Some(&server.base()))
            .await
            .expect_err("a non-Bearer token must fail the flow");
        assert_eq!(err, crate::OAuthCallbackError::InvalidTokenResponse);

        // Nothing was persisted, and the flow stays retryable.
        assert!(manager
            .oauth
            .store()
            .token("remote")
            .await
            .unwrap()
            .is_none());
        assert!(pending_auth_url(&manager).await.is_some());
    }

    #[tokio::test]
    async fn reload_client_id_change_discards_the_stored_token() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-1",
                Some("rt-1"),
                &["read"],
                far_future(),
            ))
            .await
            .unwrap();
        let preconfigured = |client_id: &str| McpServerConfig::Http {
            url: server.url.clone(),
            headers: HashMap::new(),
            auth: HttpAuth::OAuth(crate::OAuthConfig {
                client_id: Some(client_id.to_string()),
                callback: None,
                scopes: Vec::new(),
                ..crate::OAuthConfig::default()
            }),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let mcp = McpClientManager::connect_one(
            "remote",
            &preconfigured("cid-1"),
            Arc::clone(&manager.pending_oauth_urls),
            Arc::clone(&manager.oauth),
            crate::OAuthHandshakeAction::Refresh,
            None,
        )
        .await
        .expect("connect with restored token");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // Same URL, different pre-configured client_id: the token was minted
        // under the old client identity and must not restore under the new one
        // (ReloadInvalidatesOAuth). The restarted handshake therefore runs
        // unauthenticated.
        server.push_responses(vec![delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        let result = manager
            .reload_from_configs(vec![("remote".to_string(), preconfigured("cid-2"))])
            .await;

        assert_eq!(result.restarted, vec!["remote"]);
        assert!(
            manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .is_none(),
            "a changed pre-configured client_id must discard the stored token"
        );
        let requests = server.requests.lock().unwrap();
        let last_init = requests
            .iter()
            .rfind(|r| r.rpc_method() == "initialize")
            .expect("restart initialize");
        assert_eq!(last_init.header("authorization"), None);
    }

    #[tokio::test]
    async fn reload_configured_scope_change_discards_the_stored_token() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-1",
                Some("rt-1"),
                &["read"],
                far_future(),
            ))
            .await
            .unwrap();
        let configured = |scope: &str| McpServerConfig::Http {
            url: server.url.clone(),
            headers: HashMap::new(),
            auth: HttpAuth::OAuth(crate::OAuthConfig {
                client_id: None,
                callback: None,
                scopes: vec![scope.to_string()],
                ..crate::OAuthConfig::default()
            }),
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let mcp = McpClientManager::connect_one(
            "remote",
            &configured("read"),
            Arc::clone(&manager.pending_oauth_urls),
            Arc::clone(&manager.oauth),
            crate::OAuthHandshakeAction::Refresh,
            None,
        )
        .await
        .expect("connect with restored token");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        server.push_responses(vec![delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        let result = manager
            .reload_from_configs(vec![("remote".to_string(), configured("write"))])
            .await;

        assert_eq!(result.restarted, vec!["remote"]);
        assert!(
            manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .is_none(),
            "changed configured scopes must discard the stored token"
        );
        let requests = server.requests.lock().unwrap();
        let last_init = requests
            .iter()
            .rfind(|request| request.rpc_method() == "initialize")
            .expect("restart initialize");
        assert_eq!(last_init.header("authorization"), None);
    }

    #[tokio::test]
    async fn cold_start_de_oauthed_config_discards_the_stored_token() {
        // The auth mode moved to a static credential while Phoenix was down,
        // so no reload rule saw the transition: connect must still discard
        // the OAuth-era token rather than leave it to restore if the config
        // later flips back.
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-old",
                Some("rt-old"),
                &[],
                far_future(),
            ))
            .await
            .unwrap();

        connect_http_managed(
            &manager,
            &server,
            HttpAuth::Static(StaticCred::Bearer("tok".to_string())),
        )
        .await
        .expect("static connect");

        assert!(
            manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .is_none(),
            "a non-OAuth config must not leave a stored OAuth token behind"
        );
        // The static credential, not the stale OAuth bearer, rode the wire.
        let requests = server.requests.lock().unwrap();
        for request in requests.iter() {
            assert_eq!(request.header("authorization"), Some("Bearer tok"));
        }
    }

    #[tokio::test]
    async fn reload_url_change_discards_the_stored_token() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        manager
            .oauth
            .store()
            .replace_token(&stored_token(
                &server,
                "at-1",
                Some("rt-1"),
                &["read"],
                far_future(),
            ))
            .await
            .unwrap();
        let mcp = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        // Repoint the URL (same host, different path = different resource).
        // The restart handshake runs unauthenticated -- and crucially the old
        // token must not survive to be sent to the new endpoint
        // (ReloadInvalidatesOAuth).
        server.push_responses(vec![delete_ack()]);
        server.push_responses(handshake_responses("sess-2"));
        let repointed = McpServerConfig::Http {
            url: format!("{}/v2", server.url),
            headers: HashMap::from([("x-org".to_string(), "acme".to_string())]),
            auth: HttpAuth::None,
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let result = manager
            .reload_from_configs(vec![("remote".to_string(), repointed)])
            .await;

        assert_eq!(result.restarted, vec!["remote"]);
        assert!(
            manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .is_none(),
            "the repointed server's token must be discarded"
        );
        let requests = server.requests.lock().unwrap();
        let last_init = requests
            .iter()
            .rfind(|r| r.rpc_method() == "initialize")
            .expect("restart initialize");
        assert_eq!(
            last_init.header("authorization"),
            None,
            "the old token must not reach the new endpoint"
        );
    }

    #[tokio::test]
    async fn reload_removed_server_deletes_its_token() {
        let server = TestServer::start(handshake_responses("sess-1")).await;
        let manager = Arc::new(McpClientManager::new());
        manager
            .oauth
            .store()
            .replace_token(&stored_token(&server, "at-1", None, &[], far_future()))
            .await
            .unwrap();
        let mcp = connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect("connect");
        manager
            .servers
            .write()
            .await
            .insert("remote".to_string(), server_handle(mcp));

        server.push_responses(vec![delete_ack()]);
        let result = manager.reload_from_configs(Vec::new()).await;

        assert_eq!(result.removed, vec!["remote"]);
        assert!(
            manager
                .oauth
                .store()
                .token("remote")
                .await
                .unwrap()
                .is_none(),
            "a removed server must not orphan its token (TokenImpliesOAuthServer)"
        );
    }

    #[tokio::test]
    async fn reload_with_changed_config_cancels_pending_auth_and_rotates_nonce() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route(
            "/register",
            json_doc(&serde_json::json!({"client_id": "cid-1"})),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("connect blocks on authorization");
        let old_url = pending_auth_url(&manager).await.expect("pending url");
        let old_state = query_params(&old_url).get("state").unwrap().clone();

        // Reload with a changed config (extra header): the pending flow is
        // cancelled; the restarted connect 401s again and surfaces a NEW flow
        // (ReloadCancelsPendingAuth).
        server.push_responses(vec![unauthorized(&server)]);
        let changed = McpServerConfig::Http {
            url: server.url.clone(),
            headers: HashMap::from([("x-org".to_string(), "other".to_string())]),
            auth: HttpAuth::None,
            tool_call_timeout: DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let mut publications = manager.oauth.pending_publications.subscribe();
        manager
            .reload_from_configs(vec![("remote".to_string(), changed)])
            .await;

        let new_url = next_pending_auth_url(&manager, &mut publications).await;
        let new_state = query_params(&new_url).get("state").unwrap().clone();
        assert_ne!(old_state, new_state, "the nonce must rotate");

        // A delayed callback from the pre-reload flow is rejected.
        let err = manager
            .complete_oauth_authorization(&old_state, "stale-code", Some(&server.base()))
            .await
            .expect_err("stale callback must be rejected");
        assert_eq!(err, crate::OAuthCallbackError::StateMismatch);
    }

    #[tokio::test]
    async fn reload_with_unchanged_config_keeps_the_pending_flow() {
        let server = TestServer::start(vec![]).await;
        server.push_responses(vec![unauthorized(&server)]);
        install_oauth_discovery(&server, true);
        server.route(
            "/register",
            json_doc(&serde_json::json!({"client_id": "cid-1"})),
        );

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(REDIRECT_BASE.to_string());
        let config = http_config(&server.url, HttpAuth::None);
        connect_http_managed(&manager, &server, HttpAuth::None)
            .await
            .expect_err("connect blocks on authorization");
        let old_url = pending_auth_url(&manager).await.expect("pending url");

        // An unchanged reload must NOT rotate the nonce -- the operator may
        // already have the URL open in a browser.
        let result = manager
            .reload_from_configs(vec![("remote".to_string(), config)])
            .await;
        assert!(
            result.unchanged == vec!["remote"] || result.added == vec!["remote"],
            "reload keeps or re-materializes the same pending server: {result:?}"
        );
        let current_url = pending_auth_url(&manager).await;
        if result.unchanged == vec!["remote"] {
            assert_eq!(current_url.as_deref(), Some(old_url.as_str()));
        }
    }
}

/// Model-based properties for [`SseFramer`]: a script of logical lines is
/// rendered with mixed terminators and arbitrary chunking, and payloads,
/// `last_id` and `retry` are computed from the script, never from the bytes.
#[cfg(test)]
mod sse_framer_model_tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(Debug, Clone)]
    enum Line {
        Data(String),
        BareData,
        Id(String),
        Retry(String),
        Comment(String),
        Blank,
    }

    #[derive(Debug, Clone, Copy)]
    enum Term {
        Lf,
        CrLf,
        Cr,
    }

    fn arb_value() -> impl Strategy<Value = String> {
        prop_oneof![
            Just(String::new()),
            "[a-zA-Z0-9_.{}\":]{1,12}",
            "[a-z\u{00e9}\u{2014}][a-z \u{00e9}]{0,6}",
        ]
    }

    fn arb_line() -> impl Strategy<Value = (Line, bool, Term)> {
        let line = prop_oneof![
            4 => arb_value().prop_map(Line::Data),
            1 => Just(Line::BareData),
            2 => arb_value().prop_map(Line::Id),
            2 => prop_oneof![
                "[0-9]{1,6}".prop_map(Line::Retry),
                "[a-z]{1,4}".prop_map(Line::Retry),
                Just(Line::Retry(String::new())),
            ],
            1 => arb_value().prop_map(Line::Comment),
            3 => Just(Line::Blank),
        ];
        let term = prop_oneof![Just(Term::Lf), Just(Term::CrLf), Just(Term::Cr)];
        (line, any::<bool>(), term)
    }

    struct Rendered {
        bytes: Vec<u8>,
        events: Vec<String>,
        last_id: Option<String>,
        retry: Option<Duration>,
    }

    fn render(script: &[(Line, bool, Term)]) -> Rendered {
        let mut r = Rendered {
            bytes: Vec::new(),
            events: Vec::new(),
            last_id: None,
            retry: None,
        };
        let mut data: Vec<String> = Vec::new();
        let mut prev_cr = false;
        for (line, space, term) in script {
            let sp = if *space { " " } else { "" };
            let text = match line {
                Line::Data(v) => format!("data:{sp}{v}"),
                Line::BareData => "data".to_string(),
                Line::Id(v) => format!("id:{sp}{v}"),
                Line::Retry(v) => format!("retry:{sp}{v}"),
                Line::Comment(v) => format!(":{v}"),
                Line::Blank => String::new(),
            };
            let term = if text.is_empty() && prev_cr && matches!(term, Term::Lf) {
                Term::CrLf
            } else {
                *term
            };
            r.bytes.extend_from_slice(text.as_bytes());
            r.bytes.extend_from_slice(match term {
                Term::Lf => b"\n".as_slice(),
                Term::CrLf => b"\r\n",
                Term::Cr => b"\r",
            });
            prev_cr = matches!(term, Term::Cr);
            match line {
                Line::Data(v) => data.push(v.clone()),
                Line::BareData => data.push(String::new()),
                Line::Id(v) => r.last_id = (!v.is_empty()).then(|| v.clone()),
                Line::Retry(v) => {
                    if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
                        r.retry = v.parse().ok().map(Duration::from_millis);
                    }
                }
                Line::Blank => {
                    if data.iter().any(|d| !d.is_empty()) {
                        r.events.push(data.join("\n"));
                    }
                    data.clear();
                }
                Line::Comment(_) => {}
            }
        }
        r
    }

    fn run(chunks: &[&[u8]]) -> (Vec<String>, Option<String>, Option<Duration>) {
        let mut f = SseFramer::new();
        let events = chunks.iter().flat_map(|c| f.push_ok(c)).collect();
        (events, f.last_id().cloned(), f.retry())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(500))]

        #[test]
        fn matches_model_under_any_chunking(
            script in proptest::collection::vec(arb_line(), 0..24),
            cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..12),
        ) {
            let r = render(&script);
            let mut points: Vec<usize> =
                cuts.iter().map(|i| i.index(r.bytes.len() + 1)).collect();
            points.sort_unstable();
            let mut chunks: Vec<&[u8]> = Vec::new();
            let mut prev = 0;
            for p in points {
                chunks.push(&r.bytes[prev..p]);
                prev = p;
            }
            chunks.push(&r.bytes[prev..]);
            prop_assert_eq!(run(&chunks), (r.events, r.last_id, r.retry));
        }

        #[test]
        fn byte_at_a_time_matches_model(script in proptest::collection::vec(arb_line(), 0..24)) {
            let r = render(&script);
            let chunks: Vec<&[u8]> = r.bytes.chunks(1).collect();
            prop_assert_eq!(run(&chunks), (r.events, r.last_id, r.retry));
        }
    }
}

#[cfg(test)]
mod sse_framer_limit_tests {
    use super::*;

    #[test]
    fn oversized_line_fails_and_stays_failed() {
        let mut f = SseFramer::with_limits(8, 1024);
        let error = SseLimitExceeded::Line { limit: 8 };
        assert_eq!(f.push(b"data: 0123456789"), Err(error));
        assert_eq!(f.push(b"\n\n"), Err(error));
        assert_eq!(f.finish(), Err(error));
    }

    #[test]
    fn many_small_data_lines_hit_the_event_cap() {
        let mut f = SseFramer::with_limits(64, 10);
        assert_eq!(f.push(b"data: abcd\ndata: efgh\n"), Ok(vec![]));
        assert_eq!(
            f.push(b"data: ijk\n"),
            Err(SseLimitExceeded::Event { limit: 10 })
        );
    }

    #[test]
    fn event_exactly_at_cap_is_delivered() {
        let mut f = SseFramer::with_limits(64, 4);
        assert_eq!(f.push(b"data: abcd\n\n"), Ok(vec!["abcd".to_string()]));
    }

    #[test]
    fn finish_overflowing_the_event_cap_errors() {
        let mut f = SseFramer::with_limits(64, 4);
        assert_eq!(f.push(b"data: abc\ndata: de"), Ok(vec![]));
        assert_eq!(f.finish(), Err(SseLimitExceeded::Event { limit: 4 }));
    }
}
