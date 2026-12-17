//! Request-scoped Streamable HTTP for the local read-only capability broker.
//! This adapter neither approves tools nor acquires/renews credentials. The
//! caller selects an approved tool from this session's catalog and checks the
//! exact bearer again before allowing a call or a cleanup request.

mod auth;
mod json;
#[cfg(test)]
mod tests;

use crate::http::{
    json_rpc_request, match_reply, streamable_post, with_session_headers, ReplyMatch, SseFramer,
    MCP_SESSION_ID, STREAMABLE_HTTP_VERSION,
};
use crate::{call_tool_params, initialize_params, initialized_notification, list_tools_params};
use futures::StreamExt;
use phoenix_time::timer::{self, Duration, Instant};
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE, WWW_AUTHENTICATE};
use reqwest::{Client, ClientBuilder, Response, StatusCode, Url};
use serde_json::{Map, Value};
use std::collections::HashSet;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

const SESSION_BUDGET: Duration = Duration::from_secs(10);
const CLOSE_BUDGET: Duration = Duration::from_millis(250);
const MAX_FRAME_BYTES: usize = 512 * 1024;
const MAX_CATALOG_BYTES: usize = 1024 * 1024;
const MAX_CATALOG_PAGES: usize = 16;
const MAX_TOOLS: usize = 512;
const MAX_TOOL_NAME_BYTES: usize = 256;
const MAX_CURSOR_BYTES: usize = 4096;
const MAX_SESSION_ID_BYTES: usize = 1024;
const MAX_BEARER_BYTES: usize = 16 * 1024;

/// The machine-readable part of a current tool definition. Tool definitions
/// are not authority; the broker's caller checks its own allowlist/revision.
#[derive(Clone, PartialEq, Eq)]
pub struct Tool {
    pub name: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadErrorKind {
    AuthRequired,
    Forbidden,
    Transport,
    ToolRejected,
    InvalidResult,
    TooLarge,
    InvalidCatalog,
    StaleCatalog,
}

/// Evidence about `tools/call`, never about catalog or handshake POSTs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    NotSent,
    Sent,
    Unknown,
}

/// Safe to log: contains no upstream strings, URLs, headers, or payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadError {
    pub kind: ReadErrorKind,
    pub dispatch: Dispatch,
}

impl ReadError {
    fn not_sent(kind: ReadErrorKind) -> Self {
        Self {
            kind,
            dispatch: Dispatch::NotSent,
        }
    }

    fn unknown(kind: ReadErrorKind) -> Self {
        Self {
            kind,
            dispatch: Dispatch::Unknown,
        }
    }

    fn sent(kind: ReadErrorKind) -> Self {
        Self {
            kind,
            dispatch: Dispatch::Sent,
        }
    }

    fn before_call(self) -> Self {
        Self::not_sent(self.kind)
    }
}

/// A single initialized session, with no GET stream, credential recovery, or
/// background protocol work. Dropping it never sends a cleanup request.
pub struct ReadSession {
    transport: ReadTransport,
    protocol_version: &'static str,
    phase: Phase,
}

enum Phase {
    AwaitingCatalog,
    Ready(HashSet<String>),
    NoCall,
}

struct ReadTransport {
    client: Client,
    url: Url,
    bearer: HeaderValue,
    session_id: Option<String>,
    next_id: u64,
    deadline: Instant,
}

struct Reply {
    result: Value,
    bytes: usize,
    catalog_changed: bool,
}

impl ReadSession {
    /// Open a fresh HTTPS session using one existing bearer for this request.
    ///
    /// # Errors
    /// Returns a bounded authentication or transport classification if the
    /// endpoint cannot be initialized.
    pub async fn open(url: &str, bearer: &str) -> Result<Self, ReadError> {
        Self::open_with_builder(url, bearer, read_client()).await
    }

