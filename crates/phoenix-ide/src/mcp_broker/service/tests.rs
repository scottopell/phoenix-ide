use super::super::local::Listener;
use super::{Policy, RenewalVerificationEvents, Service};
use axum::{
    body::to_bytes,
    extract::{Form, Request, State},
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use phoenix_db::{Database, McpOAuthGrantId, McpOAuthTokenWrite};
use phoenix_mcp::McpClientManager;
use phoenix_time::timer::{timeout, Duration, Instant};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt::Write as _,
    fs,
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, UnixStream},
    process::Command,
    sync::{mpsc, oneshot, Notify},
    task::{JoinHandle, JoinSet},
};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

const KEY_BYTES: [u8; 32] = [0x35; 32];
const ROTATED_KEY_BYTES: [u8; 32] = [0x53; 32];
const CALENDAR: &str = "list_events";
const OTHER: &str = "lookup_station";
const WRITE: &str = "create_event";
const SLOT: &str = "fixture-saved-grant";
const SERVER: &str = "demo-calendar";
const PATH: &str = "/fixture/mcp?resource=demo";
const SCOPES: [&str; 2] = ["calendar.read", "calendar.write"];
const START: &str = "2030-01-01T00:00:00Z";
const END: &str = "2030-01-02T00:00:00Z";
const CURSOR: &str = "fixture-calendar-page-2";
const PROTOCOL: &str = "2025-06-18";
const TOKEN_PATH: &str = "/oauth/token";

struct RequestSeen {
    verb: Method,
    uri: String,
    auth: Option<String>,
    session: Option<String>,
    protocol: Option<String>,
    rpc: Value,
}

struct LatePage {
    requested: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

struct TokenExchange {
    status: StatusCode,
    response: Value,
    hold: Option<LatePage>,
}

#[test]
#[allow(clippy::too_many_lines)]
fn comparison_agrees_with_broker_saved_binding_without_replacing_its_check() {
    use super::{validate_approval, validate_binding, AuthorizedGrant, Code, McpBrokerGrantFields};
    use phoenix_core::domain::{
        mcp_consent::IssuedScopeEvidence,
        mcp_consumer_status::{consumer_status, ConsumerStatus, LocalCheck, RecoveryStatus},
        mcp_permission_comparison::{
            compare, Consumer, GrantBinding, RenewalEvidence, Review, ReviewComparison, SavedFacts,
            ToolReference,
        },
    };
    use phoenix_db::McpBrokerScopes;
    use std::collections::BTreeSet;

    let endpoint = "https://provider.invalid/mcp?fixture=1"
        .parse::<reqwest::Url>()
        .unwrap();
    let resource = phoenix_mcp::oauth::canonical_resource(endpoint.as_str());
    let grant_id = McpOAuthGrantId::from_bytes([1; 16]);
    let changed = McpOAuthGrantId::from_bytes([2; 16]);
    let scopes = McpBrokerScopes::from_approved(vec!["a.read,b.read".into()]).unwrap();
    let tools = BTreeSet::from(["read".into()]);
    let approval = AuthorizedGrant {
        principal: "fixture-job",
        alias: "calendar",
        endpoint: &endpoint,
        slot: "fixture",
        scopes: &scopes,
        grant_id: &grant_id,
        tools: &tools,
    };
    let review = Review::Broker {
        client: approval.principal,
        scopes: scopes.as_set(),
        reference: ToolReference {
            binding: GrantBinding {
                slot: approval.slot,
                resource: &resource,
                grant: grant_id,
            },
            tools: &tools,
        },
    };
    let now = phoenix_time::utc_now().timestamp();
    for (id, current_resource, scope, expected, expected_code) in [
        (
            grant_id,
            resource.as_str(),
            "a.read,b.read",
            ReviewComparison::ReferenceMatches,
            None,
        ),
        (
            grant_id,
            resource.as_str(),
            "b.read,a.read",
            ReviewComparison::DifferentScopes,
            Some(Code::Denied),
        ),
        (
            grant_id,
            "https://other.invalid/mcp",
            "a.read,b.read",
            ReviewComparison::DifferentResource,
            Some(Code::Denied),
        ),
        (
            changed,
            "https://other.invalid/mcp",
            "b.read,a.read",
            ReviewComparison::DifferentGrant,
            Some(Code::ApprovalRequired),
        ),
    ] {
        let current = McpBrokerGrantFields {
            grant_id: id,
            resource_uri: current_resource.into(),
            expires_at: now - 1,
            scopes: McpBrokerScopes::from_approved(vec![scope.into()]).unwrap(),
        };
        let observed = compare(
            Consumer::Broker(approval.principal),
            Some(review),
            Some(SavedFacts {
                binding: GrantBinding {
                    slot: approval.slot,
                    resource: &current.resource_uri,
                    grant: id,
                },
                scopes: Some(current.scopes.as_set()),
                scope_evidence: IssuedScopeEvidence::Unproven,
                expires_at: Some(current.expires_at),
                renewal_evidence: RenewalEvidence::Unverified,
            }),
            "read",
            now,
        );
        assert_eq!(observed.review, expected);
        assert_eq!(
            observed.saved_expiry,
            phoenix_core::domain::mcp_permission_comparison::SavedExpiry::Expired
        );
        assert_eq!(
            validate_binding(&approval, &current)
                .err()
                .map(|failure| failure.0),
            expected_code,
        );
        let actual = validate_approval(&approval, &current)
            .err()
            .map(|failure| failure.0);
        assert_eq!(actual, Some(expected_code.unwrap_or(Code::ReauthRequired)));
        if actual == Some(Code::ReauthRequired) {
            assert_eq!(
                consumer_status(
                    observed,
                    LocalCheck::SignInRequired,
                    RecoveryStatus::NotEstablished
                ),
                ConsumerStatus::AccessExpiredRenewalUnverified
            );
        }
    }
}

#[derive(Default)]
struct Transcript {
    requests: Mutex<Vec<RequestSeen>>,
    connections: AtomicUsize,
    sessions: AtomicUsize,
    late_page: Mutex<Option<LatePage>>,
    late_call_failure: Mutex<Option<(LatePage, StatusCode)>>,
    first_idle_get: Mutex<Option<LatePage>>,
    rotated_idle_reset: AtomicBool,
    reconnected: Notify,
    token_forms: Mutex<Vec<HashMap<String, String>>>,
    next_exchange: Mutex<Option<TokenExchange>>,
    next_call_error: Mutex<Option<StatusCode>>,
    stream_seen: Notify,
}

struct Upstream {
    endpoint: String,
    root: Vec<u8>,
    transcript: Arc<Transcript>,
    task: JoinHandle<()>,
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Upstream {
    async fn start() -> Self {
        let generated = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let root = generated.cert.pem().into_bytes();
        Self::start_with_tls(
            root,
            generated.cert.der().clone(),
            rustls::pki_types::PrivatePkcs8KeyDer::from(generated.signing_key.serialize_der()),
        )
        .await
    }

    async fn start_with_tls(
        root: Vec<u8>,
        leaf: rustls::pki_types::CertificateDer<'static>,
        key: rustls::pki_types::PrivatePkcs8KeyDer<'static>,
    ) -> Self {
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![leaf], key.into())
        .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("https://{}{PATH}", listener.local_addr().unwrap());
        let transcript = Arc::new(Transcript::default());
        let trace = Arc::clone(&transcript);
        let router = Router::new()
            .route(TOKEN_PATH, post(serve_refresh))
            .fallback(serve_fixture)
            .with_state(Arc::clone(&transcript));
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                trace.connections.fetch_add(1, Ordering::SeqCst);
                let acceptor = acceptor.clone();
                let service = TowerToHyperService::new(router.clone());
                connections.spawn(async move {
                    if let Ok(tls) = acceptor.accept(tcp).await {
                        let _ = Builder::new(TokioExecutor::new())
                            .serve_connection(TokioIo::new(tls), service)
                            .await;
                    }
                });
                while let Some(completed) = connections.try_join_next() {
                    completed.unwrap();
                }
            }
        });
        Self {
            endpoint,
            root,
            transcript,
            task,
        }
    }

    async fn stop(&mut self) {
        self.task.abort();
        assert!((&mut self.task).await.unwrap_err().is_cancelled());
    }

    fn take_requests(&self) -> Vec<RequestSeen> {
        std::mem::take(&mut *self.transcript.requests.lock().unwrap())
    }

    fn assert_no_requests(&self) {
        assert!(
            self.take_requests().is_empty(),
            "unexpected upstream traffic"
        );
    }

    fn assert_calendar_traversal(&self) {
        let calls = self
            .take_requests()
            .into_iter()
            .filter(|req| req.rpc["method"] == "tools/call")
            .map(|req| req.rpc["params"].clone())
            .collect::<Vec<_>>();
        assert_eq!(
            calls,
            [
                json!({"name":CALENDAR, "arguments":calendar_args(None)}),
                json!({"name":CALENDAR, "arguments":calendar_args(Some(CURSOR))}),
            ],
        );
    }

    fn assert_session(&self, bearer: &str, call_params: Option<Value>) {
        let requests = self.take_requests();
        let mut methods = vec![
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
        ];
        if call_params.is_some() {
            methods.push("tools/call");
        }
        let cleaned_up = requests
            .last()
            .is_some_and(|req| req.verb == Method::DELETE);
        if cleaned_up {
            methods.push("DELETE");
        }
        assert_eq!(
            requests
                .iter()
                .map(|req| req.rpc["method"].as_str().unwrap_or(req.verb.as_str()))
                .collect::<Vec<_>>(),
            methods,
        );
        let session = format!(
            "fixture-{}",
            self.transcript.sessions.load(Ordering::SeqCst)
        );
        let expected_auth = format!("Bearer {bearer}");
        for (index, req) in requests.iter().enumerate() {
            assert_eq!(req.auth.as_deref(), Some(expected_auth.as_str()));
            assert_eq!(req.uri, PATH);
            if cleaned_up && index == requests.len() - 1 {
                assert_eq!(req.verb, Method::DELETE);
            } else {
                assert_eq!(req.verb, Method::POST);
            }
            if index == 0 {
                assert_eq!(req.session, None);
            } else {
                assert_eq!(req.session.as_deref(), Some(session.as_str()));
                assert_eq!(req.protocol.as_deref(), Some(PROTOCOL));
            }
        }
        assert!(requests[2].rpc["params"].get("cursor").is_none());
        assert_eq!(requests[3].rpc["params"]["cursor"], "fixture-tools-page-2");
        if let Some(params) = call_params {
            assert_eq!(requests[4].rpc["params"], params);
        }
    }
}

