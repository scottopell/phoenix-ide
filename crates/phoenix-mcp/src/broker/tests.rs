use super::*;
use serde_json::json;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

const BEARER: &str = "synthetic-broker-bearer";
const PATH: &str = "/approved/mcp?a=1&target=%2Fcalendar";

struct Script {
    status: u16,
    headers: Vec<(&'static str, &'static str)>,
    body: String,
    disconnect: bool,
    omit_length: bool,
    chunk_break: Option<usize>,
    delay: Duration,
}

impl Script {
    fn status(status: u16) -> Self {
        Self {
            status,
            headers: vec![],
            body: String::new(),
            disconnect: false,
            omit_length: false,
            chunk_break: None,
            delay: Duration::ZERO,
        }
    }

    fn body(content_type: &'static str, body: String) -> Self {
        Self {
            headers: vec![("Content-Type", content_type)],
            body,
            ..Self::status(200)
        }
    }

    fn json(id: u64, result: Value) -> Self {
        Self::body("application/json", rpc_result(id, result).to_string())
    }

    fn sse(events: &[Value]) -> Self {
        let mut body = String::new();
        for event in events {
            write!(body, "data: {event}\n\n").unwrap();
        }
        Self::body("text/event-stream", body)
    }

    fn sse_split(first: &Value, second: &Value) -> Self {
        let first = format!("data: {first}\n\n");
        Self {
            chunk_break: Some(first.len()),
            ..Self::body("text/event-stream", format!("{first}data: {second}\n\n"))
        }
    }

    fn init(session: &'static str) -> Self {
        let mut result = Self::json(
            1,
            json!({
                "protocolVersion": STREAMABLE_HTTP_VERSION,
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": { "name": "synthetic", "version": "1" },
            }),
        );
        result.headers.push(("Mcp-Session-Id", session));
        result
    }
}

struct Seen {
    line: String,
    headers: HeaderMap,
    body: Vec<u8>,
}

struct Fixture {
    url: String,
    root: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    posted: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Fixture {
    async fn run(script: impl IntoIterator<Item = Script>) -> Self {
        let generated = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let root = generated.cert.pem();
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
        let url = format!("https://{}{PATH}", listener.local_addr().unwrap());
        let mut script: VecDeque<Script> = script.into_iter().collect();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let posted = Arc::new(Notify::new());
        let posted_clone = Arc::clone(&posted);
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    continue;
                };
                let mut io = BufReader::new(tls);
                let mut line = String::new();
                if io.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let mut headers = HeaderMap::new();
                loop {
                    let mut header = String::new();
                    assert_ne!(io.read_line(&mut header).await.unwrap(), 0);
                    if header == "\r\n" {
                        break;
                    }
                    let (key, value) = header.trim_end().split_once(':').unwrap();
                    headers.append(
                        reqwest::header::HeaderName::from_bytes(key.as_bytes()).unwrap(),
                        HeaderValue::from_str(value.trim()).unwrap(),
                    );
                }
                let len = headers
                    .get("content-length")
                    .map_or(0, |n| n.to_str().unwrap().parse().unwrap());
                let mut body = vec![0; len];
                io.read_exact(&mut body).await.unwrap();
                seen_clone.lock().unwrap().push(Seen {
                    line: line.trim_end().to_owned(),
                    headers,
                    body,
                });
                posted_clone.notify_one();
                let reply = script.pop_front().unwrap_or_else(|| Script::status(500));
                if reply.disconnect {
                    continue;
                }
                let _ = write_reply(&mut io, reply).await;
                let _ = io.shutdown().await;
            }
        });
        Self {
            url,
            root,
            seen,
            posted,
            task,
        }
    }

    async fn open(&self) -> Result<ReadSession, ReadError> {
        ReadSession::open_with_test_root(&self.url, BEARER, self.root.as_bytes()).await
    }

    fn methods(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|request| {
                if request.body.is_empty() {
                    request.line.split(' ').next().unwrap().to_owned()
                } else {
                    let body: Value = serde_json::from_slice(&request.body).unwrap();
                    body["method"].as_str().unwrap().to_owned()
                }
            })
            .collect()
    }
}

