use super::create_router;
use crate::coordinator_extensions::{
    tests::context, ExtensionRoots, ExtensionRuntime, ExtensionSnapshot, PathTrust,
};
use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, Query, State},
    http::{header, HeaderMap, Request, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Form, Json, Router,
};
use phoenix_core::domain::instance_identity::OwnerPassword;
use phoenix_core::domain::mcp_consent::{
    ConsentRequestV1, ConsentSource, EffectiveScopeV1, IssuedScopeEvidence,
};
use phoenix_db::{
    Database, McpBrokerGrantState, McpOAuthGrantId, McpOAuthRefreshTarget, McpOAuthTokenRow,
    McpOAuthTokenWrite,
};
use phoenix_mcp::McpClientManager;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tower::ServiceExt;

const CUTOVER_INTERRUPTED: &str = "ready-reauthorization-cutover-interrupted";

async fn start_fresh(
    app: &Router,
    cookie: &str,
    grant: McpOAuthGrantId,
    permissions: &str,
) -> Response {
    send(
        app,
        browser_request("POST", START)
            .header(header::COOKIE, cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"fresh_permissions": permissions, "fresh_predecessor": grant}).to_string(),
            ))
            .unwrap(),
    )
    .await
}

fn write_phase_marker(marker: &str) {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "\n{marker}").unwrap();
    stdout.flush().unwrap();
}

const SLOT: &str = "ready-reauthorization-fixture";
const START: &str = "/api/mcp/servers/ready-reauthorization-fixture/reauthorize";
const INSPECT: &str = "/api/mcp/status?ember_grant=ready-reauthorization-fixture";
const OWNER: &str = "synthetic-reauthorization-owner";
const CLIENT: &str = "synthetic-reauthorization-client";
const OLD_ACCESS: &str = "synthetic-legacy-bearer";
const RENEWED_ACCESS: &str = "synthetic-renewed-legacy-bearer";
const NEW_ACCESS: &str = "synthetic-replacement-bearer";
const REJECTED_ACCESS: &str = "synthetic-failed-handshake-bearer";
const BROADER_SCOPE: &str = "provider.extra";
const PRIVATE_TOKEN_ERROR: &str = "synthetic provider private error description";
const PROVIDER_QUERY: &str = "tenant=a%2Bb&hint=scope%3Dread&tag=one&tag=two";

type Params = HashMap<String, String>;

#[derive(Clone, Copy)]
enum ChallengeFixture {
    Normal,
    InvalidWhitespace,
    DuplicateScope,
    RepeatedHeader,
}

struct Provider {
    issuer: String,
    endpoint: String,
    scope: String,
    sessions: Mutex<HashMap<(String, String), bool>>,
    deletions: AtomicUsize,
    reuse_old_session: AtomicBool,
    authorization_query: Mutex<String>,
    consents: AtomicUsize,
    incompatible_issuer_reads: AtomicUsize,
    authorization_metadata_reads: AtomicUsize,
    resource_metadata_reads: AtomicUsize,
    advertised_scopes: Mutex<Vec<String>>,
    advertised_resource: Mutex<Option<String>>,
    replacement_scope: Mutex<Option<Value>>,
    challenge_only: AtomicBool,
    challenge_fixture: Mutex<ChallengeFixture>,
    unauthenticated_probes: AtomicUsize,
    exchanges: AtomicUsize,
    refreshes: AtomicUsize,
    reject_old_bearer: AtomicBool,
    posts: AtomicUsize,
    calls: Mutex<Vec<(String, String)>>,
    hold_initialize: AtomicBool,
    candidate_arrived: tokio::sync::Notify,
    release_candidate: tokio::sync::Notify,
    hold_retirement: bool,
    retirement_arrived: tokio::sync::Notify,
    hold_old_call: AtomicBool,
    old_revoked: AtomicBool,
    allow_anonymous: AtomicBool,
    challenge_anonymous_tools: AtomicBool,
    anonymous_tool_challenges: AtomicUsize,
    old_call_arrived: tokio::sync::Notify,
}

async fn synthetic_provider(
    port: u16,
    hold_retirement: bool,
) -> (Arc<Provider>, String, tokio::task::JoinHandle<()>) {
    synthetic_provider_with_scope(
        port,
        hold_retirement,
        format!("fixture.scope,{},read", "x".repeat(128)),
    )
    .await
}

async fn synthetic_provider_with_scope(
    port: u16,
    hold_retirement: bool,
    scope: String,
) -> (Arc<Provider>, String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let provider = Arc::new(Provider {
        issuer: format!("{base}/issuer"),
        endpoint: format!("{base}/mcp"),
        scope,
        authorization_query: Mutex::new(PROVIDER_QUERY.into()),
        consents: AtomicUsize::new(0),
        incompatible_issuer_reads: AtomicUsize::new(0),
        authorization_metadata_reads: AtomicUsize::new(0),
        resource_metadata_reads: AtomicUsize::new(0),
        advertised_scopes: Mutex::new(Vec::new()),
        advertised_resource: Mutex::new(None),
        replacement_scope: Mutex::new(None),
        challenge_only: AtomicBool::new(false),
        challenge_fixture: Mutex::new(ChallengeFixture::Normal),
        unauthenticated_probes: AtomicUsize::new(0),
        sessions: Mutex::default(),
        deletions: AtomicUsize::new(0),
        reuse_old_session: AtomicBool::new(false),
        exchanges: AtomicUsize::new(0),
        refreshes: AtomicUsize::new(0),
        reject_old_bearer: AtomicBool::new(false),
        posts: AtomicUsize::new(0),
        calls: Mutex::default(),
        hold_initialize: AtomicBool::new(false),
        candidate_arrived: tokio::sync::Notify::new(),
        release_candidate: tokio::sync::Notify::new(),
        hold_retirement,
        retirement_arrived: tokio::sync::Notify::new(),
        hold_old_call: AtomicBool::new(false),
        old_revoked: AtomicBool::new(false),
        allow_anonymous: AtomicBool::new(false),
        challenge_anonymous_tools: AtomicBool::new(false),
        anonymous_tool_challenges: AtomicUsize::new(0),
        old_call_arrived: tokio::sync::Notify::new(),
    });
    *provider.advertised_scopes.lock().unwrap() = vec![provider.scope.clone()];
    let app = Router::new()
        .route(
            "/.well-known/oauth-authorization-server/issuer",
            get(authorization_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(|State(provider): State<Arc<Provider>>| async move {
                if provider.challenge_only.load(Ordering::SeqCst) {
                    provider.resource_metadata_reads.fetch_add(1, Ordering::Relaxed);
                    StatusCode::NOT_FOUND.into_response()
                } else {
                    Json(resource_metadata(&provider)).into_response()
                }
            }),
        )
        .route("/refresh-resource", get({
            let metadata = json!({"resource": provider.endpoint, "authorization_servers": [provider.issuer]});
            move |State(provider): State<Arc<Provider>>| {
                provider.resource_metadata_reads.fetch_add(1, Ordering::Relaxed);
                std::future::ready(Json(metadata.clone()))
            }
        }))
        .route("/challenge-resource", get(|State(provider): State<Arc<Provider>>| std::future::ready(Json(resource_metadata(&provider)))))
        .route(
            "/.well-known/oauth-authorization-server/incompatible-issuer",
            get(|state| std::future::ready(incompatible_authorization_metadata(state))),
        )
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .route("/mcp", post(mcp).delete(retire))
        .with_state(Arc::clone(&provider));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (provider, base, task)
}

fn resource_metadata(provider: &Provider) -> Value {
    provider
        .resource_metadata_reads
        .fetch_add(1, Ordering::Relaxed);
    let base = provider.issuer.strip_suffix("/issuer").unwrap();
    json!({
        "resource": provider.advertised_resource.lock().unwrap().as_deref().unwrap_or(&provider.endpoint),
        "authorization_servers": [format!("{base}/incompatible-issuer"), provider.issuer],
        "scopes_supported": *provider.advertised_scopes.lock().unwrap(),
    })
}

async fn authorization_metadata(State(provider): State<Arc<Provider>>) -> Json<Value> {
    provider
        .authorization_metadata_reads
        .fetch_add(1, Ordering::Relaxed);
    let base = provider.issuer.strip_suffix("/issuer").unwrap();
    let query = provider.authorization_query.lock().unwrap();
    Json(json!({
        "issuer": provider.issuer,
        "authorization_endpoint": format!("{base}/authorize?{query}"),
        "token_endpoint": format!("{base}/token"),
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
    }))
}

fn incompatible_authorization_metadata(State(provider): State<Arc<Provider>>) -> Json<Value> {
    provider
        .incompatible_issuer_reads
        .fetch_add(1, Ordering::Relaxed);
    let base = provider.issuer.strip_suffix("/issuer").unwrap();
    Json(json!({
        "issuer": format!("{base}/incompatible-issuer"),
        "authorization_endpoint": format!("{base}/unused-authorize"),
        "token_endpoint": format!("{base}/unused-token"),
        "code_challenge_methods_supported": ["S256"],
    }))
}

async fn authorize(
    State(provider): State<Arc<Provider>>,
    Query(params): Query<Params>,
) -> Redirect {
    assert_eq!(params["client_id"], CLIENT);
    provider.consents.fetch_add(1, Ordering::Relaxed);
    assert_eq!(params["resource"], provider.endpoint);
    assert_eq!(params["code_challenge_method"], "S256");
    assert!(!params["code_challenge"].is_empty());
    let mut callback = reqwest::Url::parse(&params["redirect_uri"]).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("state", &params["state"])
        .append_pair("iss", &provider.issuer);
    if params["scope"] != provider.scope {
        callback
            .query_pairs_mut()
            .append_pair("error", "invalid_scope")
            .append_pair("error_description", PRIVATE_TOKEN_ERROR);
        return Redirect::to(callback.as_str());
    }
    match params["decision"].as_str() {
        "deny" => {
            callback
                .query_pairs_mut()
                .append_pair("error", "access_denied");
        }
        code @ ("token_rejected" | "broaden" | "fresh_broaden" | "bad_handshake"
        | "shared_session" | "replace") => {
            callback.query_pairs_mut().append_pair("code", code);
        }
        _ => panic!("unexpected fixture consent decision"),
    }
    Redirect::to(callback.as_str())
}

async fn token(State(provider): State<Arc<Provider>>, Form(form): Form<Params>) -> Response {
    assert_eq!(form["client_id"], CLIENT);
    if form["grant_type"] == "refresh_token" {
        assert_eq!(form["refresh_token"], "synthetic-legacy-refresh");
        assert_eq!(form["resource"], provider.endpoint);
        assert!(!form.contains_key("scope"));
        provider.refreshes.fetch_add(1, Ordering::Relaxed);
        return Json(
            json!({"access_token": RENEWED_ACCESS, "token_type": "Bearer", "expires_in": 3600}),
        )
        .into_response();
    }
    assert_eq!(form["grant_type"], "authorization_code");
    assert!(!form["code_verifier"].is_empty());
    provider.exchanges.fetch_add(1, Ordering::Relaxed);
    if form["code"] == "token_rejected" {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid_grant", "error_description": PRIVATE_TOKEN_ERROR,
            })),
        )
            .into_response();
    }
    let access = match form["code"].as_str() {
        "broaden" | "fresh_broaden" | "shared_session" | "replace" => NEW_ACCESS,
        "bad_handshake" => REJECTED_ACCESS,
        _ => panic!("unexpected fixture authorization code"),
    };
    let mut reply = json!({
        "access_token": access,
        "refresh_token": "synthetic-replacement-refresh",
        "token_type": "Bearer",
        "expires_in": 3600,
    });
    if form["code"] == "broaden" {
        reply["scope"] = json!(format!("{} {BROADER_SCOPE}", provider.scope));
    }
    if form["code"] == "fresh_broaden" {
        reply["scope"] = json!(format!("{} fixture.unused", provider.scope));
    }
    if let Some(scope) = provider
        .replacement_scope
        .lock()
        .unwrap()
        .as_ref()
        .filter(|_| form["code"] == "replace")
    {
        reply["scope"] = scope.clone();
    }
    Json(reply).into_response()
}

