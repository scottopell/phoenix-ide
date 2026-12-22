use super::super::local::Listener;
use super::{Policy, Service};
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use phoenix_db::{Database, McpOAuthGrantId, McpOAuthTokenWrite};
use phoenix_time::timer::{timeout, Duration, Instant};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs,
    io::Write as _,
    os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, UnixStream},
    process::Command,
    sync::{mpsc, oneshot},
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

#[derive(Default)]
struct Transcript {
    requests: Mutex<Vec<RequestSeen>>,
    connections: AtomicUsize,
    sessions: AtomicUsize,
    late_page: Mutex<Option<LatePage>>,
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
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![generated.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(generated.signing_key.serialize_der())
                .into(),
        )
        .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(tls));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("https://{}{PATH}", listener.local_addr().unwrap());
        let transcript = Arc::new(Transcript::default());
        let trace = Arc::clone(&transcript);
        let router = Router::new()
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
        Some("Bearer rejected") => {
            let host = header("host").unwrap();
            return (
                StatusCode::UNAUTHORIZED,
                [(
                    header::WWW_AUTHENTICATE,
                    format!("Bearer resource_metadata=\"https://{host}/oauth/protected-resource\""),
                )],
            )
                .into_response();
        }
        _ => return StatusCode::UNAUTHORIZED.into_response(),
    }
    if parts.method == Method::DELETE {
        return StatusCode::NO_CONTENT.into_response();
    }
    if parts.method != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let result = |value| json!({"jsonrpc":"2.0", "id":rpc["id"], "result":value});
    match rpc["method"].as_str() {
        Some("initialize") => {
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
        let anchor = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(anchor.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let socket_path = anchor.path().canonicalize().unwrap().join("broker.sock");
        Self {
            anchor,
            socket_path,
            upstream: Upstream::start().await,
            db: Database::open_in_memory().await.unwrap(),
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
        service.fixture_root = Some(self.upstream.root.clone());
        let stop = CancellationToken::new();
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