async fn write_reply(io: &mut (impl AsyncWrite + Unpin), reply: Script) -> std::io::Result<()> {
    timer::sleep(reply.delay).await;
    let mut head = format!("HTTP/1.1 {} Fixture\r\nConnection: close\r\n", reply.status);
    if reply.chunk_break.is_some() {
        head.push_str("Transfer-Encoding: chunked\r\n");
    } else if !reply.omit_length {
        write!(head, "Content-Length: {}\r\n", reply.body.len()).unwrap();
    }
    for (key, value) in reply.headers {
        write!(head, "{key}: {value}\r\n").unwrap();
    }
    head.push_str("\r\n");
    io.write_all(head.as_bytes()).await?;
    if let Some(at) = reply.chunk_break {
        let (first, second) = reply.body.split_at(at);
        for chunk in [first, second] {
            io.write_all(format!("{:x}\r\n{chunk}\r\n", chunk.len()).as_bytes())
                .await?;
            io.flush().await?;
        }
        io.write_all(b"0\r\n\r\n").await
    } else {
        io.write_all(reply.body.as_bytes()).await
    }
}

fn rpc_result(id: u64, result: Value) -> Value {
    Value::Object(Map::from_iter([
        ("jsonrpc".into(), Value::from("2.0")),
        ("id".into(), Value::from(id)),
        ("result".into(), result),
    ]))
}

fn rpc_error(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,"message":"fixture error"}})
}

fn definition(name: &str) -> Value {
    json!({"name": name, "inputSchema": {"type": "object", "properties": {"limit": {"type": "integer"}}}})
}

fn standard_call(result: Script) -> [Script; 4] {
    [
        Script::init("session-a"),
        Script::status(202),
        Script::json(2, json!({"tools":[definition("calendar")]})),
        result,
    ]
}