    /// Run the same profile against a synthetic HTTPS fixture with an explicit
    /// private trust root. Production `open` never consults this constructor.
    ///
    /// # Errors
    /// Returns a bounded error when the fixture root or handshake is invalid.
    #[cfg(any(test, feature = "broker-test-support"))]
    pub async fn open_with_test_root(
        url: &str,
        bearer: &str,
        pem: &[u8],
    ) -> Result<Self, ReadError> {
        let root = reqwest::Certificate::from_pem(pem)
            .map_err(|_| ReadError::not_sent(ReadErrorKind::Transport))?;
        Self::open_with_builder(url, bearer, read_client().tls_certs_only([root])).await
    }

    async fn open_with_builder(
        url: &str,
        bearer: &str,
        client: ClientBuilder,
    ) -> Result<Self, ReadError> {
        let unavailable = ReadError::not_sent(ReadErrorKind::Transport);
        let url = Url::parse(url).map_err(|_| unavailable)?;
        if url.scheme() != "https"
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(unavailable);
        }
        let auth_required = ReadError::not_sent(ReadErrorKind::AuthRequired);
        if bearer.is_empty()
            || bearer.len() > MAX_BEARER_BYTES
            || !bearer.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(auth_required);
        }
        let mut bearer =
            HeaderValue::from_str(&format!("Bearer {bearer}")).map_err(|_| auth_required)?;
        bearer.set_sensitive(true);
        let mut transport = ReadTransport {
            client: client.build().map_err(|_| unavailable)?,
            url,
            bearer,
            session_id: None,
            next_id: 1,
            deadline: Instant::now() + SESSION_BUDGET,
        };
        let (response, id) = transport
            .send_request(
                "initialize",
                initialize_params(STREAMABLE_HTTP_VERSION, Value::Object(Map::new())),
                None,
            )
            .await
            .map_err(ReadError::before_call)?;
        transport.session_id = session_id(response.headers())?;
        let reply = read_reply(response, id, MAX_FRAME_BYTES)
            .await
            .map_err(ReadError::before_call)?;
        let protocol_version = match reply.result.get("protocolVersion").and_then(Value::as_str) {
            Some(STREAMABLE_HTTP_VERSION) => STREAMABLE_HTTP_VERSION,
            Some("2025-06-18") => "2025-06-18",
            Some("2025-11-25") => "2025-11-25",
            _ => return Err(unavailable),
        };
        transport
            .post(&initialized_notification(), Some(protocol_version))
            .await
            .map_err(ReadError::before_call)?;
        Ok(Self {
            transport,
            protocol_version,
            phase: Phase::AwaitingCatalog,
        })
    }

    /// Fetch a complete catalog exactly once. A partial, changing, or
    /// ambiguous listing never enables dispatch.
    ///
    /// # Errors
    /// Returns a bounded error when the complete current catalog is unavailable.
    pub async fn catalog(&mut self) -> Result<Vec<Tool>, ReadError> {
        let invalid = ReadError::not_sent(ReadErrorKind::InvalidCatalog);
        if !matches!(self.phase, Phase::AwaitingCatalog) {
            return Err(invalid);
        }
        self.phase = Phase::NoCall;
        let mut tools = Vec::new();
        let mut names = HashSet::new();
        let mut cursors = HashSet::new();
        let mut cursor = None;
        let mut bytes = 0;
        for _ in 0..MAX_CATALOG_PAGES {
            let limit = MAX_FRAME_BYTES.min(MAX_CATALOG_BYTES - bytes);
            if limit == 0 {
                return Err(ReadError::not_sent(ReadErrorKind::TooLarge));
            }
            let (response, id) = self
                .transport
                .send_request(
                    "tools/list",
                    list_tools_params(cursor.as_deref()),
                    Some(self.protocol_version),
                )
                .await
                .map_err(ReadError::before_call)?;
            let reply =
                read_reply(response, id, limit)
                    .await
                    .map_err(|error| match error.kind {
                        ReadErrorKind::ToolRejected | ReadErrorKind::InvalidResult => invalid,
                        ReadErrorKind::AuthRequired
                        | ReadErrorKind::Forbidden
                        | ReadErrorKind::Transport
                        | ReadErrorKind::TooLarge
                        | ReadErrorKind::InvalidCatalog
                        | ReadErrorKind::StaleCatalog => error.before_call(),
                    })?;
            if reply.catalog_changed {
                return Err(ReadError::not_sent(ReadErrorKind::StaleCatalog));
            }
            bytes += reply.bytes;
            let definitions = reply
                .result
                .get("tools")
                .and_then(Value::as_array)
                .ok_or(invalid)?;
            if definitions.len() > MAX_TOOLS - tools.len() {
                return Err(ReadError::not_sent(ReadErrorKind::TooLarge));
            }
            for definition in definitions {
                let name = definition
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .ok_or(invalid)?;
                if name.len() > MAX_TOOL_NAME_BYTES {
                    return Err(ReadError::not_sent(ReadErrorKind::TooLarge));
                }
                if !names.insert(name.to_owned()) {
                    return Err(invalid);
                }
                let input_schema = definition
                    .get("inputSchema")
                    .filter(|schema| schema.get("type").and_then(Value::as_str) == Some("object"))
                    .ok_or(invalid)?;
                tools.push(Tool {
                    name: name.to_owned(),
                    input_schema: input_schema.clone(),
                });
            }
            let Some(next) = reply.result.get("nextCursor") else {
                self.phase = Phase::Ready(names);
                return Ok(tools);
            };
            let next = next
                .as_str()
                .filter(|next| !next.is_empty())
                .ok_or(invalid)?;
            if next.len() > MAX_CURSOR_BYTES {
                return Err(ReadError::not_sent(ReadErrorKind::TooLarge));
            }
            if !cursors.insert(next.to_owned()) {
                return Err(invalid);
            }
            cursor = Some(next.to_owned());
        }
        Err(ReadError::not_sent(ReadErrorKind::TooLarge))
    }

    /// Dispatch at most one tool call. The caller must have compared its
    /// expected schema to the definition returned by `catalog` on this session.
    ///
    /// # Errors
    /// Returns a bounded classification with dispatch evidence. A dropped call
    /// future does not prove that the request was unsent.
    pub async fn call(
        &mut self,
        tool: &str,
        args: Map<String, Value>,
    ) -> Result<Map<String, Value>, ReadError> {
        if !matches!(&self.phase, Phase::Ready(names) if names.contains(tool)) {
            return Err(ReadError::not_sent(ReadErrorKind::StaleCatalog));
        }
        self.phase = Phase::NoCall;
        let (response, id) = self
            .transport
            .send_request(
                "tools/call",
                call_tool_params(tool, Value::Object(args)),
                Some(self.protocol_version),
            )
            .await?;
        let reply = read_reply(response, id, MAX_FRAME_BYTES).await?;
        object_result(reply.result)
    }

    /// Send at most one short best-effort session DELETE. Call only if the
    /// session's exact bearer is still eligible. Dropping the session instead
    /// skips remote cleanup.
    pub async fn close(self) {
        let Some(session_id) = self.transport.session_id.as_deref() else {
            return;
        };
        let Ok(remaining) = self.transport.remaining() else {
            return;
        };
        let request = with_session_headers(
            self.transport
                .client
                .delete(self.transport.url.clone())
                .timeout(remaining.min(CLOSE_BUDGET)),
            Some(self.transport.bearer.clone()),
            Some(session_id),
            Some(self.protocol_version),
        );
        let _ = request
            .send()
            .with_subscriber(NoSubscriber::default())
            .await;
    }
}