fn resource_challenge(provider: &Provider, metadata_path: &str, scope: Option<&str>) -> Response {
    let base = provider.issuer.strip_suffix("/issuer").unwrap();
    let mut challenge = format!("Bearer resource_metadata=\"{base}{metadata_path}\"");
    if let Some(scope) = scope {
        use std::fmt::Write as _;
        write!(challenge, ", scope=\"{scope}\"").unwrap();
    }
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge)],
    )
        .into_response()
}

fn initialize_resource_challenge(provider: &Provider) -> Response {
    let fixture = *provider.challenge_fixture.lock().unwrap();
    let scope = match fixture {
        ChallengeFixture::InvalidWhitespace => format!("{}\tfixture.unused", provider.scope),
        ChallengeFixture::Normal
        | ChallengeFixture::DuplicateScope
        | ChallengeFixture::RepeatedHeader => provider.scope.clone(),
    };
    let mut response = resource_challenge(provider, "/challenge-resource", Some(&scope));
    if matches!(fixture, ChallengeFixture::DuplicateScope) {
        let first = response.headers()[header::WWW_AUTHENTICATE]
            .to_str()
            .unwrap();
        let repeated = format!("{first}, Scope=\"{scope}\"");
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, repeated.parse().unwrap());
    } else if matches!(fixture, ChallengeFixture::RepeatedHeader) {
        let second = format!("Bearer scope=\"{scope}\"");
        response
            .headers_mut()
            .append(header::WWW_AUTHENTICATE, second.parse().unwrap());
    }
    response
}