#[tokio::test]
async fn tls_posts_share_catalog_session_then_retire_once() {
    let sse_list = Script::body(
        "text/event-stream; charset=utf-8",
        format!(
            ": keepalive\r\n\r\ndata: {}\r\n\r\ndata: {}\r\n\r\n",
            json!({"jsonrpc":"2.0","id":99,"result":{"tools":[]}}),
            json!({"jsonrpc":"2.0","id":3,"result":{"tools":[definition("other")]}}),
        ),
    );
    let sse_call = Script::body(
        "text/event-stream",
        format!(
            "data: {}\n\n",
            json!({
                "jsonrpc":"2.0", "id":4, "result":{"structuredContent":{"events":[],"next_cursor":"page-2"}}
            })
        ),
    );
    let fixture = Fixture::run([
        Script::init("session-a"),
        Script::status(202),
        Script::json(
            2,
            json!({"tools":[definition("calendar")],"nextCursor":"listing-page-2"}),
        ),
        sse_list,
        sse_call,
        Script::status(200),
        Script::init("session-b"),
        Script::status(202),
        Script::json(2, json!({"tools":[definition("other")]})),
        Script::json(
            3,
            json!({"content":[{"type":"text","text":"{\"colors\":[\"red\"]}"}]}),
        ),
    ])
    .await;
    // The regular constructor never trusts the fixture's private root.
    assert!(ReadSession::open(&fixture.url, BEARER).await.is_err());
    let mut session = fixture.open().await.unwrap();
    let tools = session.catalog().await.unwrap();
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["calendar", "other"]
    );
    assert_eq!(tools[0].input_schema, definition("calendar")["inputSchema"]);
    assert_eq!(
        session.call("unlisted", Map::new()).await,
        Err(ReadError::not_sent(ReadErrorKind::StaleCatalog))
    );
    let arguments = Map::from_iter([("limit".to_owned(), json!(25))]);
    let result = session.call("calendar", arguments).await.unwrap();
    assert_eq!(result["next_cursor"], "page-2");
    assert_eq!(
        session.call("calendar", Map::new()).await,
        Err(ReadError::not_sent(ReadErrorKind::StaleCatalog))
    );
    session.close().await;
    let mut second = fixture.open().await.unwrap();
    second.catalog().await.unwrap();
    assert_eq!(
        second.call("other", Map::new()).await.unwrap()["colors"],
        json!(["red"])
    );
    drop(second);
    assert_eq!(
        fixture.methods(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
            "tools/call",
            "DELETE",
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
    assert_catalog_session_headers(&fixture.seen.lock().unwrap());
}

fn assert_catalog_session_headers(seen: &[Seen]) {
    for (i, request) in seen.iter().enumerate() {
        let verb = if i == 5 { "DELETE" } else { "POST" };
        assert_eq!(request.line, format!("{verb} {PATH} HTTP/1.1"));
        assert_eq!(request.headers["authorization"], format!("Bearer {BEARER}"));
        if [0, 6].contains(&i) {
            assert!(!request.headers.contains_key("mcp-session-id"));
            assert!(!request.headers.contains_key("mcp-protocol-version"));
            let request: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(request["params"]["capabilities"], json!({}));
        } else {
            assert_eq!(
                request.headers["mcp-session-id"],
                if i < 6 { "session-a" } else { "session-b" }
            );
            assert_eq!(
                request.headers["mcp-protocol-version"],
                STREAMABLE_HTTP_VERSION
            );
        }
    }
    let page: Value = serde_json::from_slice(&seen[3].body).unwrap();
    assert_eq!(page["params"]["cursor"], "listing-page-2");
    let call: Value = serde_json::from_slice(&seen[4].body).unwrap();
    assert_eq!(
        call["params"],
        json!({"name":"calendar","arguments":{"limit":25}})
    );
}

#[tokio::test]
async fn catalog_duplicates_and_cursor_cycle_never_admit_call() {
    let malformed = Script::body("application/json", r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"calendar","inputSchema":{"type":"object","type":"object"}}]}}"#.to_owned());
    for (pages, kind) in [
        (vec![malformed], ReadErrorKind::InvalidCatalog),
        (
            vec![Script::json(
                2,
                json!({"tools":[definition("calendar"), definition("calendar")]}),
            )],
            ReadErrorKind::InvalidCatalog,
        ),
        (
            vec![
                Script::json(
                    2,
                    json!({"tools":[definition("calendar")],"nextCursor":"cycle"}),
                ),
                Script::json(3, json!({"tools":[],"nextCursor":"cycle"})),
            ],
            ReadErrorKind::InvalidCatalog,
        ),
        (
            vec![Script::json(2, json!({"tools":[{"name":"calendar"}]}))],
            ReadErrorKind::InvalidCatalog,
        ),
    ] {
        let page_count = pages.len();
        let fixture = Fixture::run(
            [Script::init("session-a"), Script::status(202)]
                .into_iter()
                .chain(pages),
        )
        .await;
        let mut session = fixture.open().await.unwrap();
        assert_eq!(
            session.catalog().await.err(),
            Some(ReadError::not_sent(kind))
        );
        assert_eq!(
            session.call("calendar", Map::new()).await,
            Err(ReadError::not_sent(ReadErrorKind::StaleCatalog))
        );
        assert_eq!(fixture.methods().len(), 2 + page_count);
        assert!(!fixture.methods().iter().any(|m| m == "tools/call"));
    }
}

#[tokio::test]
async fn sse_catalog_refuses_incomplete_changed_and_duplicate_replies() {
    let reply = rpc_result(2, json!({"tools":[definition("calendar")]}));
    let changed = json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"});
    for (script, kind) in [
        (
            Script::sse(&[changed.clone(), reply.clone()]),
            ReadErrorKind::StaleCatalog,
        ),
        (
            Script::sse(&[reply.clone(), changed.clone()]),
            ReadErrorKind::StaleCatalog,
        ),
        (
            Script::sse_split(&reply, &changed),
            ReadErrorKind::StaleCatalog,
        ),
        (
            Script::sse_split(&reply, &rpc_error(2)),
            ReadErrorKind::InvalidCatalog,
        ),
        (
            Script::body(
                "text/event-stream",
                format!("data: {reply}\n\ndata: {changed}\n"),
            ),
            ReadErrorKind::Transport,
        ),
        (
            Script::sse(&[reply.clone(), rpc_error(2)]),
            ReadErrorKind::InvalidCatalog,
        ),
        (
            Script::sse(&[rpc_error(2), reply.clone()]),
            ReadErrorKind::InvalidCatalog,
        ),
        (
            Script::body("text/event-stream", format!("data: {reply}")),
            ReadErrorKind::Transport,
        ),
        (
            Script::body("text/event-stream", format!("data: {reply}\n")),
            ReadErrorKind::Transport,
        ),
    ] {
        let fixture = Fixture::run([Script::init("session-a"), Script::status(202), script]).await;
        let mut session = fixture.open().await.unwrap();
        assert_eq!(
            session.catalog().await.err(),
            Some(ReadError::not_sent(kind))
        );
        assert_eq!(
            session.call("calendar", Map::new()).await,
            Err(ReadError::not_sent(ReadErrorKind::StaleCatalog))
        );
        assert_eq!(
            fixture.methods(),
            ["initialize", "notifications/initialized", "tools/list"]
        );
    }
}