fn read_client() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .retry(reqwest::retry::never())
        .http1_only()
        // Hyper can reschedule cancellations on a reused socket even without
        // reqwest retries. The MCP session ID, not the socket, spans requests.
        .pool_max_idle_per_host(0)
        .connection_verbose(false)
        .tls_sslkeylogfile(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
}

impl ReadTransport {
    fn remaining(&self) -> Result<Duration, ReadError> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ReadError::not_sent(ReadErrorKind::Transport));
        }
        Ok(remaining)
    }

    async fn send_request(
        &mut self,
        method: &str,
        params: Value,
        version: Option<&str>,
    ) -> Result<(Response, u64), ReadError> {
        let id = self.next_id;
        self.next_id += 1;
        let response = self
            .post(&json_rpc_request(id, method, params), version)
            .await?;
        Ok((response, id))
    }

    async fn post(&self, body: &Value, version: Option<&str>) -> Result<Response, ReadError> {
        let builder = with_session_headers(
            streamable_post(
                &self.client,
                self.url.clone(),
                self.remaining()?,
                HeaderMap::new(),
            ),
            Some(self.bearer.clone()),
            self.session_id.as_deref(),
            version,
        );
        let request = builder
            .json(body)
            .build()
            .map_err(|_| ReadError::not_sent(ReadErrorKind::Transport))?;
        // Bound the exchange through body consumption with reqwest's request
        // timeout, and the headers/dispatch here by the absolute session budget.
        let response = timer::timeout_at(
            self.deadline,
            self.client
                .execute(request)
                .with_subscriber(NoSubscriber::default()),
        )
        .await
        .map_err(|_| ReadError::unknown(ReadErrorKind::Transport))?
        .map_err(|error| {
            if error.is_connect() {
                ReadError::not_sent(ReadErrorKind::Transport)
            } else {
                ReadError::unknown(ReadErrorKind::Transport)
            }
        })?;
        if response.status().is_success() {
            return Ok(response);
        }
        match response.status() {
            StatusCode::UNAUTHORIZED => Err(ReadError::sent(ReadErrorKind::AuthRequired)),
            StatusCode::FORBIDDEN => {
                if response
                    .headers()
                    .get_all(WWW_AUTHENTICATE)
                    .iter()
                    .filter_map(|value| value.to_str().ok())
                    .any(auth::has_bearer_scope_error)
                {
                    Err(ReadError::sent(ReadErrorKind::AuthRequired))
                } else {
                    Err(ReadError::sent(ReadErrorKind::Forbidden))
                }
            }
            _ => Err(ReadError::unknown(ReadErrorKind::Transport)),
        }
    }
}