async fn mcp(
    State(provider): State<Arc<Provider>>,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> Response {
    if !headers.contains_key(header::AUTHORIZATION) && message["method"] == "initialize" {
        provider
            .unauthenticated_probes
            .fetch_add(1, Ordering::Relaxed);
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let bearer = match bearer {
        Some(bearer @ (OLD_ACCESS | RENEWED_ACCESS | NEW_ACCESS)) => bearer,
        None if provider.allow_anonymous.load(Ordering::SeqCst) => "anonymous",
        Some(REJECTED_ACCESS) => {
            assert_eq!(message["method"], "initialize");
            return StatusCode::FORBIDDEN.into_response();
        }
        _ => {
            assert!(headers.get(header::AUTHORIZATION).is_none());
            assert!(headers.get("mcp-session-id").is_none());
            assert_eq!(message["method"], "initialize");
            return initialize_resource_challenge(&provider);
        }
    };
    if bearer != "anonymous" {
        provider.posts.fetch_add(1, Ordering::Relaxed);
    } else if message["method"] == "tools/call"
        && provider.challenge_anonymous_tools.load(Ordering::SeqCst)
    {
        provider
            .anonymous_tool_challenges
            .fetch_add(1, Ordering::Relaxed);
        return resource_challenge(&provider, "/challenge-resource", Some(BROADER_SCOPE));
    }
    if bearer == OLD_ACCESS && provider.reject_old_bearer.load(Ordering::SeqCst) {
        return resource_challenge(&provider, "/refresh-resource", None);
    }
    if matches!(bearer, OLD_ACCESS | RENEWED_ACCESS) && provider.old_revoked.load(Ordering::SeqCst)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if bearer == NEW_ACCESS
        && message["method"] == "initialize"
        && provider.hold_initialize.swap(false, Ordering::SeqCst)
    {
        provider.candidate_arrived.notify_one();
        provider.release_candidate.notified().await;
    }
    if message["method"] == "tools/call" {
        let session = headers["mcp-session-id"].to_str().unwrap();
        provider
            .calls
            .lock()
            .unwrap()
            .push((bearer.into(), session.into()));
        if bearer == OLD_ACCESS && provider.hold_old_call.swap(false, Ordering::SeqCst) {
            provider.old_call_arrived.notify_one();
            std::future::pending::<()>().await;
        }
    }
    reply_for_session(&provider, &headers, &message, bearer)
}

fn reply_for_session(
    provider: &Provider,
    headers: &HeaderMap,
    message: &Value,
    bearer: &str,
) -> Response {
    let reply =
        |result: Value| Json(json!({"jsonrpc": "2.0", "id": message["id"], "result": result}));
    let mut sessions = provider.sessions.lock().unwrap();
    if message["method"] == "initialize" {
        let id = if bearer == NEW_ACCESS && provider.reuse_old_session.swap(false, Ordering::SeqCst)
        {
            provider.calls.lock().unwrap().last().unwrap().1.clone()
        } else {
            format!("fixture-session-{}", sessions.len() + 1)
        };
        sessions.insert((id.clone(), bearer.to_owned()), false);
        return (
            [("mcp-session-id", id)],
            reply(json!({
                "protocolVersion": "2025-03-26", "capabilities": {},
            })),
        )
            .into_response();
    }
    let session = headers["mcp-session-id"].to_str().unwrap();
    let initialized = sessions
        .get_mut(&(session.to_owned(), bearer.to_owned()))
        .expect("synthetic session must have been initialized with this bearer");
    if message["method"] == "notifications/initialized" {
        assert!(!*initialized);
        *initialized = true;
        return StatusCode::ACCEPTED.into_response();
    }
    assert!(*initialized);
    match message["method"].as_str() {
        Some("tools/list") => reply(json!({"tools": [
            {"name": "example_read", "inputSchema": {"type": "object"}},
            {"name": "example_write", "inputSchema": {"type": "object"}},
        ]}))
        .into_response(),
        Some("tools/call") => {
            assert_eq!(message["params"]["name"], "example_read");
            reply(json!({"content": [{"type": "text", "text": "fixture-result"}]})).into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn retire(State(provider): State<Arc<Provider>>, headers: HeaderMap) -> StatusCode {
    provider.deletions.fetch_add(1, Ordering::Relaxed);
    if provider.hold_retirement && headers[header::AUTHORIZATION] == format!("Bearer {OLD_ACCESS}")
    {
        provider.retirement_arrived.notify_one();
        std::future::pending::<()>().await;
    }
    StatusCode::NO_CONTENT
}

async fn send(app: &Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.unwrap()
}

fn browser_request(method: &str, path: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header("sec-fetch-site", "same-origin")
        .extension(ConnectInfo(
            "127.0.0.1:32001".parse::<SocketAddr>().unwrap(),
        ))
}

async fn owner_session(app: &Router) -> String {
    let login = send(
        app,
        browser_request("POST", "/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"password": OWNER}).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(login.status(), StatusCode::OK);
    login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .into()
}

async fn settings(app: &Router, cookie: &str, method: &str, path: &str) -> Response {
    send(
        app,
        browser_request(method, path)
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

async fn json_body(response: Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
}

#[derive(Debug)]
enum ReadyState<'a> {
    Eligible,
    ConsentPending(&'a str),
    Reauthorized(McpOAuthGrantId),
}

async fn expect_ready(app: &Router, cookie: &str, expected: ReadyState<'_>) {
    let status = json_body(settings(app, cookie, "GET", "/api/mcp/status").await).await;
    let row = status
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == SLOT)
        .unwrap();
    assert_eq!(row["enabled"], true);
    assert_eq!(row["state"], "ready");
    assert_eq!(
        row["can_reauthorize"].as_bool().unwrap_or(false),
        matches!(expected, ReadyState::Eligible | ReadyState::Reauthorized(_)),
        "{expected:?}"
    );
    let attempt_id = match expected {
        ReadyState::ConsentPending(attempt_id) => Some(attempt_id),
        ReadyState::Eligible | ReadyState::Reauthorized(_) => None,
    };
    let predecessor = match expected {
        ReadyState::Reauthorized(id) => json!(id),
        _ => Value::Null,
    };
    assert_eq!(row["replacement_predecessor"], predecessor);
    assert_eq!(
        row["ready_reauthorization_status"],
        if attempt_id.is_some() {
            "pending"
        } else {
            "no_pending_attempt"
        }
    );
    assert_eq!(row["ready_reauthorization_attempt_id"].as_str(), attempt_id);
    assert!(row["pending_oauth_url"].is_null());
    assert_eq!(row["tool_count"], 2);
}

async fn ordinary_call(
    provider: &Provider,
    manager: &Arc<McpClientManager>,
    bearer: &str,
) -> String {
    let before = provider.calls.lock().unwrap().len();
    assert_eq!(
        manager
            .call_tool(SLOT, "example_read", json!({}))
            .await
            .unwrap(),
        "fixture-result"
    );
    let calls = provider.calls.lock().unwrap();
    assert_eq!(calls.len(), before + 1);
    assert_eq!(calls[before].0, bearer);
    calls[before].1.clone()
}

fn ready_return_path(slot: &str, attempt: &str) -> String {
    format!("/api/mcp/servers/{slot}/reauthorize/result?attempt_id={attempt}")
}

async fn expect_ready_return(app: &Router, cookie: &str, slot: &str, attempt: &str, status: &str) {
    let path = ready_return_path(slot, attempt);
    let response = send(
        app,
        Request::get(path)
            .header(header::COOKIE, cookie)
            .header("sec-fetch-site", "same-origin")
            .extension(ConnectInfo(
                "192.0.2.23:32001".parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(&body[..], format!(r#"{{"status":"{status}"}}"#).as_bytes());
}

async fn check_ready_return_ingress(app: &Router, cookie: &str, passwordless: &Router) {
    let id = uuid::Uuid::new_v4().to_string();
    let path = ready_return_path(SLOT, &id);
    for (router, proof, site, expected) in [
        (app, "", "same-origin", StatusCode::UNAUTHORIZED),
        (app, cookie, "cross-site", StatusCode::FORBIDDEN),
        (passwordless, "", "cross-site", StatusCode::FORBIDDEN),
    ] {
        let response = send(
            router,
            Request::get(&path)
                .header(header::COOKIE, proof)
                .header("sec-fetch-site", site)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    let response = settings(
        app,
        cookie,
        "GET",
        &ready_return_path(SLOT, "not-an-attempt"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(to_bytes(response.into_body(), 4096)
        .await
        .unwrap()
        .is_empty());
    expect_ready_return(passwordless, "", SLOT, &id, "unverified").await;
}

async fn run_callback(app: &Router, path: &str) -> Response {
    send(
        app,
        browser_request("GET", path).body(Body::empty()).unwrap(),
    )
    .await
}

fn write_slot(home: &Path, endpoint: &str, explicit_oauth: bool) {
    let native = home.join("phoenix-ide/config.toml");
    std::fs::create_dir_all(native.parent().unwrap()).unwrap();
    let oauth = if explicit_oauth { "oauth = true\n" } else { "" };
    std::fs::write(native, format!("version = 1\n[mcp_servers.{SLOT}]\ntype = 'http'\nurl = '{endpoint}'\ntimeoutSeconds = 20\n{oauth}")).unwrap();
}

fn configure_trusted_slot(home: &Path, manager: &McpClientManager, endpoint: &str) {
    let native = home.join("phoenix-ide/config.toml");
    write_slot(home, endpoint, true);
    let trust = PathTrust::anchored(home, vec![home.metadata().unwrap().uid()]);
    manager.set_native_oauth_config_reader(Arc::new(move || {
        let dir = trust.resolve_dir(native.parent()?).ok()?;
        let contents = trust.read_file(&dir, "config.toml", 1024 * 1024).ok()?;
        McpClientManager::parse_native_mcp_config(&contents, &native).ok()
    }));
}

async fn saved_grant(db: &Database) -> McpOAuthTokenRow {
    db.get_mcp_oauth_token(SLOT).await.unwrap().unwrap()
}

async fn assert_broker_grant(db: &Database, expected: McpOAuthGrantId, scope: &str) {
    let McpBrokerGrantState::Available(metadata) =
        db.mcp_broker_grant_metadata(SLOT).await.unwrap()
    else {
        panic!("expected broker grant metadata");
    };
    assert_eq!(metadata.grant_id, expected);
    assert_eq!(metadata.scopes.into_vec(), [scope]);
}

async fn exercise_named_pins(
    home: &Path,
    db: &Database,
    manager: &Arc<McpClientManager>,
    provider: &Provider,
    legacy: McpOAuthGrantId,
    replacement: McpOAuthGrantId,
) {
    let name = "reauthorization-helper";
    let id = db
        .provision_named_coordinator(
            name,
            "fixture-model",
            crate::llm_language::LlmLanguage::default(),
            "fixture-plan",
        )
        .await
        .unwrap();
    let named = format!(
        "version = 1\n[coordinators.{name}]\nenabled = true\ninstructions = 'Fixture helper.'\n"
    );
    let user = home.join("phoenix-ide");
    let policy = user.join("coordinator-extensions.toml");
    let roots = ExtensionRoots {
        system: None,
        user: Some(user),
    };
    let trust = PathTrust::anchored(home, vec![home.metadata().unwrap().uid()]);
    for grant in [legacy, replacement] {
        std::fs::write(
            &policy,
            format!(
                "version = 1\n[extensions.{:?}.named_native_http_oauth.{SLOT}]\nendpoint = {:?}\n\
             grant_id = {:?}\ntools = ['example_read']\n",
                id.as_str(),
                provider.endpoint,
                grant.to_string(),
            ),
        )
        .unwrap();
        let runtime = ExtensionRuntime::for_provisioned_coordinators(
            db,
            ExtensionSnapshot::load(&roots, &trust),
            crate::named_coordinators::NamedCoordinators::parse(&named).unwrap(),
        )
        .await
        .unwrap()
        .with_native_manager(manager.clone());
        let pinned = runtime.bind(&id).unwrap();
        let before = provider.posts.load(Ordering::Relaxed);
        let definitions = pinned.definitions(&HashSet::new()).await;
        if grant == legacy {
            assert!(
                definitions.is_empty(),
                "old named pin must not attach to the new grant"
            );
            assert_eq!(provider.posts.load(Ordering::Relaxed), before);
        } else {
            let [advertised] = definitions.as_slice() else {
                panic!("expected one explicitly repinned tool");
            };
            let tool = pinned
                .resolve(&advertised.name, Some(&advertised.input_schema))
                .await
                .unwrap();
            assert!(tool.run(json!({}), context()).await.is_success());
        }
    }
}

enum ReadyJourney {
    Normal,
    Interrupted,
    UncertainSave,
}

#[allow(clippy::too_many_lines)]
async fn journey(home: &Path, mode: ReadyJourney) {
    let interrupt = matches!(mode, ReadyJourney::Interrupted);
    let normal = matches!(mode, ReadyJourney::Normal);
    let (provider, base, server) = synthetic_provider(0, interrupt).await;
    let db_path = home.join("fixture.db");
    let db = Database::open_migrated_for_test(db_path.to_str().unwrap())
        .await
        .unwrap();
    let mut state = crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db(db);
    std::fs::write(
        home.join("port"),
        reqwest::Url::parse(&base)
            .unwrap()
            .port()
            .unwrap()
            .to_string(),
    )
    .unwrap();
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let manager = state.mcp_manager.clone();
    let db = state.db.clone();
    configure_trusted_slot(home, &manager, &provider.endpoint);
    let store = Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(db.clone()));
    manager.set_oauth_store(store.clone());
    manager.set_oauth_redirect_base(base.clone());
    db.upsert_mcp_oauth_registration(&phoenix_db::McpOAuthRegistrationRow {
        auth_server: provider.issuer.clone(),
        client_id: CLIENT.into(),
        client_secret: None,
        token_endpoint_auth_method: "none".into(),
        redirect_uri: None,
    })
    .await
    .unwrap();
    let incompatible_registration = phoenix_db::McpOAuthRegistrationRow {
        auth_server: format!("{base}/incompatible-issuer"),
        client_id: CLIENT.into(),
        client_secret: None,
        token_endpoint_auth_method: "none".into(),
        redirect_uri: Some(format!("{base}/incompatible-callback")),
    };
    db.upsert_mcp_oauth_registration(&incompatible_registration)
        .await
        .unwrap();
    let legacy = db
        .replace_mcp_oauth_token(&McpOAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            server_name: SLOT.into(),
            refresh_target: None,
            loopback_registration_id: None,
            gmail_desktop_binding: None,
            resource_uri: provider.endpoint.clone(),
            scopes: provider.scope.clone(),
            access_token: OLD_ACCESS.into(),
            refresh_token: Some("synthetic-legacy-refresh".into()),
            expires_at: i64::MAX,
        })
        .await
        .unwrap();
    let app = create_router(state.clone());
    let cookie = owner_session(&app).await;
    state.password = None;
    let passwordless = create_router(state);
    check_ready_return_ingress(&app, &cookie, &passwordless).await;
    if !normal {
        json_body(settings(&app, &cookie, "POST", "/api/mcp/reload").await).await;
        manager.wait_for_servers_settled().await;
    } else {
        // A historical row has no exchange provenance; a new ordinary callback would populate it.
        write_slot(home, &provider.endpoint, false);
        json_body(settings(&app, &cookie, "POST", "/api/mcp/reload").await).await;
        manager.wait_for_servers_settled().await;
        let status = json_body(settings(&app, &cookie, "GET", INSPECT).await).await;
        assert_eq!(
            status,
            json!({"status":"not_eligible", "reason":"native_oauth_grant_unavailable"})
        );
        assert!(manager
            .bind_native_oauth(SLOT, &provider.endpoint, legacy)
            .await
            .is_none());
        assert_eq!(
            settings(&app, &cookie, "POST", START).await.status(),
            StatusCode::CONFLICT
        );
        assert_broker_grant(&db, legacy, &provider.scope).await;
        ordinary_call(&provider, &manager, OLD_ACCESS).await;

        write_slot(home, &provider.endpoint, true);
        provider.reject_old_bearer.store(true, Ordering::SeqCst);
        json_body(settings(&app, &cookie, "POST", "/api/mcp/reload").await).await;
        manager.wait_for_servers_settled().await;
        assert_eq!(provider.refreshes.load(Ordering::Relaxed), 1);
        assert_eq!(provider.consents.load(Ordering::Relaxed), 0);
    }
    let predecessor_bearer = if !normal { OLD_ACCESS } else { RENEWED_ACCESS };
    let old_row = saved_grant(&db).await;
    assert!(old_row.token.access_token == predecessor_bearer);
    assert_eq!(old_row.grant_id, legacy);
    assert!(old_row.token.refresh_target.is_none());
    assert_eq!(old_row.token.scopes, provider.scope);
    assert!(manager
        .bind_native_oauth(SLOT, &provider.endpoint, legacy)
        .await
        .is_none());
    expect_ready(&app, &cookie, ReadyState::Eligible).await;
    assert_eq!(
        json_body(settings(&app, &cookie, "GET", INSPECT).await).await,
        json!({"status": "not_eligible", "reason": "native_oauth_reauthorization_required"})
    );
    assert_broker_grant(&db, legacy, &provider.scope).await;
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), 0);
    let old_session = ordinary_call(&provider, &manager, predecessor_bearer).await;

    let unauthenticated = browser_request("POST", START).body(Body::empty()).unwrap();
    assert_eq!(
        send(&app, unauthenticated).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let cross_site = Request::post(START)
        .header(header::COOKIE, &cookie)
        .header("sec-fetch-site", "cross-site")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, cross_site).await.status(), StatusCode::FORBIDDEN);
    expect_ready(&app, &cookie, ReadyState::Eligible).await;

    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let callback_for = |decision: &'static str| {
        let browser = &browser;
        let app = &app;
        let cookie = &cookie;
        let base = &base;
        async move {
            let retry = json_body(settings(app, cookie, "POST", START).await).await;
            let mut url =
                reqwest::Url::parse(retry["authorization_url"].as_str().unwrap()).unwrap();
            url.query_pairs_mut().append_pair("decision", decision);
            let response = browser.get(url).send().await.unwrap();
            let callback = response.headers()[header::LOCATION]
                .to_str()
                .unwrap()
                .strip_prefix(base)
                .unwrap()
                .to_string();
            (callback, retry["attempt_id"].as_str().unwrap().to_owned())
        }
    };
    if normal {
        let (earlier_denial, prior_id) = callback_for("deny").await;
        expect_ready_return(&app, &cookie, SLOT, &prior_id, "unverified").await;
        assert_eq!(
            run_callback(&app, &earlier_denial).await.status(),
            StatusCode::BAD_REQUEST
        );
        expect_ready_return(&app, &cookie, SLOT, &prior_id, "failed").await;
        for (error, expected_message) in [
            ("access_denied", "Check that you used the intended account"),
            (
                "invalid_scope",
                "The provider rejected the requested permissions",
            ),
            ("unauthorized_client", "check its OAuth client registration"),
            ("invalid_request", "check the app’s sign-in settings"),
            (
                "consent_required",
                "requires sign-in or consent in its browser tab",
            ),
            ("temporarily_unavailable", "Check the provider’s status"),
            (
                "<synthetic-private-error>",
                "The authorization server denied sign-in or reported an error",
            ),
        ] {
            let (callback, attempt) = callback_for("deny").await;
            if error == "access_denied" {
                assert_eq!(
                    run_callback(&app, &earlier_denial).await.status(),
                    StatusCode::BAD_REQUEST
                );
                expect_ready_return(&app, &cookie, SLOT, &prior_id, "failed").await;
                expect_ready_return(&app, &cookie, SLOT, &attempt, "unverified").await;
            }
            let mut url = reqwest::Url::parse(&format!("{base}{callback}")).unwrap();
            let nonce = url
                .query_pairs()
                .find(|(key, _)| key == "state")
                .unwrap()
                .1
                .into_owned();
            url.query_pairs_mut()
                .clear()
                .append_pair("state", &nonce)
                .append_pair("iss", &provider.issuer)
                .append_pair("error", error)
                .append_pair("error_description", PRIVATE_TOKEN_ERROR)
                .append_pair(
                    "error_uri",
                    "https://provider.example.invalid/private-diagnostic",
                );
            let path = url.as_str().strip_prefix(&base).unwrap();
            if error == "invalid_scope" {
                let bad = path.replace(&nonce, "unmatched-fixture-nonce");
                let response = run_callback(&app, &bad).await;
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
                let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
                assert!(String::from_utf8_lossy(&body).contains("state mismatch"));
                assert!(!String::from_utf8_lossy(&body).contains(expected_message));
                assert!(
                    !json_body(settings(&app, &cookie, "GET", "/api/mcp/status").await).await[0]
                        ["ready_reauthorization_attempt_id"]
                        .is_null()
                );
            }
            let response = run_callback(&app, path).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
            let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            let body = std::str::from_utf8(&bytes).unwrap();
            assert!(body.contains(expected_message), "{body}");
            assert!(!body.contains(PRIVATE_TOKEN_ERROR));
            assert!(!body.contains("private-diagnostic"));
            assert!(!body.contains("synthetic-private-error"));
            assert!(!body.contains(&nonce));
            expect_ready_return(&app, &cookie, SLOT, &attempt, "failed").await;
            assert_eq!(provider.exchanges.load(Ordering::Relaxed), 0);
            assert!(saved_grant(&db).await == old_row);
            expect_ready(&app, &cookie, ReadyState::Eligible).await;
        }
        provider.consents.store(0, Ordering::Relaxed);
    }
    if matches!(mode, ReadyJourney::UncertainSave) {
        let (callback, attempt) = callback_for("replace").await;
        check_uncertain_save(&app, &cookie, &store, &db, legacy, &callback, &attempt).await;
        manager.shutdown().await;
        server.abort();
        return;
    }
    if interrupt {
        provider.hold_old_call.store(true, Ordering::SeqCst);
        let caller = Arc::clone(&manager);
        let _inflight =
            tokio::spawn(async move { caller.call_tool(SLOT, "example_read", json!({})).await });
        provider.old_call_arrived.notified().await;
        let (callback, attempt) = callback_for("replace").await;
        let callback_app = app.clone();
        let _owner = tokio::spawn(async move { run_callback(&callback_app, &callback).await });
        provider.retirement_arrived.notified().await;
        let saved = saved_grant(&db).await;
        assert_ne!(saved.grant_id, legacy);
        expect_ready_return(&app, &cookie, SLOT, &attempt, "unverified").await;
        assert!(saved.token.refresh_target.is_some());
        assert_eq!(
            provider.calls.lock().unwrap().len(),
            2,
            "one completed and one interrupted operation, with no replay before process stops"
        );
        write_phase_marker(CUTOVER_INTERRUPTED);
        std::process::exit(0);
    }

    for scope_param in [
        "scope=provider.extra",
        "scope",
        "%73cope=",
        "sc%6Fpe=provider.extra",
        "SC%4FPE=provider.extra",
    ] {
        *provider.authorization_query.lock().unwrap() = format!("{PROVIDER_QUERY}&{scope_param}");
        let posts = provider.posts.load(Ordering::Relaxed);
        let response = settings(&app, &cookie, "POST", START).await;
        assert_eq!(response.status(), StatusCode::CONFLICT, "{scope_param}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert!(!response.headers().contains_key(header::LOCATION));
        let body: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(body, json!({"error": "provider_scope_conflict"}));
        assert_eq!(provider.consents.load(Ordering::Relaxed), 0);
        assert_eq!(provider.exchanges.load(Ordering::Relaxed), 0);
        assert_eq!(provider.posts.load(Ordering::Relaxed), posts);
        expect_ready(&app, &cookie, ReadyState::Eligible).await;
        assert!(saved_grant(&db).await == old_row);
        assert_eq!(
            ordinary_call(&provider, &manager, predecessor_bearer).await,
            old_session
        );
    }
    *provider.authorization_query.lock().unwrap() = PROVIDER_QUERY.into();

    // Challenge permissions outrank metadata during first-login selection.
    *provider.advertised_scopes.lock().unwrap() = vec![BROADER_SCOPE.to_owned()];
    provider.challenge_only.store(true, Ordering::SeqCst);
    let probes = provider.unauthenticated_probes.load(Ordering::Relaxed);
    let (callback, canceled_id) = callback_for("replace").await;
    assert_eq!(
        provider.unauthenticated_probes.load(Ordering::Relaxed),
        probes + 1
    );
    provider.hold_initialize.store(true, Ordering::SeqCst);
    let inflight = {
        let (app, callback) = (app.clone(), callback.clone());
        tokio::spawn(async move { run_callback(&app, &callback).await })
    };
    provider.candidate_arrived.notified().await;
    assert_eq!(
        run_callback(&app, &callback).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), 1);
    assert_eq!(
        ordinary_call(&provider, &manager, predecessor_bearer).await,
        old_session
    );
    for action in ["disable", "enable"] {
        assert_eq!(
            settings(
                &app,
                &cookie,
                "POST",
                &format!("/api/mcp/servers/{SLOT}/{action}")
            )
            .await
            .status(),
            StatusCode::OK
        );
    }
    provider.release_candidate.notify_one();
    let rejected_callback = inflight.await.unwrap();
    assert_eq!(rejected_callback.status(), StatusCode::BAD_REQUEST);
    expect_ready_return(&app, &cookie, SLOT, &canceled_id, "canceled").await;
    assert_eq!(
        rejected_callback.headers()[header::CACHE_CONTROL],
        "no-store"
    );
    let body = to_bytes(rejected_callback.into_body(), 64 * 1024)
        .await
        .unwrap();
    assert!(!std::str::from_utf8(&body)
        .unwrap()
        .contains("/api/mcp/oauth/receipt/"));
    assert!(saved_grant(&db).await == old_row);
    assert_eq!(
        ordinary_call(&provider, &manager, predecessor_bearer).await,
        old_session
    );

    let mut saved_attempt = None;
    for (decision, exchanges, status) in [
        ("deny", 1, StatusCode::BAD_REQUEST),
        ("token_rejected", 2, StatusCode::BAD_REQUEST),
        ("broaden", 3, StatusCode::BAD_REQUEST),
        ("bad_handshake", 4, StatusCode::BAD_REQUEST),
        ("shared_session", 5, StatusCode::BAD_REQUEST),
        ("replace", 6, StatusCode::OK),
    ] {
        let response = settings(&app, &cookie, "POST", START).await;
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let reply = json_body(response).await;
        let mut url = reqwest::Url::parse(reply["authorization_url"].as_str().unwrap()).unwrap();
        let attempt_id = reply["attempt_id"].as_str().unwrap();
        assert!(uuid::Uuid::parse_str(attempt_id).is_ok());
        assert!(!url
            .query_pairs()
            .any(|(key, value)| key == "state" && value == attempt_id));
        assert_eq!(
            url.as_str().split('?').next().unwrap(),
            format!("{base}/authorize")
        );
        assert_eq!(
            url.query_pairs()
                .filter(|(name, _)| name == "scope")
                .map(|(_, value)| value)
                .collect::<Vec<_>>(),
            [provider.scope.as_str()]
        );
        assert!(url
            .query()
            .unwrap()
            .starts_with(&format!("{PROVIDER_QUERY}&")));
        assert_eq!(
            url.query_pairs()
                .filter(|(key, _)| key == "tag")
                .map(|(_, value)| value)
                .collect::<Vec<_>>(),
            ["one", "two"],
        );
        expect_ready(&app, &cookie, ReadyState::ConsentPending(attempt_id)).await;
        assert_eq!(
            ordinary_call(&provider, &manager, predecessor_bearer).await,
            old_session
        );
        assert!(saved_grant(&db).await == old_row);

        if decision == "deny" {
            provider.old_revoked.store(true, Ordering::SeqCst);
            assert!(manager
                .call_tool(SLOT, "example_read", json!({}))
                .await
                .is_err());
            assert!(saved_grant(&db).await == old_row);
        }
        url.query_pairs_mut().append_pair("decision", decision);
        let redirect = browser.get(url).send().await.unwrap();
        assert_eq!(redirect.status(), StatusCode::SEE_OTHER);
        let callback = redirect.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .strip_prefix(&base)
            .unwrap();
        let previous_posts = provider.posts.load(Ordering::Relaxed);
        if matches!(decision, "deny" | "broaden") {
            let wrong = callback.replace(
                reqwest::Url::parse(&format!("{base}{callback}"))
                    .unwrap()
                    .query()
                    .unwrap()
                    .split('&')
                    .find_map(|item| item.strip_prefix("iss="))
                    .unwrap(),
                "https%3A%2F%2Fwrong.invalid",
            );
            assert_ne!(wrong, callback);
            let response = run_callback(&app, &wrong).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            assert!(std::str::from_utf8(&body)
                .unwrap()
                .contains("does not match the authorization server"));
            expect_ready(&app, &cookie, ReadyState::ConsentPending(attempt_id)).await;
            expect_ready_return(&app, &cookie, SLOT, attempt_id, "unverified").await;
            assert_eq!(
                provider.exchanges.load(Ordering::Relaxed),
                exchanges - usize::from(decision != "deny")
            );
        }
        let deletions = provider.deletions.load(Ordering::Relaxed);
        if decision == "shared_session" {
            provider.reuse_old_session.store(true, Ordering::SeqCst);
        }
        let response = if decision == "replace" {
            complete_despite_duplicate_denial(&app, &cookie, &provider, &base, callback, attempt_id)
                .await
        } else {
            run_callback(&app, callback).await
        };
        assert_eq!(response.status(), status);
        if decision == "shared_session" {
            assert_eq!(provider.deletions.load(Ordering::Relaxed), deletions);
        }
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        if decision == "token_rejected" {
            assert!(body.contains("HTTP 4xx): invalid_grant"));
            assert!(!body.contains(PRIVATE_TOKEN_ERROR));
        }
        assert_eq!(provider.exchanges.load(Ordering::Relaxed), exchanges);
        if matches!(decision, "deny" | "token_rejected" | "broaden") {
            assert_eq!(provider.posts.load(Ordering::Relaxed), previous_posts);
        }
        if status == StatusCode::OK {
            let saved = saved_grant(&db).await.grant_id.to_string();
            assert!(!body.contains(&saved));
            let (_, link) = body.split_once("href=\"/api/mcp/oauth/receipt/").unwrap();
            let (selector, _) = link.split_once('"').unwrap();
            let receipt_path = format!("/api/mcp/oauth/receipt/{selector}");
            let receipt = settings(&app, &cookie, "GET", &receipt_path).await;
            assert_eq!(receipt.status(), StatusCode::OK);
            assert_eq!(receipt.headers()[header::CACHE_CONTROL], "no-store");
            let body = to_bytes(receipt.into_body(), 64 * 1024).await.unwrap();
            assert!(std::str::from_utf8(&body)
                .unwrap()
                .contains(&format!("Saved OAuth grant ID: {saved}")));
            assert_eq!(
                run_callback(&app, callback).await.status(),
                StatusCode::BAD_REQUEST
            );
            assert_eq!(provider.exchanges.load(Ordering::Relaxed), exchanges);
            expect_ready_return(&app, &cookie, SLOT, attempt_id, "saved").await;
            expect_ready_return(&passwordless, "", SLOT, attempt_id, "saved").await;
            expect_ready_return(&app, &cookie, "another-slot", attempt_id, "unverified").await;
            expect_ready_return(
                &app,
                &cookie,
                SLOT,
                &uuid::Uuid::new_v4().to_string(),
                "unverified",
            )
            .await;
            store.set_unavailable_token_read_slot(Some(SLOT));
            expect_ready_return(&app, &cookie, SLOT, attempt_id, "unverified").await;
            store.set_unavailable_token_read_slot(None);
            expect_ready_return(&app, &cookie, SLOT, attempt_id, "saved").await;
            saved_attempt = Some(attempt_id.to_owned());
        } else {
            expect_ready_return(&app, &cookie, SLOT, attempt_id, "failed").await;
            if decision == "deny" {
                assert!(manager
                    .call_tool(SLOT, "example_read", json!({}))
                    .await
                    .is_err());
                assert!(saved_grant(&db).await == old_row);
                provider.old_revoked.store(false, Ordering::SeqCst);
            }
            expect_ready(&app, &cookie, ReadyState::Eligible).await;
            assert!(saved_grant(&db).await == old_row);
            assert_eq!(
                ordinary_call(&provider, &manager, predecessor_bearer).await,
                old_session
            );
        }
    }

    let replacement = saved_grant(&db).await;
    expect_ready(
        &app,
        &cookie,
        ReadyState::Reauthorized(replacement.grant_id),
    )
    .await;
    assert_ne!(replacement.grant_id, legacy);
    assert_eq!(replacement.token.scopes, provider.scope);
    assert!(
        replacement.token.refresh_target
            == Some(McpOAuthRefreshTarget {
                issuer: provider.issuer.clone(),
                token_endpoint: format!("{base}/token"),
                client_id: CLIENT.into(),
            })
    );
    assert_ne!(
        ordinary_call(&provider, &manager, NEW_ACCESS).await,
        old_session
    );
    assert_eq!(
        json_body(settings(&app, &cookie, "GET", INSPECT).await).await,
        json!({"status": "review_required", "grant_id": replacement.grant_id})
    );
    assert!(provider.incompatible_issuer_reads.load(Ordering::Relaxed) > 0);
    assert!(db
        .get_mcp_oauth_registration(&incompatible_registration.auth_server)
        .await
        .unwrap()
        .is_some_and(|registration| registration == incompatible_registration));
    assert_broker_grant(&db, replacement.grant_id, &provider.scope).await;
    exercise_named_pins(home, &db, &manager, &provider, legacy, replacement.grant_id).await;
    assert_eq!(
        settings(&app, &cookie, "POST", START).await.status(),
        StatusCode::CONFLICT
    );
    let later = db
        .replace_mcp_oauth_token(&replacement.token)
        .await
        .unwrap();
    assert_ne!(later, replacement.grant_id);
    expect_ready_return(&app, &cookie, SLOT, &saved_attempt.unwrap(), "superseded").await;
    server.abort();
}

async fn check_uncertain_save(
    app: &Router,
    cookie: &str,
    store: &crate::mcp_oauth_store::DbOAuthStore,
    db: &Database,
    old: McpOAuthGrantId,
    callback: &str,
    attempt: &str,
) {
    let (held, resume) = store.hold_lost_ready_save_ack();
    let callback = callback.to_owned();
    let app_for_callback = app.clone();
    let completing = tokio::spawn(async move { run_callback(&app_for_callback, &callback).await });
    phoenix_time::timer::timeout(Duration::from_secs(10), held)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(saved_grant(db).await.grant_id, old);
    assert_eq!(
        settings(
            app,
            cookie,
            "POST",
            &format!("/api/mcp/servers/{SLOT}/disable")
        )
        .await
        .status(),
        StatusCode::OK
    );
    expect_ready_return(app, cookie, SLOT, attempt, "unverified").await;
    resume.send(()).unwrap();
    let response = completing.await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("could not confirm the outcome"));
    expect_ready_return(app, cookie, SLOT, attempt, "unverified").await;
}

async fn complete_despite_duplicate_denial(
    app: &Router,
    cookie: &str,
    provider: &Provider,
    base: &str,
    callback: &str,
    attempt: &str,
) -> Response {
    provider.hold_initialize.store(true, Ordering::SeqCst);
    let completing = {
        let app = app.clone();
        let callback = callback.to_owned();
        tokio::spawn(async move { run_callback(&app, &callback).await })
    };
    phoenix_time::timer::timeout(
        Duration::from_secs(10),
        provider.candidate_arrived.notified(),
    )
    .await
    .expect("the claimed callback reached its private initialize");
    let mut duplicate = reqwest::Url::parse(&format!("{base}{callback}")).unwrap();
    let fields: Vec<_> = duplicate
        .query_pairs()
        .filter(|(key, _)| key != "code")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    duplicate
        .query_pairs_mut()
        .clear()
        .extend_pairs(fields)
        .append_pair("error", "access_denied");
    let response = run_callback(app, duplicate.as_str().strip_prefix(base).unwrap()).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("superseded"));
    expect_ready(app, cookie, ReadyState::ConsentPending(attempt)).await;
    expect_ready_return(app, cookie, SLOT, attempt, "unverified").await;
    provider.release_candidate.notify_one();
    completing.await.unwrap()
}

fn fresh_scope_path(grant: McpOAuthGrantId) -> String {
    format!("/api/mcp/status?fresh_scope_slot={SLOT}&fresh_scope_predecessor={grant}")
}

async fn assert_ambiguous_saved_scope_is_not_reviewable(
    app: &Router,
    cookie: &str,
    db: &Database,
    grant: McpOAuthGrantId,
    legacy: &McpOAuthTokenWrite,
    requested: &str,
) {
    for separator in ["\u{a0}".into(), " ".repeat(16_384)] {
        let mut ambiguous = legacy.clone();
        ambiguous.scopes = legacy.scopes.replace(' ', &separator);
        assert!(db.refresh_mcp_oauth_token(grant, &ambiguous).await.unwrap());
        assert_eq!(
            settings(app, cookie, "GET", &fresh_scope_path(grant))
                .await
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            start_fresh(app, cookie, grant, requested).await.status(),
            StatusCode::CONFLICT
        );
        let status = json_body(settings(app, cookie, "GET", "/api/mcp/status").await).await;
        let row = status
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == SLOT)
            .unwrap();
        assert!(row["fresh_permissions_predecessor"].is_null());
        assert_eq!(row["can_reauthorize"], true);
        assert_eq!(saved_grant(db).await.grant_id, grant);
    }
    assert!(db.refresh_mcp_oauth_token(grant, legacy).await.unwrap());
}

async fn assert_changed_ceiling_hides_pending_fresh_link(
    app: &Router,
    cookie: &str,
    db: &Database,
    grant: McpOAuthGrantId,
    original: &McpOAuthTokenWrite,
    requested: &str,
) {
    let response = start_fresh(app, cookie, grant, requested).await;
    assert_eq!(response.status(), StatusCode::OK);
    let link = json_body(response).await;
    expect_ready(
        app,
        cookie,
        ReadyState::ConsentPending(link["attempt_id"].as_str().unwrap()),
    )
    .await;
    let mut changed = original.clone();
    changed.scopes = requested.to_owned();
    assert_ne!(changed.scopes, original.scopes);
    assert!(db.refresh_mcp_oauth_token(grant, &changed).await.unwrap());
    expect_ready(app, cookie, ReadyState::Eligible).await;
    assert!(db.refresh_mcp_oauth_token(grant, original).await.unwrap());
    expect_ready(app, cookie, ReadyState::Eligible).await;
}

async fn assert_fresh_scope_visibility(
    app: &Router,
    cookie: &str,
    grant: McpOAuthGrantId,
    literal: &str,
) {
    let path = fresh_scope_path(grant);
    let owner = settings(app, cookie, "GET", &path).await;
    assert_eq!(owner.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        json_body(owner).await,
        json!({
            "predecessor": grant,
            "saved_scope_ceiling": [literal, "fixture.unused"],
        })
    );
    for (peer, forwarded) in [("192.0.2.7:32001", false), ("127.0.0.1:32001", true)] {
        let mut request = browser_request("GET", &path).header(header::COOKIE, cookie);
        if forwarded {
            request = request.header("x-forwarded-for", "127.0.0.1");
        }
        let mut request = request.body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        let denied = send(app, request).await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(denied.headers()[header::CACHE_CONTROL], "no-store");
        let body = to_bytes(denied.into_body(), 4096).await.unwrap();
        assert!(!String::from_utf8_lossy(&body).contains(literal));
    }
    let denied = send(
        app,
        browser_request("GET", &path).body(Body::empty()).unwrap(),
    )
    .await;
    assert!(matches!(
        denied.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
    let wrong = settings(
        app,
        cookie,
        "GET",
        &fresh_scope_path(McpOAuthGrantId::generate()),
    )
    .await;
    assert_eq!(wrong.status(), StatusCode::CONFLICT);
    let mixed = settings(app, cookie, "GET", &format!("{path}&broker_grant={SLOT}")).await;
    assert_eq!(mixed.status(), StatusCode::BAD_REQUEST);
}

async fn assert_discovered_scope_preflight(
    app: &Router,
    cookie: &str,
    db: &Database,
    provider: &Provider,
    prior: &McpOAuthTokenRow,
) {
    for scopes in [vec![], vec![BROADER_SCOPE.to_owned()]] {
        *provider.advertised_scopes.lock().unwrap() = scopes;
        let response = settings(app, cookie, "POST", START).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, json!({"error":"no_supported_legacy_request"}));
        expect_ready(app, cookie, ReadyState::Eligible).await;
        assert!(saved_grant(db).await == *prior);
    }
    provider.allow_anonymous.store(false, Ordering::SeqCst);
    provider.challenge_only.store(true, Ordering::SeqCst);
    for fixture in [
        ChallengeFixture::InvalidWhitespace,
        ChallengeFixture::DuplicateScope,
        ChallengeFixture::RepeatedHeader,
    ] {
        *provider.challenge_fixture.lock().unwrap() = fixture;
        let response = settings(app, cookie, "POST", START).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error":"no_supported_legacy_request"})
        );
        expect_ready(app, cookie, ReadyState::Eligible).await;
        assert!(saved_grant(db).await == *prior);
    }
    *provider.challenge_fixture.lock().unwrap() = ChallengeFixture::Normal;
    provider.challenge_only.store(false, Ordering::SeqCst);
    provider.allow_anonymous.store(true, Ordering::SeqCst);
    assert_eq!(provider.consents.load(Ordering::Relaxed), 0);
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), 0);
    *provider.advertised_scopes.lock().unwrap() = vec![provider.scope.clone()];
}

async fn assert_old_granted_request_is_rejected(
    app: &Router,
    cookie: &str,
    db: &Database,
    grant: McpOAuthGrantId,
    prior: &McpOAuthTokenWrite,
    browser: &reqwest::Client,
    base: &str,
) {
    // The explicit compatibility API can reproduce the old granted-set request.
    let link = json_body(start_fresh(app, cookie, grant, &prior.scopes).await).await;
    let mut url = reqwest::Url::parse(link["authorization_url"].as_str().unwrap()).unwrap();
    assert_eq!(
        url.query_pairs().find(|(key, _)| key == "scope").unwrap().1,
        prior.scopes
    );
    url.query_pairs_mut().append_pair("decision", "replace");
    let redirect = browser.get(url).send().await.unwrap();
    let callback = redirect.headers()[header::LOCATION].to_str().unwrap();
    let url = reqwest::Url::parse(callback).unwrap();
    assert!(url
        .query_pairs()
        .any(|(key, value)| key == "error" && value == "invalid_scope"));
    let response = run_callback(app, callback.strip_prefix(base).unwrap()).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let message = String::from_utf8_lossy(&bytes);
    assert!(message.contains("No new login was saved"));
    assert!(message.contains("Ask the connector administrator"));
    assert!(!message.contains(PRIVATE_TOKEN_ERROR));
    assert!(!message.contains("/api/mcp/oauth/receipt/"));
    let saved = saved_grant(db).await;
    let mut expected = prior.clone();
    expected.scope_observation = phoenix_core::domain::mcp_consent::ScopeObservation::Unproven;
    assert!(saved.token == expected);
    assert_eq!(saved.grant_id, grant);
}

#[allow(clippy::too_many_lines)]
async fn expired_legacy_journey(home: &Path) {
    let (provider, base, server) = synthetic_provider(0, false).await;
    let db_path = home.join("fixture.db");
    let db = Database::open_migrated_for_test(db_path.to_str().unwrap())
        .await
        .unwrap();
    let owner_app = |db: Database| {
        let mut state =
            crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db(db.clone());
        state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
        let manager = Arc::clone(&state.mcp_manager);
        configure_trusted_slot(home, &manager, &provider.endpoint);
        manager.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(db)));
        manager.set_oauth_redirect_base(base.clone());
        (manager, create_router(state))
    };
    db.upsert_mcp_oauth_registration(&phoenix_db::McpOAuthRegistrationRow {
        auth_server: provider.issuer.clone(),
        client_id: CLIENT.into(),
        client_secret: None,
        token_endpoint_auth_method: "none".into(),
        redirect_uri: None,
    })
    .await
    .unwrap();
    let mut legacy = McpOAuthTokenWrite {
        consent_request: None,
        scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Reported,
        server_name: SLOT.into(),
        resource_uri: provider.endpoint.clone(),
        scopes: format!("{} fixture.unused", provider.scope),
        access_token: OLD_ACCESS.into(),
        refresh_token: None,
        expires_at: i64::MAX,
        refresh_target: None,
        loopback_registration_id: None,
        gmail_desktop_binding: None,
    };
    let grant = db.replace_mcp_oauth_token(&legacy).await.unwrap();
    let (manager, app) = owner_app(db.clone());
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    ordinary_call(&provider, &manager, OLD_ACCESS).await;
    let cookie = owner_session(&app).await;
    // Simulate wall-clock expiry in the saved row without changing its identity or reconnecting.
    legacy.expires_at = 1;
    assert!(db.refresh_mcp_oauth_token(grant, &legacy).await.unwrap());
    assert_expired_replacement_only(&app, &cookie, &db, &manager, &provider, grant).await;
    manager.shutdown().await;
    drop(app);
    drop(manager);
    drop(db);

    let db = Database::open(db_path.to_str().unwrap()).await.unwrap();
    let (manager, app) = owner_app(db.clone());
    let cookie = owner_session(&app).await;
    provider.allow_anonymous.store(true, Ordering::SeqCst);
    provider.reject_old_bearer.store(true, Ordering::SeqCst);
    let authenticated = provider.posts.load(Ordering::Relaxed);
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert_eq!(provider.posts.load(Ordering::Relaxed), authenticated);
    assert_expired_replacement_only(&app, &cookie, &db, &manager, &provider, grant).await;
    let expired = saved_grant(&db).await;
    assert_eq!(expired.grant_id, grant);
    let mut expected = legacy.clone();
    expected.scope_observation = phoenix_core::domain::mcp_consent::ScopeObservation::Unproven;
    assert!(expired.token == expected);
    let evidence = db
        .mcp_oauth_consent_evidence(SLOT, grant)
        .await
        .unwrap()
        .unwrap();
    assert!(evidence.request.is_none());
    assert_eq!(evidence.issued, IssuedScopeEvidence::Reported);

    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let discovery_counts = || {
        (
            provider.resource_metadata_reads.load(Ordering::Relaxed),
            provider
                .authorization_metadata_reads
                .load(Ordering::Relaxed),
            provider.incompatible_issuer_reads.load(Ordering::Relaxed),
            provider.unauthenticated_probes.load(Ordering::Relaxed),
        )
    };
    let before = discovery_counts();
    assert_ambiguous_saved_scope_is_not_reviewable(
        &app,
        &cookie,
        &db,
        grant,
        &legacy,
        &provider.scope,
    )
    .await;
    assert_fresh_scope_visibility(&app, &cookie, grant, &provider.scope).await;
    let direct = settings(&app, &cookie, "GET", "/api/mcp/status").await;
    assert_eq!(direct.headers()[header::CACHE_CONTROL], "no-store");
    let body = json_body(direct).await;
    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == SLOT)
        .unwrap();
    assert_eq!(row["fresh_permissions_predecessor"], grant.to_string());
    let mut remote = browser_request("GET", "/api/mcp/status")
        .header(header::COOKIE, &cookie)
        .body(Body::empty())
        .unwrap();
    remote.extensions_mut().insert(ConnectInfo(
        "192.0.2.7:32001".parse::<SocketAddr>().unwrap(),
    ));
    let remote = json_body(send(&app, remote).await).await;
    let row = remote
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == SLOT)
        .unwrap();
    assert!(row["fresh_permissions_predecessor"].is_null());
    let mismatched = start_fresh(&app, &cookie, McpOAuthGrantId::generate(), &provider.scope).await;
    assert_eq!(mismatched.status(), StatusCode::CONFLICT);
    for unsupported in ["", BROADER_SCOPE] {
        let rejected = start_fresh(&app, &cookie, grant, unsupported).await;
        assert_eq!(rejected.status(), StatusCode::CONFLICT);
        let body = to_bytes(rejected.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error":"fresh_request_not_within_saved_ceiling"})
        );
    }
    assert_eq!(discovery_counts(), before);
    assert_eq!(provider.consents.load(Ordering::Relaxed), 0);
    assert!(saved_grant(&db).await == expired);
    assert!(db
        .mcp_oauth_consent_evidence(SLOT, grant)
        .await
        .unwrap()
        .unwrap()
        .request
        .is_none());
    assert_discovered_scope_preflight(&app, &cookie, &db, &provider, &expired).await;
    assert_old_granted_request_is_rejected(&app, &cookie, &db, grant, &legacy, &browser, &base)
        .await;
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), 0);
    assert_changed_ceiling_hides_pending_fresh_link(
        &app,
        &cookie,
        &db,
        grant,
        &legacy,
        &provider.scope,
    )
    .await;
    for decision in ["stale", "deny", "fresh_broaden", "replace"] {
        let response = settings(&app, &cookie, "POST", START).await;
        assert_eq!(response.status(), StatusCode::OK);
        let link = json_body(response).await;
        expect_ready(
            &app,
            &cookie,
            ReadyState::ConsentPending(link["attempt_id"].as_str().unwrap()),
        )
        .await;
        let mut url = reqwest::Url::parse(link["authorization_url"].as_str().unwrap()).unwrap();
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "scope").unwrap().1,
            provider.scope
        );
        url.query_pairs_mut().append_pair(
            "decision",
            if decision == "stale" {
                "replace"
            } else {
                decision
            },
        );
        let redirect = browser.get(url).send().await.unwrap();
        let callback = redirect.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .strip_prefix(&base)
            .unwrap();
        if decision == "stale" {
            let file = home.join("phoenix-ide/config.toml");
            let changed = std::fs::read_to_string(&file)
                .unwrap()
                .replace("timeoutSeconds = 20", "timeoutSeconds = 21");
            std::fs::write(&file, changed).unwrap();
            manager.reload().await.unwrap();
            manager.wait_for_servers_settled().await;
        }
        let response = run_callback(&app, callback).await;
        let status = response.status();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        if matches!(decision, "deny" | "stale" | "fresh_broaden") {
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(!body.contains("/api/mcp/oauth/receipt/"));
            assert!(saved_grant(&db).await == expired);
            assert_expired_replacement_only(&app, &cookie, &db, &manager, &provider, grant).await;
        } else {
            assert_eq!(status, StatusCode::OK);
            let saved = saved_grant(&db).await.grant_id.to_string();
            assert!(!body.contains(&saved));
            let (_, receipt) = body.split_once("href=\"/api/mcp/oauth/receipt/").unwrap();
            let (selector, _) = receipt.split_once('"').unwrap();
            let receipt = settings(
                &app,
                &cookie,
                "GET",
                &format!("/api/mcp/oauth/receipt/{selector}"),
            )
            .await;
            assert_eq!(receipt.status(), StatusCode::OK);
            let body = to_bytes(receipt.into_body(), 64 * 1024).await.unwrap();
            assert!(std::str::from_utf8(&body)
                .unwrap()
                .contains(&format!("Saved OAuth grant ID: {saved}")));
        }
    }
    assert!(discovery_counts().0 > before.0);
    assert!(discovery_counts().1 > before.1);
    let replacement = saved_grant(&db).await;
    assert_ne!(replacement.grant_id, grant);
    assert_eq!(
        settings(&app, &cookie, "GET", &fresh_scope_path(grant))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert!(replacement.token.refresh_target.is_some());
    assert_eq!(provider.refreshes.load(Ordering::Relaxed), 0);
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), 2);
    let evidence = db
        .mcp_oauth_consent_evidence(SLOT, replacement.grant_id)
        .await
        .unwrap()
        .unwrap();
    let request = evidence.request.unwrap();
    assert_eq!(
        request.source,
        ConsentSource::Ordinary {
            configured: false,
            challenge: false,
            metadata: true,
            prior: false
        }
    );
    assert_eq!(
        request.scope,
        EffectiveScopeV1::Explicit(provider.scope.clone())
    );
    assert_eq!(replacement.token.scopes, provider.scope);
    ordinary_call(&provider, &manager, NEW_ACCESS).await;
    exercise_named_pins(home, &db, &manager, &provider, grant, replacement.grant_id).await;
    manager.shutdown().await;
    let exchanges = provider.exchanges.load(Ordering::Relaxed);
    let challenged = db.replace_mcp_oauth_token(&legacy).await.unwrap();
    provider.allow_anonymous.store(false, Ordering::SeqCst);
    let (manager, app) = owner_app(db.clone());
    let cookie = owner_session(&app).await;
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    let status = json_body(settings(&app, &cookie, "GET", "/api/mcp/status").await).await;
    let row = status
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == SLOT)
        .unwrap();
    assert_eq!(row["state"], "unauthorized");
    assert!(row["can_reauthorize"].is_null());
    let url = reqwest::Url::parse(row["pending_oauth_url"].as_str().unwrap()).unwrap();
    let request = url.query_pairs().find(|(key, _)| key == "scope").unwrap().1;
    assert_eq!(request, provider.scope);
    assert!(!request.contains("fixture.unused"));
    assert_eq!(saved_grant(&db).await.grant_id, challenged);
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), exchanges);
    manager.shutdown().await;
    provider.allow_anonymous.store(true, Ordering::SeqCst);
    provider
        .challenge_anonymous_tools
        .store(true, Ordering::SeqCst);
    let (manager, app) = owner_app(db.clone());
    let cookie = owner_session(&app).await;
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert!(manager
        .call_tool(SLOT, "example_read", json!({}))
        .await
        .is_err());
    assert_eq!(
        provider.anonymous_tool_challenges.load(Ordering::Relaxed),
        1
    );
    assert_expired_replacement_only(&app, &cookie, &db, &manager, &provider, challenged).await;
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), exchanges);
    manager.shutdown().await;
    server.abort();
}