#[tokio::test]
async fn sse_call_refuses_incomplete_and_duplicate_replies_with_dispatch_evidence() {
    let reply = rpc_result(3, json!({"structuredContent":{"value":42}}));
    let duplicate = ReadError::sent(ReadErrorKind::InvalidResult);
    let no_reply = ReadError::unknown(ReadErrorKind::Transport);
    for (script, expected) in [
        (Script::sse(&[reply.clone(), rpc_error(3)]), duplicate),
        (Script::sse(&[rpc_error(3), reply.clone()]), duplicate),
        (Script::sse(&[reply.clone(), reply.clone()]), duplicate),
        (Script::sse_split(&reply, &rpc_error(3)), duplicate),
        (
            Script::body(
                "text/event-stream",
                format!("data: {reply}\n\ndata: {reply}\n"),
            ),
            ReadError::sent(ReadErrorKind::Transport),
        ),
        (
            Script::body("text/event-stream", format!("data: {reply}")),
            no_reply,
        ),
        (
            Script::body("text/event-stream", format!("data: {reply}\n")),
            no_reply,
        ),
    ] {
        assert_call_failure(script, expected).await;
    }
}

async fn assert_call_failure(script: Script, expected: ReadError) {
    let fixture = Fixture::run(standard_call(script)).await;
    let mut session = fixture.open().await.unwrap();
    session.catalog().await.unwrap();
    let error = session.call("calendar", Map::new()).await.unwrap_err();
    assert_eq!(error, expected);
    assert!(!format!("{error:?}").contains("private"));
    assert_eq!(
        fixture.methods(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
}

#[tokio::test]
async fn forbidden_attributes_scope_errors_to_each_actual_bearer_challenge() {
    for (challenges, kind) in [
        (
            vec![
                "Bearer error=invalid_token",
                "bEaReR error=insufficient_scope, scope=fixture",
            ],
            ReadErrorKind::AuthRequired,
        ),
        (
            vec![r#"Bearer error = "insufficient_scope", Bearer error=invalid_token"#],
            ReadErrorKind::AuthRequired,
        ),
        (
            vec![
                r#"Bearer error=invalid_token, BEARER realm="one, two", ERROR="insufficient_scope""#,
            ],
            ReadErrorKind::AuthRequired,
        ),
        (
            vec![
                r#"Basic realm="quoted \"comma, Bearer error=insufficient_scope", Bearer error=invalid_token"#,
            ],
            ReadErrorKind::Forbidden,
        ),
        (
            vec![
                r#"Bearer realm="one, error=insufficient_scope", Digest realm=two, error=insufficient_scope"#,
            ],
            ReadErrorKind::Forbidden,
        ),
        (
            vec![
                r#"Bearer realm="fixture", error="insufficient\_scope", Basic realm=two, error=invalid_token"#,
            ],
            ReadErrorKind::AuthRequired,
        ),
        (
            vec![r#"Bearer error="insufficient_scope"not-a-delimiter"#],
            ReadErrorKind::Forbidden,
        ),
    ] {
        let headers = challenges
            .into_iter()
            .map(|value| ("WWW-Authenticate", value))
            .collect();
        assert_call_failure(
            Script {
                headers,
                ..Script::status(403)
            },
            ReadError::sent(kind),
        )
        .await;
    }
}

#[tokio::test]
async fn failures_keep_dispatch_evidence_without_retry_or_diagnostics() {
    for (script, expected) in [
        (Script { headers: vec![("Location", "/other")], ..Script::status(307) }, ReadError::unknown(ReadErrorKind::Transport)),
        (Script { headers: vec![("WWW-Authenticate", "Bearer resource_metadata=\"https://localhost/never-discover\"")], ..Script::status(401) }, ReadError::sent(ReadErrorKind::AuthRequired)),
        (Script::status(403), ReadError::sent(ReadErrorKind::Forbidden)),
        (Script { headers: vec![("WWW-Authenticate", "Basic realm=fixture"), ("WWW-Authenticate", "BEARER error=insufficient_scope, scope=secret-scope")], ..Script::status(403) }, ReadError::sent(ReadErrorKind::AuthRequired)),
        (Script::status(503), ReadError::unknown(ReadErrorKind::Transport)),
        (Script { disconnect: true, ..Script::status(200) }, ReadError::unknown(ReadErrorKind::Transport)),
        (Script::body("application/json", "x".repeat(MAX_FRAME_BYTES + 1)), ReadError::unknown(ReadErrorKind::TooLarge)),
        (Script { omit_length: true, ..Script::body("text/event-stream", ":comment\n".repeat(MAX_FRAME_BYTES / 8)) }, ReadError::unknown(ReadErrorKind::TooLarge)),
        (Script::body("application/json", json!({"jsonrpc":"2.0","id":3,"error":{"code":-32001,"message":"private-provider-diagnostic"}}).to_string()), ReadError::sent(ReadErrorKind::ToolRejected)),
        (Script::json(3, json!({"structuredContent":null,"content":[{"type":"text","text":"{}"}]})), ReadError::sent(ReadErrorKind::InvalidResult)),
        (Script::json(3, json!({"isError":true,"structuredContent":{"private":"payload"}})), ReadError::sent(ReadErrorKind::ToolRejected)),
        (Script::json(3, json!({"content":[{"type":"text","text":"{\"object\":1,\"object\":2}"}]})), ReadError::sent(ReadErrorKind::InvalidResult)),
        (Script::body("text/event-stream", "data: {\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":3}\n\n".to_owned()), ReadError::unknown(ReadErrorKind::Transport)),
    ] {
        assert_call_failure(script, expected).await;
    }
}

#[tokio::test]
async fn catalog_budget_is_total_across_pages() {
    let description = "x".repeat(MAX_CATALOG_BYTES / 3);
    let pages = (2..=4).map(|id| {
        Script::json(
            id,
            json!({"tools":[{
            "name":format!("tool-{id}"), "description": description,
            "inputSchema":{"type":"object"}
        }],"nextCursor":id.to_string()}),
        )
    });
    let fixture = Fixture::run(
        [Script::init("session-a"), Script::status(202)]
            .into_iter()
            .chain(pages),
    )
    .await;
    let mut session = fixture.open().await.unwrap();
    assert_eq!(
        session.catalog().await.err(),
        Some(ReadError::not_sent(ReadErrorKind::TooLarge))
    );
    assert_eq!(
        session.call("tool-2", Map::new()).await,
        Err(ReadError::not_sent(ReadErrorKind::StaleCatalog))
    );
    assert_eq!(
        fixture.methods(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
            "tools/list"
        ]
    );
}

#[tokio::test]
async fn deadline_after_call_reaches_upstream_is_unknown() {
    let fixture = Fixture::run(standard_call(Script {
        delay: Duration::from_mins(1),
        ..Script::json(3, json!({"structuredContent":{}}))
    }))
    .await;
    let mut session = fixture.open().await.unwrap();
    session.catalog().await.unwrap();
    {
        let call = session.call("calendar", Map::new());
        tokio::pin!(call);
        let observed = phoenix_time::timer::timeout(Duration::from_secs(5), async {
            while fixture
                .methods()
                .last()
                .is_none_or(|method| method != "tools/call")
            {
                fixture.posted.notified().await;
            }
        });
        tokio::select! {
            result = observed => result.expect("fixture did not observe tools/call before the event timeout"),
            _ = &mut call => panic!("call completed before the server observed it"),
        }
        timer::pause();
        timer::advance(SESSION_BUDGET).await;
        assert_eq!(
            call.await,
            Err(ReadError::unknown(ReadErrorKind::Transport))
        );
    }
    session.close().await;
    assert_eq!(
        fixture.methods(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
}