async fn serve_refresh(
    State(trace): State<Arc<Transcript>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    trace.token_forms.lock().unwrap().push(form);
    let exchange = trace.next_exchange.lock().unwrap().take();
    let Some(exchange) = exchange else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid_grant"})),
        )
            .into_response();
    };
    if let Some(LatePage { requested, release }) = exchange.hold {
        if requested.send(()).is_err()
            || !matches!(timeout(Duration::from_secs(8), release).await, Ok(Ok(())))
        {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    (exchange.status, Json(exchange.response)).into_response()
}

async fn serve_fixture(State(trace): State<Arc<Transcript>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let body = to_bytes(body, 64 * 1024).await.unwrap();
    let rpc = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
    let header = |name| {
        parts
            .headers
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    };
    let auth = header("authorization");
    let uri = parts.uri.to_string();
    let at_endpoint = uri == PATH;
    trace.requests.lock().unwrap().push(RequestSeen {
        verb: parts.method.clone(),
        uri,
        auth: auth.clone(),
        session: header("mcp-session-id"),
        protocol: header("mcp-protocol-version"),
        rpc: rpc.clone(),
    });
    if !at_endpoint {
        return StatusCode::NOT_FOUND.into_response();
    }
    match auth.as_deref() {
        Some("Bearer initial" | "Bearer rotated" | "Bearer replacement") => {}
        Some("Bearer rejected") => return fixture_auth_challenge(&header("host").unwrap()),
        _ => return StatusCode::UNAUTHORIZED.into_response(),
    }
    if parts.method == Method::DELETE {
        return StatusCode::NO_CONTENT.into_response();
    }
    if parts.method == Method::GET {
        return fixture_stream_response(&trace, auth.as_deref()).await;
    }
    if parts.method != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let result = |value| json!({"jsonrpc":"2.0", "id":rpc["id"], "result":value});
    match rpc["method"].as_str() {
        Some("initialize") => {
            trace.reconnected.notify_one();
            let session = trace.sessions.fetch_add(1, Ordering::SeqCst) + 1;
            (
                [("mcp-session-id", format!("fixture-{session}"))],
                Json(result(json!({
                    "protocolVersion":PROTOCOL,
                    "capabilities":{"tools":{}},
                    "serverInfo":{"name":"synthetic", "version":"1"},
                }))),
            )
                .into_response()
        }
        Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
        Some("tools/list") if rpc["params"].get("cursor").is_none() => Json(result(json!({
            "tools":[tool(OTHER), tool(WRITE)],
            "nextCursor":"fixture-tools-page-2",
        })))
        .into_response(),
        Some("tools/list") if rpc["params"]["cursor"] == "fixture-tools-page-2" => (
            [(header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {}\n\n", result(json!({"tools":[tool(CALENDAR)]}))),
        )
            .into_response(),
        Some("tools/call") if rpc["params"]["name"] == CALENDAR => {
            if let Some(status) = fixture_call_error(&trace).await {
                return status.into_response();
            }
            let args = &rpc["params"]["arguments"];
            let data = match fixture_calendar_page(
                &trace,
                args,
                auth.as_deref() == Some("Bearer replacement"),
            )
            .await
            {
                Ok(data) => data,
                Err(status) => return status.into_response(),
            };
            Json(result(json!({
                "structuredContent":data,
                "content":[{"type":"text", "text":"Unstructured calendar summary."}],
            })))
            .into_response()
        }
        Some("tools/call") if rpc["params"]["name"] == OTHER => {
            let text = if rpc["params"]["arguments"]["format"] == "prose" {
                "Station PHL is open."
            } else {
                r#"{"station":"PHL","open":true}"#
            };
            Json(result(json!({"content":[{"type":"text", "text":text}]}))).into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

fn fixture_auth_challenge(host: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            format!("Bearer resource_metadata=\"https://{host}/oauth/protected-resource\""),
        )],
    )
        .into_response()
}

async fn fixture_stream_response(trace: &Transcript, auth: Option<&str>) -> Response {
    trace.stream_seen.notify_one();
    let hold = trace.first_idle_get.lock().unwrap().take();
    if let Some(LatePage { requested, release }) = hold {
        requested.send(()).unwrap();
        timeout(Duration::from_secs(8), release)
            .await
            .unwrap()
            .unwrap();
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if auth == Some("Bearer rotated") && trace.rotated_idle_reset.swap(false, Ordering::SeqCst) {
        return StatusCode::NOT_FOUND.into_response();
    }
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

async fn fixture_call_error(trace: &Transcript) -> Option<StatusCode> {
    let hold = trace.late_call_failure.lock().unwrap().take();
    if let Some((LatePage { requested, release }, status)) = hold {
        requested.send(()).unwrap();
        timeout(Duration::from_secs(8), release)
            .await
            .unwrap()
            .unwrap();
        return Some(status);
    }
    trace.next_call_error.lock().unwrap().take()
}

async fn fixture_calendar_page(
    trace: &Transcript,
    args: &Value,
    replacement: bool,
) -> Result<Value, StatusCode> {
    if *args == calendar_args(None) {
        return Ok(page(1));
    }
    if *args != calendar_args(Some(CURSOR)) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let late_page = trace.late_page.lock().unwrap().take();
    if let Some(LatePage { requested, release }) = late_page {
        if requested.send(()).is_err()
            || !matches!(timeout(Duration::from_secs(8), release).await, Ok(Ok(())))
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    if replacement {
        Ok(json!({"events":[], "next_cursor":null}))
    } else {
        Ok(page(2))
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(encoded, "{byte:02x}").unwrap();
    }
    encoded
}

fn tool(name: &str) -> Value {
    let (properties, required) = match name {
        CALENDAR => (
            json!({
                "calendar_id":{"type":"string"},
                "start":{"type":"string", "format":"date-time"},
                "end":{"type":"string", "format":"date-time"},
                "page_size":{"type":"integer", "const":25},
                "cursor":{"type":"string"},
            }),
            json!(["calendar_id", "start", "end", "page_size"]),
        ),
        OTHER => (
            json!({"station":{"type":"string"}, "format":{"type":"string"}}),
            json!(["station"]),
        ),
        WRITE => (
            json!({"description":{"type":"string"}}),
            json!(["description"]),
        ),
        _ => unreachable!("unknown fixture tool"),
    };
    json!({
        "name":name,
        "inputSchema":{
            "type":"object", "properties":properties, "required":required,
            "additionalProperties":false,
        },
        "annotations":{"readOnlyHint":true},
    })
}

fn event(number: u8) -> Value {
    json!({
        "id":format!("evt-{number}"),
        "start":format!("2030-01-01T0{number}:00:00Z"),
        "end":format!("2030-01-01T0{number}:30:00Z"),
    })
}

fn page(number: u8) -> Value {
    json!({
        "events":[event(number)],
        "next_cursor":if number == 1 { Some(CURSOR) } else { None },
    })
}

fn calendar_args(cursor: Option<&str>) -> Value {
    let mut args = json!({"calendar_id":"demo", "page_size":25, "start":START, "end":END});
    if let Some(cursor) = cursor {
        args["cursor"] = json!(cursor);
    }
    args
}

struct Fixture {
    anchor: tempfile::TempDir,
    socket_path: PathBuf,
    upstream: Upstream,
    db: Database,
    renewal_verification_events: Option<RenewalVerificationEvents>,
    before_renewal_events: Option<RenewalVerificationEvents>,
}

#[derive(Clone, Copy)]
struct SocketPolicy<'a> {
    alias: &'a str,
    key: [u8; 32],
    scopes: &'a [&'a str],
    tools: &'a [&'a str],
}

impl Default for SocketPolicy<'_> {
    fn default() -> Self {
        Self {
            alias: SERVER,
            key: KEY_BYTES,
            scopes: &SCOPES,
            tools: &[CALENDAR, OTHER],
        }
    }
}

impl Fixture {
    async fn new() -> Self {
        Self::with_upstream(Upstream::start().await).await
    }

    async fn with_upstream(upstream: Upstream) -> Self {
        Self::with_database(upstream, Database::open_in_memory().await.unwrap())
    }

    fn with_database(upstream: Upstream, db: Database) -> Self {
        let anchor = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(anchor.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let socket_path = anchor.path().canonicalize().unwrap().join("broker.sock");
        Self {
            anchor,
            socket_path,
            upstream,
            db,
            renewal_verification_events: None,
            before_renewal_events: None,
        }
    }

    fn start_socket(&self, grant: McpOAuthGrantId) -> Socket {
        self.start_socket_with_policy(grant, SocketPolicy::default())
    }

    fn start_socket_with_policy(&self, grant: McpOAuthGrantId, policy: SocketPolicy<'_>) -> Socket {
        self.start_socket_with_replies(grant, policy, None)
    }

    fn start_socket_with_replies(
        &self,
        grant: McpOAuthGrantId,
        config: SocketPolicy<'_>,
        replies: Option<mpsc::UnboundedSender<Vec<u8>>>,
    ) -> Socket {
        self.start_socket_with_service(grant, config, replies, None)
    }

    fn start_socket_with_service(
        &self,
        grant: McpOAuthGrantId,
        config: SocketPolicy<'_>,
        replies: Option<mpsc::UnboundedSender<Vec<u8>>>,
        renewal: Option<Arc<McpClientManager>>,
    ) -> Socket {
        let alias = config.alias;
        let verifier = hex(&Sha256::digest(config.key));
        let scopes = json!(config.scopes);
        let tools = json!(config.tools);
        let socket = self.socket_path.to_str().unwrap();
        let endpoint = &self.upstream.endpoint;
        let policy = Policy::parse(&format!(
            r#"
version = 1
enabled = true
socket_path = "{socket}"
[servers.{alias}]
endpoint = "{endpoint}"
slot = "{SLOT}"
scopes = {scopes}
[clients.fixture]
token_sha256 = "{verifier}"
[clients.fixture.grants.{alias}]
grant_id = "{grant}"
tools = {tools}
"#
        ))
        .unwrap()
        .unwrap();
        let anchor = self.anchor.path().canonicalize().unwrap();
        let listener = Listener::bind_for_tests(policy.socket_path(), &anchor).unwrap();
        let mut service = Service::new(policy, super::SavedGrants::new(self.db.clone()));
        service.renewal_verification_events = self.renewal_verification_events.clone();
        service.before_renewal_events = self.before_renewal_events.clone();
        let stop = CancellationToken::new();
        if let Some(manager) = renewal {
            service = service.with_renewal(manager, stop.clone());
        } else {
            service.fixture_root = Some(self.upstream.root.clone());
        }
        let listener_stop = stop.clone();
        let task = tokio::spawn(async move {
            listener
                .serve(listener_stop, |frame, deadline| {
                    let service = &service;
                    let replies = replies.as_ref();
                    async move {
                        let reply = service.handle(frame, deadline).await;
                        if let Some(replies) = replies {
                            let _ = replies.send(reply.clone());
                        }
                        reply
                    }
                })
                .await
                .unwrap();
        });
        Socket { stop, task }
    }

    fn token(&self, bearer: &str) -> McpOAuthTokenWrite {
        McpOAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            refresh_target: None,
            server_name: SLOT.into(),
            resource_uri: self.upstream.endpoint.clone(),
            scopes: SCOPES.join(" "),
            access_token: bearer.into(),
            refresh_token: Some(format!("synthetic-refresh-{bearer}")),
            expires_at: phoenix_time::utc_now().timestamp() + 3_600,
            loopback_registration_id: None,
            gmail_desktop_binding: None,
        }
    }

    async fn replace(&self, bearer: &str) -> McpOAuthGrantId {
        self.db
            .replace_mcp_oauth_token(&self.token(bearer))
            .await
            .unwrap()
    }

    async fn refresh(&self, grant: McpOAuthGrantId, bearer: &str) {
        self.refresh_with(grant, &self.token(bearer)).await;
    }

    async fn refresh_with(&self, grant: McpOAuthGrantId, token: &McpOAuthTokenWrite) {
        assert!(self.db.refresh_mcp_oauth_token(grant, token).await.unwrap());
    }

    async fn request(&self, mut request: Value) -> Value {
        let fields = request.as_object_mut().unwrap();
        fields.entry("v").or_insert(json!(1));
        fields
            .entry("token")
            .or_insert_with(|| json!(hex(&KEY_BYTES)));
        fields.entry("server").or_insert(json!(SERVER));
        timeout(Duration::from_secs(12), async {
            let mut stream = UnixStream::connect(&self.socket_path).await.unwrap();
            stream
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let mut reply = Vec::new();
            stream.read_to_end(&mut reply).await.unwrap();
            assert_eq!(reply.pop(), Some(b'\n'), "missing reply frame");
            assert!(!reply.contains(&b'\n'));
            serde_json::from_slice(&reply).unwrap()
        })
        .await
        .expect("broker response deadline")
    }

    async fn check(&self, discovery: &Value, tool: &str) -> Value {
        self.request(check_request(discovery, tool)).await
    }

    async fn assert_check_error(&self, discovery: &Value, tool: &str, code: &str) {
        assert_error(&self.check(discovery, tool).await, code, "not_sent");
        self.upstream.assert_no_requests();
    }

    async fn discover(&self) -> Value {
        self.request(json!({"op":"discover"})).await
    }

    async fn discover_with(&self, bearer: &str) -> Value {
        let discovery = self.discover().await;
        self.upstream.assert_session(bearer, None);
        let source = discovery["source_revision"].as_str().unwrap();
        assert_eq!(
            discovery,
            json!({"v":1, "ok":true, "source_revision":source, "tools":discovery["tools"]}),
        );
        discovery
    }

    async fn call_with(&self, bearer: &str, discovery: &Value, tool: &str, args: &Value) -> Value {
        let reply = self.call(discovery, tool, args).await;
        self.upstream
            .assert_session(bearer, Some(json!({"name":tool, "arguments":args})));
        reply
    }

    async fn call(&self, discovery: &Value, tool: &str, arguments: &Value) -> Value {
        // A non-granted tool cannot obtain a revision of its own.
        let tools = discovery["tools"].as_array().unwrap();
        let capability = tools
            .iter()
            .find(|t| t["name"] == tool)
            .unwrap_or(&tools[0]);
        self.request(json!({
            "op":"call", "tool":tool, "arguments":arguments,
            "source_revision":discovery["source_revision"],
            "schema_revision":capability["schema_revision"],
        }))
        .await
    }
}

struct Socket {
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Socket {
    async fn close(mut self) {
        self.stop.cancel();
        timeout(Duration::from_secs(2), &mut self.task)
            .await
            .expect("fixture socket did not stop")
            .unwrap();
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn check_request(discovery: &Value, tool: &str) -> Value {
    json!({"op":"check", "tool":tool, "source_revision":discovery["source_revision"]})
}

fn assert_eligible(reply: &Value) {
    assert_eq!(
        reply,
        &json!({"v":1, "ok":true, "status":"locally_eligible"})
    );
}

#[track_caller]
fn assert_error(reply: &Value, code: &str, dispatch: &str) {
    assert_eq!(
        reply,
        &json!({"v":1, "ok":false, "code":code, "dispatch":dispatch})
    );
}

fn assert_data(reply: &Value, data: &Value) {
    assert_eq!(reply, &json!({"v":1, "ok":true, "data":data}));
}

#[tokio::test]
async fn unix_calendar_pages_survive_same_grant_refresh_without_exposing_writes() {
    let fixture = Fixture::new().await;
    let grant = fixture.replace("initial").await;
    let socket = fixture.start_socket_with_policy(
        grant,
        SocketPolicy {
            tools: &[CALENDAR],
            ..SocketPolicy::default()
        },
    );
    let discovery = fixture.discover_with("initial").await;
    let tools = discovery["tools"].as_array().unwrap();
    let schema = tools[0]["schema_revision"].as_str().unwrap();
    assert_eq!(
        tools.as_slice(),
        [
            json!({"name":CALENDAR, "input_schema":tool(CALENDAR)["inputSchema"], "schema_revision":schema})
        ],
    );

    assert_error(
        &fixture
            .call(&discovery, WRITE, &json!({"description":"denied"}))
            .await,
        "denied",
        "not_sent",
    );
    fixture.upstream.assert_no_requests();

    assert_error(
        &fixture
            .request(json!({
                "op":"call", "tool":CALENDAR, "arguments":calendar_args(None),
                "source_revision":discovery["source_revision"],
                "schema_revision":format!("{schema}-stale"),
            }))
            .await,
        "stale_capability",
        "not_sent",
    );
    fixture.upstream.assert_session("initial", None);

    let first = fixture
        .call_with("initial", &discovery, CALENDAR, &calendar_args(None))
        .await;
    let second_args = calendar_args(Some(first["data"]["next_cursor"].as_str().unwrap()));
    assert_data(&first, &page(1));

    fixture.refresh(grant, "rotated").await;
    let second = fixture
        .call_with("rotated", &discovery, CALENDAR, &second_args)
        .await;
    assert_data(&second, &page(2));
    assert_eq!(fixture.discover_with("rotated").await, discovery);
    socket.close().await;
}

#[tokio::test]
async fn unix_check_needs_neither_a_decodable_bearer_nor_an_available_upstream() {
    let mut fixture = Fixture::new().await;
    let grant = fixture.replace("initial").await;
    let socket = fixture.start_socket(grant);
    let discovery = fixture.discover_with("initial").await;
    let connections = fixture
        .upstream
        .transcript
        .connections
        .load(Ordering::SeqCst);

    assert_eligible(&fixture.check(&discovery, CALENDAR).await);
    fixture.upstream.assert_no_requests();
    fixture
        .assert_check_error(&discovery, WRITE, "denied")
        .await;

    let mut extra_field = check_request(&discovery, CALENDAR);
    extra_field["schema_revision"] = json!("not-part-of-check");
    assert_error(
        &fixture.request(extra_field).await,
        "invalid_request",
        "not_sent",
    );

    // Keep valid grant metadata beside an access token SQLite cannot decode as UTF-8.
    sqlx::query(
        "UPDATE mcp_oauth_tokens SET access_token = CAST(X'FF' AS TEXT) WHERE server_name = ?1",
    )
    .bind(SLOT)
    .execute(fixture.db.pool())
    .await
    .unwrap();
    assert!(fixture.db.mcp_broker_grant(SLOT).await.is_err());
    assert_eligible(&fixture.check(&discovery, CALENDAR).await);
    fixture.upstream.assert_no_requests();
    assert_eq!(
        fixture
            .upstream
            .transcript
            .connections
            .load(Ordering::SeqCst),
        connections,
    );

    fixture.refresh(grant, "rotated").await;
    fixture.upstream.stop().await;
    assert_error(&fixture.discover().await, "unavailable", "not_sent");
    assert_eligible(&fixture.check(&discovery, CALENDAR).await);
    fixture
        .assert_check_error(&discovery, WRITE, "denied")
        .await;
    socket.close().await;
}

#[tokio::test]
async fn unix_check_rechecks_client_key_tool_and_alias_after_restart() {
    let fixture = Fixture::new().await;
    let grant = fixture.replace("initial").await;
    let socket = fixture.start_socket(grant);
    let discovery = fixture.discover_with("initial").await;
    assert_eligible(&fixture.check(&discovery, CALENDAR).await);
    fixture.upstream.assert_no_requests();
    socket.close().await;

    let socket = fixture.start_socket_with_policy(
        grant,
        SocketPolicy {
            key: ROTATED_KEY_BYTES,
            ..SocketPolicy::default()
        },
    );
    fixture
        .assert_check_error(&discovery, CALENDAR, "unauthenticated")
        .await;
    let mut rotated = check_request(&discovery, CALENDAR);
    rotated["token"] = json!(hex(&ROTATED_KEY_BYTES));
    assert_eligible(&fixture.request(rotated).await);
    fixture.upstream.assert_no_requests();
    socket.close().await;

    let socket = fixture.start_socket_with_policy(
        grant,
        SocketPolicy {
            tools: &[OTHER],
            ..SocketPolicy::default()
        },
    );
    fixture
        .assert_check_error(&discovery, CALENDAR, "denied")
        .await;
    assert_eligible(&fixture.check(&discovery, OTHER).await);
    fixture.upstream.assert_no_requests();
    socket.close().await;

    let alias = "renamed-calendar";
    let socket = fixture.start_socket_with_policy(
        grant,
        SocketPolicy {
            alias,
            ..SocketPolicy::default()
        },
    );
    fixture
        .assert_check_error(&discovery, CALENDAR, "denied")
        .await;
    let mut rebound = check_request(&discovery, CALENDAR);
    rebound["server"] = json!(alias);
    assert_error(
        &fixture.request(rebound).await,
        "source_changed",
        "not_sent",
    );
    fixture.upstream.assert_no_requests();
    socket.close().await;
}

#[tokio::test]
async fn unix_check_requires_the_full_scope_set() {
    let fixture = Fixture::new().await;
    let extra_scopes = (0..40)
        .map(|n| format!("fixture.scope.{n}"))
        .collect::<Vec<_>>();
    let scopes = SCOPES
        .into_iter()
        .chain(extra_scopes.iter().map(String::as_str))
        .collect::<Vec<_>>();
    let approved_scopes = scopes.join(" ");
    let mut token = fixture.token("initial");
    token.scopes.clone_from(&approved_scopes);
    let grant = fixture.db.replace_mcp_oauth_token(&token).await.unwrap();
    let socket = fixture.start_socket_with_policy(
        grant,
        SocketPolicy {
            scopes: &scopes,
            ..SocketPolicy::default()
        },
    );
    let discovery = fixture.discover_with("initial").await;
    assert_eligible(&fixture.check(&discovery, CALENDAR).await);
    fixture.upstream.assert_no_requests();

    for changed_scopes in [
        format!("{approved_scopes} calendar.delete"),
        scopes[..scopes.len() - 1].join(" "),
        String::new(),
        approved_scopes.replacen(' ', "\t", 1),
        format!("{approved_scopes:width$}", width = 16 * 1024 + 1),
    ] {
        token.scopes = changed_scopes;
        fixture.refresh_with(grant, &token).await;
        fixture
            .assert_check_error(&discovery, CALENDAR, "denied")
            .await;
        assert_error(&fixture.discover().await, "denied", "not_sent");
        assert_error(
            &fixture
                .call(&discovery, CALENDAR, &calendar_args(None))
                .await,
            "denied",
            "not_sent",
        );
        fixture.upstream.assert_no_requests();
    }

    token.scopes = scopes.iter().rev().copied().collect::<Vec<_>>().join(" ");
    fixture.refresh_with(grant, &token).await;
    assert_eligible(&fixture.check(&discovery, CALENDAR).await);
    fixture.upstream.assert_no_requests();
    socket.close().await;

    let reduced = &scopes[..scopes.len() - 1];
    token.scopes = reduced.join(" ");
    fixture.refresh_with(grant, &token).await;
    let socket = fixture.start_socket_with_policy(
        grant,
        SocketPolicy {
            scopes: reduced,
            ..SocketPolicy::default()
        },
    );
    fixture
        .assert_check_error(&discovery, CALENDAR, "source_changed")
        .await;
    fixture.upstream.assert_no_requests();
    socket.close().await;
}

#[tokio::test]
async fn unix_check_rechecks_saved_grant_state() {
    let fixture = Fixture::new().await;
    let grant = fixture.replace("initial").await;
    let socket = fixture.start_socket(grant);
    let discovery = fixture.discover_with("initial").await;

    let mut expired = fixture.token("rotated");
    expired.expires_at = phoenix_time::utc_now().timestamp() - 60;
    fixture.refresh_with(grant, &expired).await;
    fixture
        .assert_check_error(&discovery, CALENDAR, "reauth_required")
        .await;
    fixture.refresh(grant, "rotated").await;
    assert_eligible(&fixture.check(&discovery, CALENDAR).await);
    fixture.upstream.assert_no_requests();

    fixture.db.disable_mcp_server(SLOT).await.unwrap();
    fixture
        .assert_check_error(&discovery, CALENDAR, "denied")
        .await;
    fixture.db.enable_mcp_server(SLOT).await.unwrap();
    assert_eligible(&fixture.check(&discovery, CALENDAR).await);
    fixture.upstream.assert_no_requests();

    fixture.db.record_mcp_oauth_removal(SLOT).await.unwrap();
    fixture
        .assert_check_error(&discovery, CALENDAR, "denied")
        .await;
    fixture.db.complete_mcp_oauth_removal(SLOT).await.unwrap();
    fixture
        .assert_check_error(&discovery, CALENDAR, "reauth_required")
        .await;

    fixture.db.pool().close().await;
    fixture
        .assert_check_error(&discovery, CALENDAR, "unavailable")
        .await;
    socket.close().await;
}

#[tokio::test]
async fn unix_pagination_fences_same_slot_replacement_even_after_reapproval() {
    let fixture = Fixture::new().await;
    let grant = fixture.replace("initial").await;
    let socket = fixture.start_socket(grant);
    let discovery = fixture.discover_with("initial").await;
    let first = fixture
        .call_with("initial", &discovery, CALENDAR, &calendar_args(None))
        .await;
    let next_args = calendar_args(Some(first["data"]["next_cursor"].as_str().unwrap()));
    assert_data(&first, &page(1));

    let replacement = fixture.replace("replacement").await;
    assert_ne!(replacement, grant);
    fixture
        .assert_check_error(&discovery, CALENDAR, "approval_required")
        .await;
    assert_error(&fixture.discover().await, "approval_required", "not_sent");
    assert_error(
        &fixture.call(&discovery, CALENDAR, &next_args).await,
        "approval_required",
        "not_sent",
    );
    fixture.upstream.assert_no_requests();
    socket.close().await;

    let reapproved = fixture.start_socket(replacement);
    fixture
        .assert_check_error(&discovery, CALENDAR, "source_changed")
        .await;
    assert_error(
        &fixture.call(&discovery, CALENDAR, &next_args).await,
        "source_changed",
        "not_sent",
    );
    fixture.upstream.assert_no_requests();
    let new_discovery = fixture.discover_with("replacement").await;
    assert_ne!(
        new_discovery["source_revision"],
        discovery["source_revision"]
    );
    assert_eq!(new_discovery["tools"], discovery["tools"]);
    assert_eligible(&fixture.check(&new_discovery, CALENDAR).await);
    fixture.upstream.assert_no_requests();
    // The replacement would have returned a plausible terminal page if sent the old cursor.
    assert_data(
        &fixture
            .call_with("replacement", &new_discovery, CALENDAR, &next_args)
            .await,
        &json!({"events":[], "next_cursor":null}),
    );
    reapproved.close().await;
}

#[tokio::test]
async fn unix_generic_read_accepts_json_text_but_not_prose_or_oauth_recovery() {
    let fixture = Fixture::new().await;
    let grant = fixture.replace("initial").await;
    let socket = fixture.start_socket(grant);
    let discovery = fixture.discover_with("initial").await;
    let args = json!({"station":"PHL"});
    assert_data(
        &fixture.call_with("initial", &discovery, OTHER, &args).await,
        &json!({"station":"PHL", "open":true}),
    );
    let prose_args = json!({"station":"PHL", "format":"prose"});
    assert_error(
        &fixture
            .call_with("initial", &discovery, OTHER, &prose_args)
            .await,
        "invalid_result",
        "sent",
    );

    for bearer in ["rejected", "not-on-allowlist"] {
        fixture.refresh(grant, bearer).await;
        assert_error(
            &fixture.call(&discovery, OTHER, &args).await,
            "reauth_required",
            "not_sent",
        );
        let requests = fixture.upstream.take_requests();
        let [attempt] = requests.as_slice() else {
            panic!(
                "expected only the rejected initialize, got {} requests",
                requests.len()
            );
        };
        assert_eq!(attempt.verb, Method::POST);
        assert_eq!(attempt.uri, PATH);
        assert_eq!(attempt.auth, Some(format!("Bearer {bearer}")));
        assert_eq!(attempt.rpc["method"], "initialize");
    }
    socket.close().await;
}

fn python_calendar(socket: &Path, key: &Path) -> tokio::process::Child {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/examples/mcp_broker_inventory.py");
    Command::new("python3")
        .env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
        )
        .args(["-I", "-B"])
        .arg(script)
        .arg(socket)
        .args([START, END, "--key-file"])
        .arg(key)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("run the disposable calendar example with python3 (3.10+)")
}

fn assert_python_report(output: &Output, code: i32, expected: &Value) {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        &serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        expected
    );
}

#[tokio::test]
#[ignore = "manual qualification: needs python3 (3.10+) and a four-second wall-clock deadline"]
async fn unix_python_calendar_completes_or_stops_before_late_final_page() {
    let fixture = Fixture::new().await;
    let grant = fixture.replace("initial").await;
    let key = fixture.anchor.path().join("client.key");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&key)
        .unwrap();
    writeln!(file, "{}", hex(&KEY_BYTES)).unwrap();
    drop(file);

    let socket = fixture.start_socket(grant);
    let window = json!({"start":START, "end":END});
    let output = timeout(
        Duration::from_secs(6),
        python_calendar(&fixture.socket_path, &key).wait_with_output(),
    )
    .await
    .expect("Python complete traversal did not exit")
    .unwrap();
    assert_python_report(
        &output,
        0,
        &json!({
            "status":"complete", "window":window, "events":[event(1), event(2)],
        }),
    );
    fixture.upstream.assert_calendar_traversal();
    socket.close().await;

    let (replies, mut replies_rx) = mpsc::unbounded_channel();
    let socket = fixture.start_socket_with_replies(grant, SocketPolicy::default(), Some(replies));
    let (requested, requested_rx) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    *fixture.upstream.transcript.late_page.lock().unwrap() = Some(LatePage {
        requested,
        release: release_rx,
    });

    // Hold the terminal page until Python has exited; no timed guess about when it got there.
    let started = Instant::now();
    let child = python_calendar(&fixture.socket_path, &key);
    let output = timeout(Duration::from_secs(6), async {
        requested_rx.await.expect("upstream did not receive page 2");
        child.wait_with_output().await.unwrap()
    })
    .await
    .expect("Python did not request page 2 and exit near its four-second deadline");
    let elapsed = started.elapsed();
    assert!(
        (Duration::from_secs(4)..Duration::from_secs(6)).contains(&elapsed),
        "Python exited after {elapsed:?}"
    );
    assert_python_report(
        &output,
        1,
        &json!({
            "status":"incomplete", "window":window, "page":2, "reason":"deadline_exceeded",
        }),
    );

    // The broker still has time to accept the valid page even though its client has gone.
    release
        .send(())
        .expect("upstream stopped waiting for page 2");
    let terminal = timeout(Duration::from_secs(2), async {
        let discovery: Value = serde_json::from_slice(&replies_rx.recv().await.unwrap()).unwrap();
        assert_eq!(discovery["ok"], true);
        let first = serde_json::from_slice(&replies_rx.recv().await.unwrap()).unwrap();
        assert_data(&first, &page(1));
        serde_json::from_slice(&replies_rx.recv().await.unwrap()).unwrap()
    })
    .await
    .expect("broker did not receive the released page before its deadline");
    assert_data(&terminal, &page(2));
    assert!(started.elapsed() < Duration::from_secs(10));
    fixture.upstream.assert_calendar_traversal();
    socket.close().await;
}

// On macOS reqwest uses Keychain trust, not SSL_CERT_FILE; never install a fixture CA globally.
#[cfg(target_os = "linux")]
mod renewal {
    use super::*;
    use crate::{coordinator_extensions::PathTrust, mcp_oauth_store::DbOAuthStore};
    use phoenix_db::McpOAuthRefreshTarget;
    use phoenix_mcp::{
        oauth::{BrokerRotationSettlement, OAuthRegistrationRecord, OAuthStore, OAuthTokenWrite},
        McpConnState,
    };
    use std::os::unix::fs::MetadataExt as _;

    const OAUTH_CLIENT: &str = "synthetic-broker-client";
    const OLD_REFRESH: &str = "synthetic-original-refresh";
    const ROTATED_REFRESH: &str = "synthetic-rotated-refresh";

    struct RenewalFixture {
        fixture: Fixture,
        manager: Arc<McpClientManager>,
        store: Arc<DbOAuthStore>,
        grant: McpOAuthGrantId,
        socket: Socket,
    }

    impl RenewalFixture {
        async fn start(home: &Path, recorded_target: bool) -> Self {
            Self::start_with_options(home, recorded_target, None, None, None).await
        }

        async fn start_with_options(
            home: &Path,
            recorded_target: bool,
            renewal_verification_events: Option<RenewalVerificationEvents>,
            first_idle_get: Option<LatePage>,
            before_renewal_events: Option<RenewalVerificationEvents>,
        ) -> Self {
            Self::start_with_database(
                home,
                recorded_target,
                renewal_verification_events,
                first_idle_get,
                before_renewal_events,
                Database::open_in_memory().await.unwrap(),
            )
            .await
        }

        async fn start_with_database(
            home: &Path,
            recorded_target: bool,
            renewal_verification_events: Option<RenewalVerificationEvents>,
            first_idle_get: Option<LatePage>,
            before_renewal_events: Option<RenewalVerificationEvents>,
            db: Database,
        ) -> Self {
            let upstream = Upstream::start_with_tls(
                fs::read(home.join("root.pem")).unwrap(),
                fs::read(home.join("leaf.der")).unwrap().into(),
                fs::read(home.join("leaf-key.der")).unwrap().into(),
            )
            .await;
            *upstream.transcript.first_idle_get.lock().unwrap() = first_idle_get;
            let mut fixture = Fixture::with_database(upstream, db);
            fixture.renewal_verification_events = renewal_verification_events;
            fixture.before_renewal_events = before_renewal_events;
            let endpoint = &fixture.upstream.endpoint;
            let issuer = endpoint.strip_suffix(PATH).unwrap();
            write_native_config(home, endpoint);
            let store = Arc::new(DbOAuthStore::new(fixture.db.clone()));
            let manager = native_manager(home, &store);
            store
                .upsert_registration(&OAuthRegistrationRecord {
                    auth_server: issuer.into(),
                    redirect_uri: None,
                    client_id: OAUTH_CLIENT.into(),
                    client_secret: None,
                    token_endpoint_auth_method: "none".into(),
                })
                .await
                .unwrap();
            let grant = store
                .replace_token(&OAuthTokenWrite {
                    consent_request: None,
                    scope_observation:
                        phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
                    server_name: SLOT.into(),
                    refresh_target: recorded_target.then(|| McpOAuthRefreshTarget {
                        issuer: issuer.into(),
                        token_endpoint: format!("{issuer}{TOKEN_PATH}"),
                        client_id: OAUTH_CLIENT.into(),
                    }),
                    loopback_registration_id: None,
                    gmail_desktop_binding: None,
                    resource: endpoint.clone(),
                    scopes: SCOPES.map(str::to_owned).into(),
                    access_token: "initial".into(),
                    refresh_token: Some(OLD_REFRESH.into()),
                    expires_at: phoenix_time::utc_now().timestamp() + 3600,
                })
                .await
                .unwrap();
            assert_restored_connection(&manager, &fixture.upstream, "initial").await;
            let socket = fixture.start_socket_with_service(
                grant,
                SocketPolicy::default(),
                None,
                Some(manager.clone()),
            );
            Self {
                fixture,
                manager,
                store,
                grant,
                socket,
            }
        }

        fn renewal_pin(&self) -> phoenix_mcp::BrokerGrantPin {
            phoenix_mcp::BrokerGrantPin {
                slot: SLOT.into(),
                endpoint: self.fixture.upstream.endpoint.parse().unwrap(),
                grant_id: self.grant,
                scopes: SCOPES.map(str::to_owned).into(),
            }
        }

        async fn expire(&self) {
            let mut row = self.store.token(SLOT).await.unwrap().unwrap();
            assert_eq!(row.grant_id, self.grant);
            row.token.expires_at = phoenix_time::utc_now().timestamp() - 1;
            assert!(self
                .store
                .refresh_token(self.grant, &row.token)
                .await
                .unwrap());
        }

        fn respond_to_refresh(&self, scope: &str, hold: Option<LatePage>) {
            self.arm_exchange(TokenExchange {
                status: StatusCode::OK,
                response: json!({
                    "access_token": "rotated",
                    "refresh_token": ROTATED_REFRESH,
                    "token_type": "Bearer",
                    "scope": scope,
                    "expires_in": 3600,
                }),
                hold,
            });
        }

        fn arm_exchange(&self, exchange: TokenExchange) {
            assert!(self
                .fixture
                .upstream
                .transcript
                .next_exchange
                .lock()
                .unwrap()
                .replace(exchange)
                .is_none());
        }

        fn assert_exchanges(&self, expected: usize) {
            let trace = &self.fixture.upstream.transcript;
            let forms = trace.token_forms.lock().unwrap();
            assert_eq!(forms.len(), expected, "unexpected OAuth exchanges");
            for form in forms.iter() {
                assert_eq!(
                    form,
                    &HashMap::from([
                        ("grant_type".into(), "refresh_token".into()),
                        ("refresh_token".into(), OLD_REFRESH.into()),
                        ("client_id".into(), OAUTH_CLIENT.into()),
                        ("resource".into(), self.fixture.upstream.endpoint.clone()),
                    ])
                );
            }
        }

        async fn assert_rotation(&self, scopes: &[&str]) {
            let row = self.store.token(SLOT).await.unwrap().unwrap();
            assert_eq!(row.grant_id, self.grant);
            assert_eq!(row.token.scopes, scopes);
            assert_eq!(row.token.access_token, "rotated");
            assert_eq!(row.token.refresh_token.as_deref(), Some(ROTATED_REFRESH));
            assert!(row.token.expires_at > phoenix_time::utc_now().timestamp());
        }

        async fn close(self) {
            self.socket.close().await;
            self.manager.shutdown().await;
        }
    }

    fn write_native_config(home: &Path, endpoint: &str) {
        let native = home.join("phoenix-ide/config.toml");
        fs::create_dir_all(native.parent().unwrap()).unwrap();
        fs::write(native, format!("version = 1\n[mcp_servers.{SLOT}]\ntype = 'http'\nurl = '{endpoint}'\noauth = true\n")).unwrap();
    }

    fn native_manager(home: &Path, store: &Arc<DbOAuthStore>) -> Arc<McpClientManager> {
        let native = home.join("phoenix-ide/config.toml");
        let trust = PathTrust::anchored(home, vec![home.metadata().unwrap().uid()]);
        let manager = Arc::new(McpClientManager::new());
        manager.set_native_oauth_config_reader(Arc::new(move || {
            let dir = trust.resolve_dir(native.parent()?).ok()?;
            let contents = trust.read_file(&dir, "config.toml", 1024 * 1024).ok()?;
            McpClientManager::parse_native_mcp_config(&contents, &native).ok()
        }));
        manager.set_oauth_store(store.clone());
        manager
    }

    async fn assert_restored_connection(
        manager: &McpClientManager,
        upstream: &Upstream,
        expected_bearer: &str,
    ) {
        assert_eq!(manager.reload().await.unwrap().added, [SLOT]);
        manager.wait_for_servers_settled().await;
        let status = manager.status().await;
        assert_eq!(status.len(), 1, "{status:?}");
        assert_eq!(status[0].state, McpConnState::Ready, "{status:?}");
        assert!(status[0].pending_oauth_url.is_none(), "{status:?}");
        timeout(
            Duration::from_secs(5),
            upstream.transcript.stream_seen.notified(),
        )
        .await
        .expect("ordinary MCP connection did not try its initial GET stream");
        let startup = upstream.take_requests();
        assert!(startup.iter().any(|req| req.rpc["method"] == "initialize"));
        let expected = format!("Bearer {expected_bearer}");
        assert!(startup.iter().all(|req| req.uri == PATH
            && req.auth.as_deref() == Some(expected.as_str())
            && req.rpc["method"] != "tools/call"));
    }

    fn hold_response() -> (LatePage, oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (requested, seen) = oneshot::channel();
        let (release, wait) = oneshot::channel();
        (
            LatePage {
                requested,
                release: wait,
            },
            seen,
            release,
        )
    }

    async fn exchange_started(seen: oneshot::Receiver<()>) {
        timeout(Duration::from_secs(5), seen)
            .await
            .expect("no pinned refresh arrived")
            .unwrap();
    }

    async fn passive_then_concurrent_reads(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let accepted = f.upstream.transcript.connections.load(Ordering::SeqCst);
        f.assert_check_error(&discovery, CALENDAR, "reauth_required")
            .await;
        assert_eq!(
            serde_json::to_value(crate::mcp_broker::inspect(&f.db, &run.manager, SLOT).await)
                .unwrap(),
            json!({"status":"not_eligible", "reason":"grant_expired"}),
        );
        assert_error(
            &f.request(json!({"op":"discover", "token":hex(&ROTATED_KEY_BYTES)}))
                .await,
            "unauthenticated",
            "not_sent",
        );
        assert_error(
            &f.call(&discovery, WRITE, &json!({"description":"never sent"}))
                .await,
            "denied",
            "not_sent",
        );
        let mut bogus_source = discovery.clone();
        bogus_source["source_revision"] = json!("unselected");
        assert_error(
            &f.call(&bogus_source, CALENDAR, &calendar_args(None)).await,
            "source_changed",
            "not_sent",
        );
        f.upstream.assert_no_requests();
        run.assert_exchanges(0);
        assert_eq!(
            f.upstream.transcript.connections.load(Ordering::SeqCst),
            accepted
        );

        let (hold, seen, release) = hold_response();
        run.respond_to_refresh(&SCOPES.join(" "), Some(hold));
        let args = calendar_args(None);
        let first = f.call(&discovery, CALENDAR, &args);
        let overlapping = async {
            exchange_started(seen).await;
            let join = run.manager.renew_broker_grant(
                run.renewal_pin(),
                Instant::now() + Duration::from_secs(6),
                CancellationToken::new(),
            );
            tokio::pin!(join);
            assert!(futures::poll!(&mut join).is_pending());
            run.assert_exchanges(1);
            f.upstream.assert_no_requests();
            release.send(()).unwrap();
            assert!(join.await.is_ok());
            let second = f.call(&discovery, CALENDAR, &args);
            second.await
        };
        let (first, second) = tokio::join!(first, overlapping);
        assert_data(&first, &page(1));
        assert_data(&second, &page(1));
        run.assert_exchanges(1);
        run.assert_rotation(&SCOPES).await;
        let requests = f.upstream.take_requests();
        assert!(
            requests.iter().all(|request| request.uri == PATH
                && request.auth.as_deref() == Some("Bearer rotated")
                && matches!(request.verb, Method::POST | Method::DELETE)),
            "unexpected MCP probe or stale bearer"
        );
        for (method, count) in [("initialize", 2), ("tools/call", 2)] {
            assert_eq!(
                requests
                    .iter()
                    .filter(|request| request.rpc["method"] == method)
                    .count(),
                count,
                "{method}"
            );
        }
        assert_eligible(&f.check(&discovery, CALENDAR).await);
        f.upstream.assert_no_requests();
        run.manager
            .call_tool(SLOT, CALENDAR, calendar_args(None))
            .await
            .unwrap();
        let ordinary = f.upstream.take_requests();
        assert_eq!(ordinary.len(), 1);
        assert_eq!(ordinary[0].rpc["method"], "tools/call");
        assert_eq!(ordinary[0].auth.as_deref(), Some("Bearer rotated"));
        run.assert_exchanges(1);
        run.close().await;
    }

    async fn concurrent_reader_rebinds_an_accepted_rotation_before_the_winning_flight_finishes(
        home: &Path,
    ) {
        let (hook, mut arrivals) = mpsc::unbounded_channel();
        let run = RenewalFixture::start_with_options(home, true, None, None, Some(hook)).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        run.respond_to_refresh(&SCOPES.join(" "), None);
        let (published, finish_flight) = run.manager.hold_next_broker_completion_for_test();
        let args = calendar_args(None);
        {
            let first = f.call(&discovery, CALENDAR, &args);
            tokio::pin!(first);
            let first_renewal = timeout(Duration::from_secs(4), async {
                tokio::select! {
                    arrived = arrivals.recv() => arrived.unwrap(),
                    result = &mut first => panic!("first read prematurely returned: {result}"),
                }
            })
            .await
            .unwrap();
            let second = f.call(&discovery, CALENDAR, &args);
            tokio::pin!(second);
            let second_renewal = timeout(Duration::from_secs(4), async {
                tokio::select! {
                    arrived = arrivals.recv() => arrived.unwrap(),
                    result = &mut second => panic!("second read prematurely returned: {result}"),
                }
            })
            .await
            .unwrap();
            first_renewal.send(()).unwrap();
            timeout(Duration::from_secs(4), async {
                tokio::select! {
                    arrived = published => arrived.unwrap(),
                    result = &mut first => panic!("winning flight prematurely returned: {result}"),
                }
            })
            .await
            .unwrap();
            second_renewal.send(()).unwrap();
            assert_data(&second.await, &page(1));
            run.assert_exchanges(1);
            f.upstream
                .assert_session("rotated", Some(json!({"name":CALENDAR, "arguments":args})));
            finish_flight.send(()).unwrap();
            assert_data(&first.await, &page(1));
            run.assert_exchanges(1);
            f.upstream
                .assert_session("rotated", Some(json!({"name":CALENDAR, "arguments":args})));
        }
        run.close().await;
    }

    async fn expired_discovery_renews_only_the_current_native_endpoint(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        run.expire().await;
        let native_config = home.join("phoenix-ide/config.toml");
        let original = fs::read_to_string(&native_config).unwrap();
        let endpoint = run.store.token(SLOT).await.unwrap().unwrap().token.resource;
        let changed = original.replace(&endpoint, &format!("{endpoint}/unapproved"));
        assert_ne!(original, changed);
        fs::write(&native_config, changed).unwrap();
        assert_error(&f.discover().await, "denied", "not_sent");
        run.assert_exchanges(0);
        f.upstream.assert_no_requests();
        fs::write(&native_config, original).unwrap();
        run.respond_to_refresh(&SCOPES.join(" "), None);
        let _ = f.discover_with("rotated").await;
        run.assert_exchanges(1);
        run.assert_rotation(&SCOPES).await;
        run.close().await;
    }

    async fn changed_scopes_and_legacy_refuse(home: &Path) {
        for recorded_target in [true, false] {
            let run = RenewalFixture::start(home, recorded_target).await;
            let f = &run.fixture;
            let discovery = f.discover_with("initial").await;
            run.expire().await;
            if !recorded_target {
                // Startup served this short-lived grant. After expiry the row is
                // still Ready, and has a refresh token but no verified target.
                assert_eq!(run.manager.status().await[0].state, McpConnState::Ready);
                f.assert_check_error(&discovery, CALENDAR, "reauth_required")
                    .await;
                assert_error(&f.discover().await, "reauth_required", "not_sent");
            }
            let code = if recorded_target {
                run.respond_to_refresh(SCOPES[0], None);
                "denied"
            } else {
                "reauth_required"
            };
            assert_error(
                &f.call(&discovery, CALENDAR, &calendar_args(None)).await,
                code,
                "not_sent",
            );
            run.assert_exchanges(usize::from(recorded_target));
            f.upstream.assert_no_requests();
            if recorded_target {
                run.assert_rotation(&SCOPES[..1]).await;
                assert_installed_predecessor_retired(&run).await;
                f.assert_check_error(&discovery, CALENDAR, "denied").await;
            }
            run.close().await;
        }
    }

    async fn expired_legacy_replacement_does_not_move_broker_approval(home: &Path) {
        let run = RenewalFixture::start(home, false).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let mut old = run.store.token(SLOT).await.unwrap().unwrap().token;
        old.refresh_token = None;
        assert!(run.store.refresh_token(run.grant, &old).await.unwrap());
        assert_error(
            &f.call(&discovery, CALENDAR, &calendar_args(None)).await,
            "reauth_required",
            "not_sent",
        );
        let mut replacement = old;
        replacement.access_token = "replacement-fixture-bearer".into();
        replacement.expires_at = phoenix_time::utc_now().timestamp() + 3600;
        assert_ne!(
            run.store.replace_token(&replacement).await.unwrap(),
            run.grant
        );
        assert_error(
            &f.call(&discovery, CALENDAR, &calendar_args(None)).await,
            "approval_required",
            "not_sent",
        );
        f.upstream.assert_no_requests();
        run.assert_exchanges(0);
        run.close().await;
    }

    async fn malformed_returned_scopes_fail_closed(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        run.arm_exchange(TokenExchange {
            status: StatusCode::OK,
            response: json!({"access_token":"rotated", "refresh_token":ROTATED_REFRESH,
                "token_type":"Bearer", "scope": null, "expires_in":3600}),
            hold: None,
        });
        assert_error(
            &f.call(&discovery, CALENDAR, &calendar_args(None)).await,
            "denied",
            "not_sent",
        );
        run.assert_exchanges(1);
        run.assert_rotation(&[]).await;
        assert_installed_predecessor_retired(&run).await;
        f.assert_check_error(&discovery, CALENDAR, "denied").await;
        f.upstream.assert_no_requests();
        run.close().await;
    }

    async fn unusable_returned_bearer_preserves_rotation(home: &Path) {
        for (case, access_token, token_type) in [
            ("empty access token", Some(json!("")), "Bearer"),
            ("invalid access token", Some(json!("has a space")), "Bearer"),
            ("missing access token", None, "Bearer"),
            ("nonstring access token", Some(json!(42)), "Bearer"),
            ("unsupported token type", Some(json!("rotated")), "DPoP"),
        ] {
            let run = RenewalFixture::start(home, true).await;
            let f = &run.fixture;
            let discovery = f.discover_with("initial").await;
            run.expire().await;
            let mut response = json!({
                "refresh_token": ROTATED_REFRESH,
                "token_type": token_type,
                "scope": SCOPES.join(" "),
                "expires_in": 3600,
            });
            if let Some(access_token) = access_token {
                response["access_token"] = access_token;
            }
            run.arm_exchange(TokenExchange {
                status: StatusCode::OK,
                response,
                hold: None,
            });
            let args = calendar_args(None);
            assert_error(
                &f.call(&discovery, CALENDAR, &args).await,
                "denied",
                "not_sent",
            );
            run.assert_exchanges(1);
            let row = run.store.token(SLOT).await.unwrap().unwrap();
            assert_eq!(row.grant_id, run.grant, "{case}");
            assert_eq!(
                row.token.refresh_token.as_deref(),
                Some(ROTATED_REFRESH),
                "{case}"
            );
            assert!(row.is_expired(), "{case} must not extend bearer validity");
            assert!(
                row.token.scopes.is_empty(),
                "{case} must not carry approval scopes"
            );
            assert_installed_predecessor_retired(&run).await;

            assert_error(
                &f.call(&discovery, CALENDAR, &args).await,
                "denied",
                "not_sent",
            );
            run.assert_exchanges(1);
            f.upstream.assert_no_requests();
            run.close().await;
        }
    }

    async fn malformed_success_without_replacement_retires_the_predecessor(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let fixture = &run.fixture;
        let discovery = fixture.discover_with("initial").await;
        run.expire().await;
        run.arm_exchange(TokenExchange {
            status: StatusCode::OK,
            response: json!({"access_token": 42}),
            hold: None,
        });
        for _ in 0..2 {
            assert_error(
                &fixture
                    .call(&discovery, CALENDAR, &calendar_args(None))
                    .await,
                "reauth_required",
                "not_sent",
            );
        }
        let row = run.store.token(SLOT).await.unwrap().unwrap();
        assert_eq!(row.grant_id, run.grant);
        assert!(row.is_expired() && row.token.refresh_token.is_none());
        assert_installed_predecessor_retired(&run).await;
        run.assert_exchanges(1);
        run.close().await;
    }

    async fn disable_after_malformed_exchange_keeps_spent_token_retired_across_restart(
        home: &Path,
    ) {
        let temp = tempfile::tempdir_in(home).unwrap();
        let path = temp.path().join("spent-refresh.sqlite");
        let path = path.to_str().unwrap();
        let db = Database::open_migrated_for_test(path).await.unwrap();
        let run = RenewalFixture::start_with_database(home, true, None, None, None, db).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let (hold, admitted, release) = hold_response();
        run.arm_exchange(TokenExchange {
            status: StatusCode::OK,
            response: json!({"access_token":42}),
            hold: Some(hold),
        });
        let disable = async {
            exchange_started(admitted).await;
            run.manager
                .set_server_enabled(SLOT, false, f.db.disable_mcp_server(SLOT))
                .await
                .unwrap();
            release.send(()).unwrap();
        };
        let args = calendar_args(None);
        let (reply, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), disable);
        assert_error(&reply, "denied", "not_sent");
        run.assert_exchanges(1);
        assert_installed_predecessor_retired(&run).await;
        let RenewalFixture {
            mut fixture,
            manager,
            store,
            grant,
            socket,
        } = run;
        socket.close().await;
        manager.shutdown().await;
        drop(manager);
        drop(store);
        fixture.db.pool().close().await;
        fixture.db = Database::open_migrated_for_test(path).await.unwrap();
        let store = Arc::new(DbOAuthStore::new(fixture.db.clone()));
        let manager = native_manager(home, &store);
        manager
            .set_server_enabled(SLOT, true, fixture.db.enable_mcp_server(SLOT))
            .await
            .unwrap();
        let saved = store.token(SLOT).await.unwrap().unwrap();
        assert_eq!(saved.grant_id, grant);
        assert!(saved.is_expired() && saved.token.refresh_token.is_none());
        let socket = fixture.start_socket_with_service(
            grant,
            SocketPolicy::default(),
            None,
            Some(manager.clone()),
        );
        fixture
            .assert_check_error(&discovery, CALENDAR, "reauth_required")
            .await;
        assert_error(
            &fixture.call(&discovery, CALENDAR, &args).await,
            "reauth_required",
            "not_sent",
        );
        fixture.upstream.assert_no_requests();
        assert_eq!(
            fixture
                .upstream
                .transcript
                .token_forms
                .lock()
                .unwrap()
                .len(),
            1
        );
        socket.close().await;
        manager.shutdown().await;
    }

    async fn refresh_failure_does_not_fall_back(home: &Path) {
        for (status, error, code) in [
            (StatusCode::BAD_REQUEST, "invalid_grant", "reauth_required"),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
                "unavailable",
            ),
        ] {
            let run = RenewalFixture::start(home, true).await;
            let f = &run.fixture;
            let discovery = f.discover_with("initial").await;
            run.expire().await;
            run.arm_exchange(TokenExchange {
                status,
                response: json!({"error":error}),
                hold: None,
            });
            let reply = f.call(&discovery, CALENDAR, &calendar_args(None)).await;
            assert_error(&reply, code, "not_sent");
            run.assert_exchanges(1);
            f.upstream.assert_no_requests();
            if error == "invalid_grant" {
                assert_installed_predecessor_retired(&run).await;
            }
            run.close().await;
        }
    }

    async fn replacement_during_refresh_refuses(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let (hold, seen, release) = hold_response();
        run.respond_to_refresh(&SCOPES.join(" "), Some(hold));
        let args = calendar_args(None);
        let replace = async {
            exchange_started(seen).await;
            let replacement = f.replace("replacement").await;
            release.send(()).unwrap();
            replacement
        };
        let (reply, replacement) = tokio::join!(f.call(&discovery, CALENDAR, &args), replace);
        assert_error(&reply, "approval_required", "not_sent");
        let row = run.store.token(SLOT).await.unwrap().unwrap();
        assert_eq!(row.grant_id, replacement);
        assert_eq!(row.token.access_token, "replacement");
        run.assert_exchanges(1);
        f.upstream.assert_no_requests();
        run.close().await;
    }

    async fn persistence_failure_keeps_the_single_rotation(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        sqlx::query(
            "CREATE TRIGGER fail_fixture_rotation BEFORE UPDATE OF access_token ON mcp_oauth_tokens
             WHEN NEW.access_token = 'rotated' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END",
        )
        .execute(f.db.pool())
        .await
        .unwrap();
        run.respond_to_refresh(&SCOPES.join(" "), None);
        let args = calendar_args(None);
        assert_error(
            &f.call(&discovery, CALENDAR, &args).await,
            "unavailable",
            "not_sent",
        );
        f.upstream.assert_no_requests();
        run.assert_exchanges(1);
        f.assert_check_error(&discovery, CALENDAR, "reauth_required")
            .await;
        sqlx::query("DROP TRIGGER fail_fixture_rotation")
            .execute(f.db.pool())
            .await
            .unwrap();
        assert_data(&f.call(&discovery, CALENDAR, &args).await, &page(1));
        run.assert_exchanges(1);
        run.assert_rotation(&SCOPES).await;
        run.close().await;
    }

    async fn retained_rotation_cannot_overwrite_same_id_predecessor_change(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        sqlx::query("CREATE TRIGGER force_retention BEFORE UPDATE OF access_token ON mcp_oauth_tokens
                     WHEN NEW.access_token = 'rotated' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END")
            .execute(f.db.pool()).await.unwrap();
        run.respond_to_refresh(&SCOPES.join(" "), None);
        let args = calendar_args(None);
        assert_error(
            &f.call(&discovery, CALENDAR, &args).await,
            "unavailable",
            "not_sent",
        );
        sqlx::query("DROP TRIGGER force_retention")
            .execute(f.db.pool())
            .await
            .unwrap();
        let mut newer = run.store.token(SLOT).await.unwrap().unwrap();
        newer.token.refresh_token = Some("fixture-newer-predecessor".into());
        assert!(run
            .store
            .refresh_token(run.grant, &newer.token)
            .await
            .unwrap());
        assert_error(
            &f.call(&discovery, CALENDAR, &args).await,
            "unavailable",
            "not_sent",
        );
        let actual = run.store.token(SLOT).await.unwrap().unwrap();
        assert!(
            actual == newer,
            "a retained refresh must not overwrite a changed predecessor"
        );
        run.assert_exchanges(1);
        f.upstream.assert_no_requests();
        run.close().await;
    }

    async fn registration_change_during_exchange_refuses(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let (hold, seen, release) = hold_response();
        run.respond_to_refresh(&SCOPES.join(" "), Some(hold));
        let change = async {
            exchange_started(seen).await;
            let row = run.store.token(SLOT).await.unwrap().unwrap();
            let issuer = &row.token.refresh_target.as_ref().unwrap().issuer;
            let mut registration = run.store.registration(issuer).await.unwrap().unwrap();
            registration.redirect_uri = Some("https://127.0.0.1/changed".into());
            run.store.upsert_registration(&registration).await.unwrap();
            release.send(()).unwrap();
        };
        let args = calendar_args(None);
        let (reply, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), change);
        assert_error(&reply, "denied", "not_sent");
        run.assert_exchanges(1);
        let unchanged = run.store.token(SLOT).await.unwrap().unwrap();
        assert_eq!(unchanged.grant_id, run.grant);
        assert_eq!(unchanged.token.access_token, "initial");
        assert_error(
            &f.call(&discovery, CALENDAR, &args).await,
            "denied",
            "not_sent",
        );
        run.assert_exchanges(1);
        f.upstream.assert_no_requests();
        run.close().await;
    }

    async fn disable_before_exchange_admission_sends_nothing(home: &Path) {
        let (hook, mut before_renewal) = mpsc::unbounded_channel();
        let run = RenewalFixture::start_with_options(home, true, None, None, Some(hook)).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let predecessor = run.store.token(SLOT).await.unwrap().unwrap();
        run.respond_to_refresh(&SCOPES.join(" "), None);

        let args = calendar_args(None);
        let disable = async {
            let resume = timeout(Duration::from_secs(4), before_renewal.recv())
                .await
                .expect("broker never requested renewal")
                .unwrap();
            run.manager
                .set_server_enabled(SLOT, false, f.db.disable_mcp_server(SLOT))
                .await
                .unwrap();
            resume.send(()).unwrap();
        };
        let (reply, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), disable);

        assert_error(&reply, "denied", "not_sent");
        run.assert_exchanges(0);
        f.upstream.assert_no_requests();
        assert!(run.store.token(SLOT).await.unwrap().unwrap() == predecessor);
        run.close().await;
    }

    async fn disable_cannot_overtake_final_enabled_predecessor_proof(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let predecessor = run.store.token(SLOT).await.unwrap().unwrap();
        let (proved, admit) = run.store.hold_next_broker_predecessor_proof();
        let (hold, sent, release) = hold_response();
        run.respond_to_refresh(&SCOPES.join(" "), Some(hold));
        let disable = async {
            exchange_started(proved).await;
            let write_entered = std::cell::Cell::new(false);
            let disable = run.manager.set_server_enabled(SLOT, false, async {
                write_entered.set(true);
                f.db.disable_mcp_server(SLOT).await
            });
            tokio::pin!(disable);
            assert!(futures::poll!(&mut disable).is_pending());
            assert!(
                !write_entered.get(),
                "disablement write entered while admission owned the availability fence"
            );
            run.assert_exchanges(0);
            admit.send(()).unwrap();
            disable.await.unwrap();
            exchange_started(sent).await;
            release.send(()).unwrap();
        };
        let args = calendar_args(None);
        let (reply, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), disable);
        assert_error(&reply, "denied", "not_sent");
        run.assert_exchanges(1);
        f.upstream.assert_no_requests();
        assert!(run.store.token(SLOT).await.unwrap().unwrap() == predecessor);
        run.close().await;
    }

    async fn disable_during_exchange_does_not_publish(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let (hold, seen, release) = hold_response();
        run.respond_to_refresh(&SCOPES.join(" "), Some(hold));
        let disable = async {
            exchange_started(seen).await;
            run.manager
                .set_server_enabled(SLOT, false, f.db.disable_mcp_server(SLOT))
                .await
                .unwrap();
            release.send(()).unwrap();
        };
        let args = calendar_args(None);
        let (reply, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), disable);
        assert_error(&reply, "denied", "not_sent");
        f.upstream.assert_no_requests();
        run.assert_exchanges(1);
        let row = run.store.token(SLOT).await.unwrap().unwrap();
        assert_eq!(row.token.access_token, "initial");
        run.manager
            .set_server_enabled(SLOT, true, f.db.enable_mcp_server(SLOT))
            .await
            .unwrap();
        assert_data(&f.call(&discovery, CALENDAR, &args).await, &page(1));
        run.assert_exchanges(1);
        run.assert_rotation(&SCOPES).await;
        run.close().await;
    }

    async fn departed_waiter_does_not_abandon_rotation(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let (hold, seen, release) = hold_response();
        run.respond_to_refresh(&SCOPES.join(" "), Some(hold));
        let pin = run.renewal_pin();
        let manager = run.manager.clone();
        let waiter = tokio::spawn(async move {
            manager
                .renew_broker_grant(
                    pin,
                    Instant::now() + Duration::from_secs(10),
                    CancellationToken::new(),
                )
                .await
        });
        exchange_started(seen).await;
        waiter.abort();
        assert!(waiter.await.is_err_and(|error| error.is_cancelled()));
        {
            let join = run.manager.renew_broker_grant(
                run.renewal_pin(),
                Instant::now() + Duration::from_secs(6),
                CancellationToken::new(),
            );
            tokio::pin!(join);
            assert!(futures::poll!(&mut join).is_pending());
            release.send(()).unwrap();
            assert!(join.await.is_ok());
        }
        assert_data(
            &f.call(&discovery, CALENDAR, &calendar_args(None)).await,
            &page(1),
        );
        run.assert_exchanges(1);
        run.assert_rotation(&SCOPES).await;
        run.close().await;
    }

    async fn rotation_during_verification_refuses_stale_bearer(home: &Path) {
        for after_open in [false, true] {
            let (verified, mut verifications) = mpsc::unbounded_channel();
            let run =
                RenewalFixture::start_with_options(home, true, Some(verified), None, None).await;
            let f = &run.fixture;
            let discovery = f.discover_with("initial").await;
            run.expire().await;
            run.respond_to_refresh(&SCOPES.join(" "), None);

            let reply = {
                let args = calendar_args(None);
                let call = f.call(&discovery, CALENDAR, &args);
                tokio::pin!(call);
                let mut skip = usize::from(after_open);
                let resume = loop {
                    let event = phoenix_time::timer::timeout(Duration::from_secs(5), async {
                        verifications.recv().await
                    });
                    let resume = tokio::select! {
                        resume = event => resume.unwrap().unwrap(),
                        reply = &mut call => panic!("read returned before gated verification: {reply}"),
                    };
                    if skip == 0 {
                        break resume;
                    }
                    skip -= 1;
                    resume.send(()).unwrap();
                };
                let mut row = run.store.token(SLOT).await.unwrap().unwrap();
                assert_eq!(row.grant_id, run.grant);
                assert_eq!(row.token.access_token, "rotated");
                row.token.access_token = "replacement".into();
                assert!(run
                    .store
                    .refresh_token(run.grant, &row.token)
                    .await
                    .unwrap());
                drop(verifications);
                resume.send(()).unwrap();
                call.await
            };

            assert_error(&reply, "unavailable", "not_sent");
            if after_open {
                let requests = f.upstream.take_requests();
                assert_eq!(
                    requests
                        .iter()
                        .map(|req| req.rpc["method"].as_str().unwrap_or(req.verb.as_str()))
                        .collect::<Vec<_>>(),
                    [
                        "initialize",
                        "notifications/initialized",
                        "tools/list",
                        "tools/list"
                    ],
                );
                assert!(requests
                    .iter()
                    .all(|req| req.auth.as_deref() == Some("Bearer rotated")));
            } else {
                f.upstream.assert_no_requests();
            }
            run.assert_exchanges(1);
            run.close().await;
        }
    }

    async fn live_binding_change_after_eligibility_refuses_before_dispatch(home: &Path) {
        for change_registration in [false, true] {
            let (hook, mut verifications) = mpsc::unbounded_channel();
            let run = RenewalFixture::start_with_options(home, true, Some(hook), None, None).await;
            let f = &run.fixture;
            let discovery = f.discover_with("initial").await;
            run.expire().await;
            run.respond_to_refresh(&SCOPES.join(" "), None);
            let args = calendar_args(None);
            let change = async {
                let before_open = phoenix_time::timer::timeout(Duration::from_secs(4), async {
                    verifications.recv().await
                })
                .await
                .unwrap()
                .unwrap();
                before_open.send(()).unwrap();
                let before_dispatch = phoenix_time::timer::timeout(Duration::from_secs(4), async {
                    verifications.recv().await
                })
                .await
                .unwrap()
                .unwrap();
                // The final broker DB eligibility read already returned. Change only the binding.
                let saved = run.store.token(SLOT).await.unwrap().unwrap();
                if change_registration {
                    let issuer = &saved.token.refresh_target.as_ref().unwrap().issuer;
                    let mut registration = run.store.registration(issuer).await.unwrap().unwrap();
                    registration.redirect_uri =
                        Some("https://127.0.0.1/changed-at-dispatch".into());
                    run.store.upsert_registration(&registration).await.unwrap();
                } else {
                    let native = home.join("phoenix-ide/config.toml");
                    let original = fs::read_to_string(&native).unwrap();
                    let changed = original.replace(
                        &saved.token.resource,
                        &format!("{}/changed", saved.token.resource),
                    );
                    assert_ne!(original, changed);
                    fs::write(native, changed).unwrap();
                }
                assert!(run.store.token(SLOT).await.unwrap().unwrap() == saved);
                drop(verifications);
                before_dispatch.send(()).unwrap();
            };
            let (reply, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), change);
            assert_error(&reply, "denied", "not_sent");
            let requests = f.upstream.take_requests();
            assert_eq!(
                requests
                    .iter()
                    .map(|req| req.rpc["method"].as_str().unwrap_or(req.verb.as_str()))
                    .collect::<Vec<_>>(),
                [
                    "initialize",
                    "notifications/initialized",
                    "tools/list",
                    "tools/list"
                ]
            );
            run.assert_exchanges(1);
            run.close().await;
        }
    }

    async fn assert_installed_predecessor_retired(run: &RenewalFixture) {
        assert_eq!(run.manager.status().await[0].state, McpConnState::Failed);
        assert!(run.manager.bind_connection(SLOT).await.is_err());
        run.fixture.upstream.assert_no_requests();
    }

    async fn saved_rotation_is_invisible_while_its_acceptance_is_held(home: &Path) {
        for change_registration in [false, true] {
            let run = RenewalFixture::start(home, true).await;
            let f = &run.fixture;
            let discovery = f.discover_with("initial").await;
            run.expire().await;
            let (saved, release) = run.store.hold_next_broker_save();
            run.respond_to_refresh(&SCOPES.join(" "), None);
            let args = calendar_args(None);
            let while_saved = async {
                exchange_started(saved).await;
                run.assert_rotation(&SCOPES).await;
                assert_error(&f.discover().await, "unavailable", "not_sent");
                assert_error(
                    &f.call(&discovery, CALENDAR, &args).await,
                    "unavailable",
                    "not_sent",
                );
                f.assert_check_error(&discovery, CALENDAR, "unavailable")
                    .await;
                f.upstream.assert_no_requests();
                if change_registration {
                    let row = run.store.token(SLOT).await.unwrap().unwrap();
                    let issuer = &row.token.refresh_target.as_ref().unwrap().issuer;
                    let mut registration = run.store.registration(issuer).await.unwrap().unwrap();
                    registration.redirect_uri = Some("https://127.0.0.1/changed-after-save".into());
                    run.store.upsert_registration(&registration).await.unwrap();
                }
                release.send(()).unwrap();
            };
            let (result, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), while_saved);
            run.assert_exchanges(1);
            if change_registration {
                assert_error(&result, "denied", "not_sent");
                assert_installed_predecessor_retired(&run).await;
                assert_error(
                    &f.call(&discovery, CALENDAR, &args).await,
                    "unavailable",
                    "not_sent",
                );
                f.upstream.assert_no_requests();
            } else {
                assert_data(&result, &page(1));
                assert_eligible(&f.check(&discovery, CALENDAR).await);
                f.upstream
                    .assert_session("rotated", Some(json!({"name":CALENDAR,"arguments":args})));
            }
            run.close().await;
        }
    }

    async fn native_edit_during_publication_cannot_authorize_fresh_reads(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        let (published, release) = run.store.hold_next_broker_acceptance();
        run.respond_to_refresh(&SCOPES.join(" "), None);
        let args = calendar_args(None);
        let while_accepting = async {
            exchange_started(published).await;
            assert!(matches!(
                f.db.mcp_broker_grant(SLOT).await.unwrap(),
                phoenix_db::McpBrokerGrantState::Available(_)
            ));
            assert_error(&f.discover().await, "unavailable", "not_sent");
            let native = home.join("phoenix-ide/config.toml");
            let original = fs::read_to_string(&native).unwrap();
            let changed = original.replace(
                &f.upstream.endpoint,
                &format!("{}/changed", f.upstream.endpoint),
            );
            assert_ne!(original, changed);
            fs::write(native, changed).unwrap();
            assert_error(
                &f.call(&discovery, CALENDAR, &args).await,
                "denied",
                "not_sent",
            );
            f.upstream.assert_no_requests();
            release.send(()).unwrap();
        };
        let (reply, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), while_accepting);
        assert_error(&reply, "unavailable", "not_sent");
        assert!(matches!(
            f.db.mcp_broker_grant(SLOT).await.unwrap(),
            phoenix_db::McpBrokerGrantState::Available(saved) if saved.kind == phoenix_db::McpBrokerBearerKind::Renewed
        ));
        assert_installed_predecessor_retired(&run).await;
        assert_error(&f.discover().await, "unavailable", "not_sent");
        run.assert_exchanges(1);
        run.close().await;
    }

    async fn ordinary_same_grant_refresh_after_expiry_read_needs_no_broker_receipt(home: &Path) {
        for target in [true, false] {
            let (hook, mut events) = mpsc::unbounded_channel();
            let run =
                RenewalFixture::start_with_options(home, target, None, None, Some(hook)).await;
            let f = &run.fixture;
            let discovery = f.discover_with("initial").await;
            run.expire().await;
            let args = calendar_args(None);
            let ordinary = async {
                let resume = phoenix_time::timer::timeout(Duration::from_secs(4), async {
                    events.recv().await
                })
                .await
                .unwrap()
                .unwrap();
                let mut row = run.store.token(SLOT).await.unwrap().unwrap();
                row.token.expires_at = phoenix_time::utc_now().timestamp() + 3600;
                row.token.access_token = "rotated".into();
                assert!(run
                    .store
                    .refresh_token(run.grant, &row.token)
                    .await
                    .unwrap());
                resume.send(()).unwrap();
            };
            let (reply, ()) = tokio::join!(f.call(&discovery, CALENDAR, &args), ordinary);
            assert_data(&reply, &page(1));
            f.upstream
                .assert_session("rotated", Some(json!({"name":CALENDAR, "arguments":args})));
            run.assert_exchanges(0);
            run.close().await;
        }
    }

    async fn fresh_broker_reads_cannot_repin_a_changed_registration(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        run.respond_to_refresh(&SCOPES.join(" "), None);
        let args = calendar_args(None);
        assert_data(&f.call(&discovery, CALENDAR, &args).await, &page(1));
        f.upstream.take_requests();
        let row = run.store.token(SLOT).await.unwrap().unwrap();
        let issuer = &row.token.refresh_target.as_ref().unwrap().issuer;
        let mut registration = run.store.registration(issuer).await.unwrap().unwrap();
        registration.redirect_uri = Some("https://127.0.0.1/other-registration".into());
        run.store.upsert_registration(&registration).await.unwrap();
        assert!(run.store.token(SLOT).await.unwrap().unwrap() == row);
        assert_error(&f.discover().await, "denied", "not_sent");
        assert_error(
            &f.call(&discovery, CALENDAR, &args).await,
            "denied",
            "not_sent",
        );
        f.upstream.assert_no_requests();
        run.assert_exchanges(1);
        run.close().await;
    }

    async fn delayed_ordinary_401_cannot_refresh_or_replay_after_rotation(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        let (hold, old_posted, release_old) = hold_response();
        *f.upstream.transcript.late_call_failure.lock().unwrap() =
            Some((hold, StatusCode::UNAUTHORIZED));
        let older = tokio::spawn({
            let manager = run.manager.clone();
            async move { manager.call_tool(SLOT, CALENDAR, calendar_args(None)).await }
        });
        exchange_started(old_posted).await;
        run.expire().await;
        run.respond_to_refresh(&SCOPES.join(" "), None);
        assert_data(
            &f.call(&discovery, CALENDAR, &calendar_args(None)).await,
            &page(1),
        );
        release_old.send(()).unwrap();
        assert!(timeout(Duration::from_secs(5), older)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        run.assert_exchanges(1);
        let calls: Vec<_> = f
            .upstream
            .take_requests()
            .into_iter()
            .filter(|request| request.rpc["method"] == "tools/call")
            .collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].auth.as_deref(), Some("Bearer initial"));
        assert_eq!(calls[1].auth.as_deref(), Some("Bearer rotated"));
        // The ordinary call after reconciliation still uses its own (unchanged) MCP session.
        run.manager
            .call_tool(SLOT, CALENDAR, calendar_args(None))
            .await
            .unwrap();
        let after = f.upstream.take_requests();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].session, calls[0].session);
        assert_eq!(after[0].auth.as_deref(), Some("Bearer rotated"));
        run.assert_exchanges(1);
        run.close().await;
    }

    async fn delayed_ordinary_404_recovers_session_without_replaying(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        let trace = &f.upstream.transcript;
        let (hold, old_posted, release_old) = hold_response();
        *trace.late_call_failure.lock().unwrap() = Some((hold, StatusCode::NOT_FOUND));
        let older = tokio::spawn({
            let manager = run.manager.clone();
            async move { manager.call_tool(SLOT, CALENDAR, calendar_args(None)).await }
        });
        exchange_started(old_posted).await;
        run.expire().await;
        run.respond_to_refresh(&SCOPES.join(" "), None);
        assert_data(
            &f.call(&discovery, CALENDAR, &calendar_args(None)).await,
            &page(1),
        );
        assert!(futures::poll!(Box::pin(trace.reconnected.notified())).is_ready());
        release_old.send(()).unwrap();
        assert!(timeout(Duration::from_secs(5), older)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        phoenix_time::timer::timeout(Duration::from_secs(6), trace.reconnected.notified())
            .await
            .unwrap();
        run.manager.wait_for_servers_settled().await;
        assert_eq!(run.manager.status().await[0].state, McpConnState::Ready);
        let requests = f.upstream.take_requests();
        assert_eq!(
            requests
                .iter()
                .filter(|req| req.rpc["method"] == "tools/call")
                .count(),
            2
        );
        assert!(
            requests
                .iter()
                .filter(|req| req.rpc["method"] == "initialize"
                    && req.auth.as_deref() == Some("Bearer rotated"))
                .count()
                == 2
        );
        run.assert_exchanges(1);
        run.close().await;
    }

    async fn rotated_idle_stream_still_reports_session_reset(home: &Path) {
        let (hold, old_get, release) = hold_response();
        let run = RenewalFixture::start_with_options(home, true, None, Some(hold), None).await;
        let f = &run.fixture;
        exchange_started(old_get).await;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        run.respond_to_refresh(&SCOPES.join(" "), None);
        assert_data(
            &f.call(&discovery, CALENDAR, &calendar_args(None)).await,
            &page(1),
        );
        f.upstream.take_requests();
        let trace = &f.upstream.transcript;
        assert!(futures::poll!(Box::pin(trace.reconnected.notified())).is_ready());
        trace.rotated_idle_reset.store(true, Ordering::SeqCst);
        release.send(()).unwrap();
        phoenix_time::timer::timeout(Duration::from_secs(6), trace.reconnected.notified())
            .await
            .unwrap();
        run.manager.wait_for_servers_settled().await;
        assert_eq!(run.manager.status().await[0].state, McpConnState::Ready);
        let requests = f.upstream.take_requests();
        assert!(requests
            .iter()
            .any(|req| req.verb == Method::GET && req.auth.as_deref() == Some("Bearer rotated")));
        assert!(requests.iter().any(|req| req.rpc["method"] == "initialize"
            && req.auth.as_deref() == Some("Bearer rotated")));
        assert!(!requests.iter().any(|req| req.rpc["method"] == "tools/call"));
        run.assert_exchanges(1);
        run.close().await;
    }

    async fn rejected_call_is_not_replayed(home: &Path) {
        let run = RenewalFixture::start(home, true).await;
        let f = &run.fixture;
        let discovery = f.discover_with("initial").await;
        run.expire().await;
        run.respond_to_refresh(&SCOPES.join(" "), None);
        *f.upstream.transcript.next_call_error.lock().unwrap() = Some(StatusCode::UNAUTHORIZED);
        let args = calendar_args(None);
        let reply = f.call(&discovery, CALENDAR, &args).await;
        assert_error(&reply, "reauth_required", "sent");
        f.upstream
            .assert_session("rotated", Some(json!({"name":CALENDAR, "arguments":args})));
        run.assert_exchanges(1);
        run.close().await;
    }

    async fn restart_restores_accepted_rotation_but_keeps_staged_rotation_private(home: &Path) {
        for leave_staged in [false, true] {
            let temp = tempfile::tempdir_in(home).unwrap();
            let path = temp.path().join("restart.sqlite");
            let path = path.to_str().unwrap();
            let db = Database::open_migrated_for_test(path).await.unwrap();
            let run = RenewalFixture::start_with_database(home, true, None, None, None, db).await;
            let discovery = run.fixture.discover_with("initial").await;
            run.expire().await;
            run.respond_to_refresh(&SCOPES.join(" "), None);
            let args = calendar_args(None);
            assert_data(
                &run.fixture.call(&discovery, CALENDAR, &args).await,
                &page(1),
            );
            run.assert_exchanges(1);

            let RenewalFixture {
                mut fixture,
                manager,
                store,
                grant,
                socket,
            } = run;
            socket.close().await;
            manager.shutdown().await;
            if leave_staged {
                stage_rotation_without_publication(&store).await;
            }
            drop(manager);
            drop(store);
            fixture.db.pool().close().await;
            fixture.db = Database::open_migrated_for_test(path).await.unwrap();
            fixture.upstream.take_requests();
            let store = Arc::new(DbOAuthStore::new(fixture.db.clone()));
            let manager = native_manager(home, &store);
            assert_restored_connection(
                &manager,
                &fixture.upstream,
                if leave_staged {
                    "replacement"
                } else {
                    "rotated"
                },
            )
            .await;
            let socket = fixture.start_socket_with_service(
                grant,
                SocketPolicy::default(),
                None,
                Some(manager.clone()),
            );
            if leave_staged {
                fixture
                    .assert_check_error(&discovery, CALENDAR, "unavailable")
                    .await;
                assert_error(&fixture.discover().await, "unavailable", "not_sent");
                assert_error(
                    &fixture.call(&discovery, CALENDAR, &args).await,
                    "unavailable",
                    "not_sent",
                );
                fixture.upstream.assert_no_requests();
            } else {
                assert_eligible(&fixture.check(&discovery, CALENDAR).await);
                fixture.upstream.assert_no_requests();
                assert_data(&fixture.call(&discovery, CALENDAR, &args).await, &page(1));
                fixture
                    .upstream
                    .assert_session("rotated", Some(json!({"name":CALENDAR, "arguments":args})));
            }
            assert_eq!(
                fixture
                    .upstream
                    .transcript
                    .token_forms
                    .lock()
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(store.token(SLOT).await.unwrap().unwrap().grant_id, grant);
            socket.close().await;
            manager.shutdown().await;
        }
    }

    async fn stage_rotation_without_publication(store: &DbOAuthStore) {
        let previous = store.token(SLOT).await.unwrap().unwrap();
        let target = previous.token.refresh_target.as_ref().unwrap();
        let registration = store.registration(&target.issuer).await.unwrap().unwrap();
        let raw_scopes = store
            .broker_scope_predecessor(SLOT, previous.grant_id)
            .await
            .unwrap()
            .unwrap();
        let mut unpublished = previous.token.clone();
        unpublished.access_token = "replacement".into();
        assert!(store
            .refresh_broker_grant(
                &previous,
                &raw_scopes,
                &registration,
                &unpublished,
                BrokerRotationSettlement::BrokerHandoff
            )
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn unix_broker_renews_only_the_approved_expired_native_grant() {
        const HOME: &str = "PHOENIX_TEST_BROKER_RENEWAL_HOME";
        const COMPLETE: &str = "broker-renewal-fixture-complete";
        let test = concat!(
            module_path!(),
            "::unix_broker_renews_only_the_approved_expired_native_grant"
        );
        let test = test.strip_prefix("phoenix_ide::").unwrap_or(test);
        if let Some(home) = std::env::var_os(HOME) {
            let home = Path::new(&home);
            passive_then_concurrent_reads(home).await;
            expired_discovery_renews_only_the_current_native_endpoint(home).await;
            concurrent_reader_rebinds_an_accepted_rotation_before_the_winning_flight_finishes(home)
                .await;
            rotation_during_verification_refuses_stale_bearer(home).await;
            live_binding_change_after_eligibility_refuses_before_dispatch(home).await;
            saved_rotation_is_invisible_while_its_acceptance_is_held(home).await;
            native_edit_during_publication_cannot_authorize_fresh_reads(home).await;
            fresh_broker_reads_cannot_repin_a_changed_registration(home).await;
            restart_restores_accepted_rotation_but_keeps_staged_rotation_private(home).await;
            ordinary_same_grant_refresh_after_expiry_read_needs_no_broker_receipt(home).await;
            delayed_ordinary_401_cannot_refresh_or_replay_after_rotation(home).await;
            changed_scopes_and_legacy_refuse(home).await;
            expired_legacy_replacement_does_not_move_broker_approval(home).await;
            malformed_returned_scopes_fail_closed(home).await;
            unusable_returned_bearer_preserves_rotation(home).await;
            malformed_success_without_replacement_retires_the_predecessor(home).await;
            disable_after_malformed_exchange_keeps_spent_token_retired_across_restart(home).await;
            refresh_failure_does_not_fall_back(home).await;
            replacement_during_refresh_refuses(home).await;
            registration_change_during_exchange_refuses(home).await;
            disable_before_exchange_admission_sends_nothing(home).await;
            disable_cannot_overtake_final_enabled_predecessor_proof(home).await;
            disable_during_exchange_does_not_publish(home).await;
            persistence_failure_keeps_the_single_rotation(home).await;
            retained_rotation_cannot_overwrite_same_id_predecessor_change(home).await;
            departed_waiter_does_not_abandon_rotation(home).await;
            delayed_ordinary_404_recovers_session_without_replaying(home).await;
            rotated_idle_stream_still_reports_session_reset(home).await;
            rejected_call_is_not_replayed(home).await;
            println!("{COMPLETE}");
            return;
        }

        // Isolate process-global TLS trust and the manager's native and legacy config lookup.
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let mut ca = rcgen::CertificateParams::default();
        ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca.distinguished_name
            .push(rcgen::DnType::CommonName, "Phoenix Synthetic Broker CA");
        ca.key_usages.push(rcgen::KeyUsagePurpose::KeyCertSign);
        let ca =
            rcgen::CertifiedIssuer::self_signed(ca, rcgen::KeyPair::generate().unwrap()).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let leaf = rcgen::CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        fs::write(home.join("root.pem"), ca.pem()).unwrap();
        fs::write(home.join("leaf.der"), leaf.der()).unwrap();
        fs::write(home.join("leaf-key.der"), key.serialize_der()).unwrap();
        fs::create_dir(home.join("roots")).unwrap();
        let output = timeout(
            Duration::from_secs(40),
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture"])
                .env_clear()
                .env(HOME, &home)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &home)
                .env("SSL_CERT_FILE", home.join("root.pem"))
                .env("SSL_CERT_DIR", home.join("roots"))
                .current_dir(&home)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("isolated renewal fixture exceeded its deadline")
        .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.lines().any(|line| line == COMPLETE), "{stdout}");
    }
}