async fn assert_expired_replacement_only(
    app: &Router,
    cookie: &str,
    db: &Database,
    manager: &McpClientManager,
    provider: &Provider,
    grant: McpOAuthGrantId,
) {
    expect_ready(app, cookie, ReadyState::Eligible).await;
    let status = json_body(settings(app, cookie, "GET", "/api/mcp/status").await).await;
    let row = status
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == SLOT)
        .unwrap();
    assert_eq!(row["reauthorization_login_expired"], true);
    assert_eq!(
        json_body(settings(app, cookie, "GET", INSPECT).await).await,
        json!({"status":"not_eligible", "reason":"native_oauth_grant_unavailable"})
    );
    assert!(manager
        .bind_native_oauth(SLOT, &provider.endpoint, grant)
        .await
        .is_none());
    let McpBrokerGrantState::Available(metadata) =
        db.mcp_broker_grant_metadata(SLOT).await.unwrap()
    else {
        panic!("expired grant is still stored, but must not be eligible for broker dispatch");
    };
    assert_eq!(metadata.grant_id, grant);
    assert!(metadata.expires_at <= phoenix_time::utc_now().timestamp());
}

#[allow(clippy::too_many_lines)]
async fn bound_identity_scope_journey(home: &Path) {
    const FIVE: &str = "fixture.one fixture.two fixture.three fixture.four fixture.five";
    const EMAIL: &str = "https://www.googleapis.com/auth/userinfo.email";
    const PROFILE: &str = "https://www.googleapis.com/auth/userinfo.profile";
    let requested = format!("{FIVE} email profile");
    let issued = format!("{FIVE} {EMAIL} email profile");
    let (provider, base, server) = synthetic_provider_with_scope(0, false, requested.clone()).await;
    provider.allow_anonymous.store(true, Ordering::SeqCst);
    *provider.advertised_scopes.lock().unwrap() = requested.split(' ').map(String::from).collect();
    let db = Database::open_migrated_for_test(home.join("fixture.db").to_str().unwrap())
        .await
        .unwrap();
    let mut state =
        crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db(db.clone());
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let manager = Arc::clone(&state.mcp_manager);
    configure_trusted_slot(home, &manager, &provider.endpoint);
    manager.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(
        db.clone(),
    )));
    manager.set_oauth_redirect_base(base.clone());
    let registration = phoenix_db::McpOAuthRegistrationRow {
        auth_server: provider.issuer.clone(),
        client_id: CLIENT.into(),
        client_secret: None,
        token_endpoint_auth_method: "none".into(),
        redirect_uri: Some(format!("{base}/api/mcp/oauth/callback")),
    };
    db.upsert_mcp_oauth_registration(&registration)
        .await
        .unwrap();
    let legacy = McpOAuthTokenWrite {
        consent_request: None,
        scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Reported,
        server_name: SLOT.into(),
        resource_uri: provider.endpoint.clone(),
        scopes: format!("{FIVE} {EMAIL} {PROFILE}"),
        access_token: OLD_ACCESS.into(),
        refresh_token: None,
        expires_at: 1,
        refresh_target: None,
        loopback_registration_id: None,
        gmail_desktop_binding: None,
    };
    let grant = db.replace_mcp_oauth_token(&legacy).await.unwrap();
    let before = saved_grant(&db).await;
    let app = create_router(state);
    let cookie = owner_session(&app).await;
    let reload = async || {
        manager.reload().await.unwrap();
        manager.wait_for_servers_settled().await;
    };
    let refused = async || {
        let response = settings(&app, &cookie, "POST", START).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error":"no_supported_legacy_request"})
        );
        assert!(saved_grant(&db).await == before);
    };
    reload().await;
    refused().await;
    let auth_endpoint = format!("{base}/authorize?{PROVIDER_QUERY}");
    let token_endpoint = format!("{base}/token");
    let file = home.join("phoenix-ide/config.toml");
    let configure = |issuer: &str, client: &str, auth: &str, token: &str| {
        std::fs::write(&file, format!("version = 1\n[mcp_servers.{SLOT}]\ntype = 'http'\nurl = '{}'\n\n[mcp_servers.{SLOT}.oauth.legacyGoogleIdentityScopes]\nissuer = '{issuer}'\nclientId = '{client}'\nauthorizationEndpoint = '{auth}'\ntokenEndpoint = '{token}'\n", provider.endpoint)).unwrap();
    };
    for (issuer, client, auth, token) in [
        (
            format!("{}/", provider.issuer),
            CLIENT,
            auth_endpoint.clone(),
            token_endpoint.clone(),
        ),
        (
            provider.issuer.clone(),
            "unbound-client",
            auth_endpoint.clone(),
            token_endpoint.clone(),
        ),
        (
            provider.issuer.clone(),
            CLIENT,
            format!("{base}/other-authorize"),
            token_endpoint.clone(),
        ),
        (
            provider.issuer.clone(),
            CLIENT,
            auth_endpoint.clone(),
            format!("{base}/other-token"),
        ),
    ] {
        configure(&issuer, client, &auth, &token);
        reload().await;
        refused().await;
    }
    configure(&provider.issuer, CLIENT, &auth_endpoint, &token_endpoint);
    reload().await;
    *provider.advertised_resource.lock().unwrap() = Some(format!("{base}/other-resource"));
    refused().await;
    *provider.advertised_resource.lock().unwrap() = None;
    db.upsert_mcp_oauth_registration(&phoenix_db::McpOAuthRegistrationRow {
        redirect_uri: Some(format!("{base}/different-callback")),
        ..registration.clone()
    })
    .await
    .unwrap();
    refused().await;
    db.upsert_mcp_oauth_registration(&registration)
        .await
        .unwrap();
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), 0);

    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for (scope, stale, expected) in [
        (
            Some(json!(format!("{issued} {BROADER_SCOPE}"))),
            false,
            StatusCode::BAD_REQUEST,
        ),
        (
            Some(json!(format!("{issued} email"))),
            false,
            StatusCode::BAD_REQUEST,
        ),
        (Some(Value::Null), false, StatusCode::BAD_REQUEST),
        (None, false, StatusCode::BAD_REQUEST),
        (Some(json!(issued)), true, StatusCode::BAD_REQUEST),
        (Some(json!(issued)), false, StatusCode::OK),
    ] {
        *provider.replacement_scope.lock().unwrap() = scope;
        let prepared = settings(&app, &cookie, "POST", START).await;
        assert_eq!(prepared.status(), StatusCode::OK);
        let link = json_body(prepared).await;
        let mut url = reqwest::Url::parse(link["authorization_url"].as_str().unwrap()).unwrap();
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "scope").unwrap().1,
            requested
        );
        url.query_pairs_mut().append_pair("decision", "replace");
        let redirect = browser.get(url).send().await.unwrap();
        let callback = redirect.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .strip_prefix(&base)
            .unwrap();
        if stale {
            // A scope spelling can be equivalent for comparison without being the same predecessor row.
            let mut changed = legacy.clone();
            changed.scopes = requested.clone();
            assert!(db.refresh_mcp_oauth_token(grant, &changed).await.unwrap());
        }
        let response = run_callback(&app, callback).await;
        assert_eq!(response.status(), expected);
        if stale {
            assert_eq!(saved_grant(&db).await.token.scopes, requested);
            assert!(db.refresh_mcp_oauth_token(grant, &legacy).await.unwrap());
        }
        if expected != StatusCode::OK {
            assert!(saved_grant(&db).await == before);
        }
    }
    let replacement = saved_grant(&db).await;
    assert_ne!(replacement.grant_id, grant);
    assert_eq!(replacement.token.scopes, issued);
    let retained = db
        .get_mcp_oauth_registration(&provider.issuer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retained.client_id, registration.client_id);
    assert_eq!(retained.redirect_uri, registration.redirect_uri);
    let replacement_target = replacement.token.refresh_target.unwrap();
    assert_eq!(replacement_target.client_id, registration.client_id);
    assert_eq!(provider.exchanges.load(Ordering::Relaxed), 5);
    assert!(manager
        .bind_native_oauth(SLOT, &provider.endpoint, grant)
        .await
        .is_none());
    let evidence = db
        .mcp_oauth_consent_evidence(SLOT, replacement.grant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(evidence.issued, IssuedScopeEvidence::Reported);
    assert_eq!(
        evidence.request.unwrap().scope,
        EffectiveScopeV1::Explicit(requested)
    );
    ordinary_call(&provider, &manager, NEW_ACCESS).await;
    manager.shutdown().await;
    server.abort();
}