fn session_id(headers: &HeaderMap) -> Result<Option<String>, ReadError> {
    let values = headers.get_all(MCP_SESSION_ID);
    let mut values = values.iter();
    let Some(id) = values.next() else {
        return Ok(None);
    };
    if id.len() > MAX_SESSION_ID_BYTES {
        return Err(ReadError::not_sent(ReadErrorKind::TooLarge));
    }
    if id.is_empty() || values.next().is_some() || !id.as_bytes().iter().all(u8::is_ascii_graphic) {
        return Err(ReadError::not_sent(ReadErrorKind::Transport));
    }
    id.to_str()
        .map(|id| Some(id.to_owned()))
        .map_err(|_| ReadError::not_sent(ReadErrorKind::Transport))
}

async fn read_reply(response: Response, id: u64, limit: usize) -> Result<Reply, ReadError> {
    let too_large = ReadError::unknown(ReadErrorKind::TooLarge);
    let unavailable = ReadError::unknown(ReadErrorKind::Transport);
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(too_large);
    }
    let media_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or("")
        .trim();
    let is_sse = media_type.eq_ignore_ascii_case("text/event-stream");
    if !is_sse && !media_type.eq_ignore_ascii_case("application/json") {
        return Err(unavailable);
    }
    let mut bytes = 0;
    let mut stream = response.bytes_stream();
    let mut json = Vec::new();
    let mut decoded = ReplyDecoder::default();
    let mut framer = is_sse.then(|| SseFramer::with_limits(limit, limit));
    while let Some(chunk) = stream.next().with_subscriber(NoSubscriber::default()).await {
        let chunk = chunk.map_err(|_| decoded.error(ReadErrorKind::Transport))?;
        bytes += chunk.len();
        if bytes > limit {
            return Err(decoded.error(ReadErrorKind::TooLarge));
        }
        if let Some(framer) = framer.as_mut() {
            let events = framer
                .push(&chunk)
                .map_err(|_| decoded.error(ReadErrorKind::TooLarge))?;
            for event in events {
                decoded.push(id, event.as_bytes())?;
            }
            if framer.invalid_utf8() {
                decoded.failure.get_or_insert(ReadErrorKind::InvalidResult);
            }
        } else {
            json.extend_from_slice(&chunk);
        }
    }
    if let Some(framer) = framer {
        if framer.has_unterminated_data() {
            return Err(decoded.error(ReadErrorKind::Transport));
        }
    } else {
        decoded.push(id, &json)?;
    }
    decoded.finish(bytes)
}

#[derive(Default)]
struct ReplyDecoder {
    reply: Option<CorrelatedReply>,
    failure: Option<ReadErrorKind>,
    catalog_changed: bool,
}

impl ReplyDecoder {
    fn push(&mut self, id: u64, message: &[u8]) -> Result<(), ReadError> {
        match decode_message(message, id, &mut self.catalog_changed) {
            Ok(Some(reply)) => {
                if self.reply.replace(reply).is_some() {
                    return Err(ReadError::sent(ReadErrorKind::InvalidResult));
                }
            }
            Ok(None) => {}
            Err(kind) => {
                self.failure.get_or_insert(kind);
            }
        }
        Ok(())
    }

    fn error(&self, kind: ReadErrorKind) -> ReadError {
        if self.reply.is_some() {
            ReadError::sent(kind)
        } else {
            ReadError::unknown(kind)
        }
    }

    fn finish(self, bytes: usize) -> Result<Reply, ReadError> {
        if let Some(kind) = self.failure {
            return Err(self.error(kind));
        }
        let result = self
            .reply
            .ok_or(ReadError::unknown(ReadErrorKind::Transport))?
            .map_err(ReadError::sent)?;
        Ok(Reply {
            result,
            bytes,
            catalog_changed: self.catalog_changed,
        })
    }
}

// A correlated error reply still confirms dispatch. A framing/protocol error alone does not.
type CorrelatedReply = Result<Value, ReadErrorKind>;

fn decode_message(
    data: &[u8],
    id: u64,
    catalog_changed: &mut bool,
) -> Result<Option<CorrelatedReply>, ReadErrorKind> {
    let invalid = ReadErrorKind::InvalidResult;
    let message = json::parse(data).map_err(|_| invalid)?;
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(invalid);
    }
    match match_reply(&message, id) {
        ReplyMatch::ServerInitiated => {
            if message.get("id").is_some() {
                // This profile never serves server-initiated requests.
                return Err(ReadErrorKind::Transport);
            }
            *catalog_changed |= message.get("method").and_then(Value::as_str)
                == Some("notifications/tools/list_changed");
            Ok(None)
        }
        ReplyMatch::Unrelated => Ok(None),
        ReplyMatch::Correlated => {
            let mut object = into_object(message).ok_or(invalid)?;
            let reply = match (object.remove("result"), object.remove("error")) {
                (Some(result), None) => Ok(result),
                (None, Some(error))
                    if error.get("code").and_then(Value::as_i64).is_some()
                        && error.get("message").and_then(Value::as_str).is_some() =>
                {
                    Err(ReadErrorKind::ToolRejected)
                }
                _ => Err(invalid),
            };
            Ok(Some(reply))
        }
    }
}

fn into_object(value: Value) -> Option<Map<String, Value>> {
    if let Value::Object(object) = value {
        Some(object)
    } else {
        None
    }
}

fn object_result(result: Value) -> Result<Map<String, Value>, ReadError> {
    let invalid = ReadError::sent(ReadErrorKind::InvalidResult);
    let mut result = into_object(result).ok_or(invalid)?;
    match result.remove("isError") {
        Some(Value::Bool(true)) => return Err(ReadError::sent(ReadErrorKind::ToolRejected)),
        None | Some(Value::Bool(false)) => {}
        Some(_) => return Err(invalid),
    }
    if let Some(structured) = result.remove("structuredContent") {
        return into_object(structured).ok_or(invalid);
    }
    let content = result
        .get("content")
        .and_then(Value::as_array)
        .ok_or(invalid)?;
    let [block] = content.as_slice() else {
        return Err(invalid);
    };
    if block.get("type").and_then(Value::as_str) != Some("text") {
        return Err(invalid);
    }
    let text = block.get("text").and_then(Value::as_str).ok_or(invalid)?;
    into_object(json::parse(text.as_bytes()).map_err(|_| invalid)?).ok_or(invalid)
}