async fn verify_restart(home: &Path) {
    let port = std::fs::read_to_string(home.join("port"))
        .unwrap()
        .parse()
        .unwrap();
    let (provider, _, server) = synthetic_provider(port, false).await;
    let db_path = home.join("fixture.db");
    let db = Database::open(db_path.to_str().unwrap()).await.unwrap();
    let saved = saved_grant(&db).await;
    let evidence = db
        .mcp_oauth_consent_evidence(SLOT, saved.grant_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        evidence.request,
        Some(ConsentRequestV1 {
            source: ConsentSource::Ordinary {
                configured: false,
                challenge: false,
                metadata: true,
                prior: false
            },
            scope: EffectiveScopeV1::Explicit(provider.scope.clone()),
        })
    );
    assert_eq!(evidence.issued, IssuedScopeEvidence::InheritedRequest);
    assert_eq!(saved.token.scopes, provider.scope);
    assert!(saved.token.refresh_target.is_some());
    let manager = Arc::new(McpClientManager::new());
    configure_trusted_slot(home, &manager, &provider.endpoint);
    manager.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(db)));
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert!(
        provider.calls.lock().unwrap().is_empty(),
        "restart never replays the earlier operation"
    );
    ordinary_call(&provider, &manager, NEW_ACCESS).await;
    assert_eq!(
        provider.exchanges.load(Ordering::Relaxed),
        0,
        "restart restores, not signs in"
    );
    manager.shutdown().await;
    server.abort();
}

#[test]
fn owner_can_reauthorize_a_ready_legacy_native_slot_without_losing_the_old_login() {
    const CHILD: &str = "PHOENIX_TEST_READY_REAUTHORIZATION_HOME";
    const COMPLETE: &str = "ready-reauthorization-fixture-complete";
    let test = concat!(
        module_path!(),
        "::owner_can_reauthorize_a_ready_legacy_native_slot_without_losing_the_old_login"
    );
    let test = test.strip_prefix("phoenix_ide::").unwrap_or(test);
    let Some(home) = std::env::var_os(CHILD) else {
        // Ordinary config reload also reads legacy MCP files below HOME and cwd.
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let interrupted = tempfile::tempdir().unwrap();
        let restart_home = interrupted.path().canonicalize().unwrap();
        let expired = tempfile::tempdir().unwrap();
        let expired_home = expired.path().canonicalize().unwrap();
        let bound = tempfile::tempdir().unwrap();
        let bound_home = bound.path().canonicalize().unwrap();
        let uncertain = tempfile::tempdir().unwrap();
        let uncertain_home = uncertain.path().canonicalize().unwrap();
        for (home, phase, marker) in [
            (&home, "normal", COMPLETE),
            (&uncertain_home, "uncertain-save", COMPLETE),
            (&expired_home, "expired", COMPLETE),
            (&bound_home, "identity", COMPLETE),
            (&restart_home, "interrupt", CUTOVER_INTERRUPTED),
            (&restart_home, "restart", COMPLETE),
        ] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture"])
                .env(CHILD, home)
                .env("PHOENIX_TEST_REAUTH_PHASE", phase)
                .env("HOME", home)
                .env("XDG_CONFIG_HOME", home)
                .env("CODEX_HOME", home.join(".codex"))
                .env("PHOENIX_DATA_DIR", home.join(".phoenix-ide"))
                .env("PHOENIX_STATE_DIR", home.join(".phoenix-ide"))
                .env("PHOENIX_DB_PATH", home.join("unused.db"))
                .env("PHOENIX_TMP_DIR", home.join("tmp"))
                .env("NO_PROXY", "127.0.0.1")
                .env("no_proxy", "127.0.0.1")
                .current_dir(home)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(stdout.lines().any(|line| line == marker), "{stdout}");
        }
        return;
    };
    assert!(std::env::args().any(|arg| arg == test));
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            phoenix_time::timer::timeout(
                Duration::from_secs(30),
                Box::pin(async {
                    match std::env::var("PHOENIX_TEST_REAUTH_PHASE").unwrap().as_str() {
                        "normal" => journey(Path::new(&home), ReadyJourney::Normal).await,
                        "uncertain-save" => {
                            journey(Path::new(&home), ReadyJourney::UncertainSave).await
                        }
                        "expired" => expired_legacy_journey(Path::new(&home)).await,
                        "identity" => bound_identity_scope_journey(Path::new(&home)).await,
                        "interrupt" => journey(Path::new(&home), ReadyJourney::Interrupted).await,
                        "restart" => verify_restart(Path::new(&home)).await,
                        _ => panic!("unknown fixture phase"),
                    }
                }),
            )
            .await
            .expect("synthetic ready reauthorization journey completed before deadline");
        });
    write_phase_marker(COMPLETE);
}
