//! Owner journey for one named Coordinator's pinned native OAuth MCP
//! connection: synthetic native sign-in, `ember_grant` inspection, a user
//! `coordinator-extensions.toml` pin under the named spelling, and the real
//! owner chat route driving one authenticated upstream call whose result
//! lands in the owner transcript — then a follow-up, a continuation to a new
//! head with re-selection, and the owner-only history/search boundaries.
//!
//! All fixtures are synthetic: a loopback OAuth+MCP provider, a fake model
//! that calls the advertised pinned tool, and an in-memory database. No real
//! provider, credentials or operator configuration is touched.

use crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db_and_llm;
use crate::api::AppState;
use crate::coordinator_extensions::tests::wait_for_named_turn;
use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Form, Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use phoenix_core::domain::db_schema::{MessageContent, UserContent};
use phoenix_core::domain::instance_identity::OwnerPassword;
use phoenix_core::domain::mcp_permission_comparison::{
    compare, Consumer, GrantBinding, RenewalEvidence, Review, ReviewComparison, SavedExpiry,
    SavedFacts, ToolReference,
};
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_db::MessageRetriever as _;
use phoenix_mcp::{McpClientManager, McpConnState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::net::TcpListener;
use tower::ServiceExt;

const OWNER: &str = "native-journey-owner-password";
const SLOT: &str = "native-journey-slot";
const CLIENT: &str = "native-journey-client";
const SCOPES: &str = "journey.read";
const CODE: &str = "native-journey-code";
const ACCESS: &str = "native-journey-access";
const REFRESH: &str = "native-journey-refresh";
const TOOL: &str = "named_read";
const FORBIDDEN_TOOL: &str = "named_write";
/// One FTS token, so the search-exclusion assertions match exactly.
const SENTINEL: &str = "nativejourney7f3c";
const INSTRUCTIONS: &str = "Use the operator-pinned fixture tool when asked; never invent results.";
const LOOPBACK_PEER: &str = "127.0.0.1:32199";
const MAPPED_LOOPBACK_PEER: &str = "[::ffff:127.0.0.1]:32199";

#[derive(Default)]
struct Traffic {
    anonymous: usize,
    lists: usize,
    calls: usize,
    code_requests: usize,
    challenge: Option<String>,
    call_bearers: Vec<String>,
}

#[derive(Clone)]
struct Provider {
    base: String,
    redirect: String,
    traffic: Arc<Mutex<Traffic>>,
}

async fn authorize(
    State(provider): State<Provider>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    assert!(params["client_id"] == CLIENT && params["scope"] == SCOPES);
    assert_eq!(params["redirect_uri"], provider.redirect);
    assert!(params["code_challenge_method"] == "S256" && !params["state"].is_empty());
    let mut traffic = provider.traffic.lock().unwrap();
    traffic.challenge = Some(params["code_challenge"].clone());
    let mut redirect = reqwest::Url::parse(&provider.redirect).unwrap();
    redirect
        .query_pairs_mut()
        .append_pair("state", &params["state"])
        .append_pair("iss", &provider.base)
        .append_pair("code", CODE);
    Redirect::to(redirect.as_str()).into_response()
}

async fn token(
    State(provider): State<Provider>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    assert!(!headers.contains_key(header::AUTHORIZATION) && !form.contains_key("client_secret"));
    assert!(form["client_id"] == CLIENT);
    let mut traffic = provider.traffic.lock().unwrap();
    let (access, refresh) = match form["grant_type"].as_str() {
        "authorization_code" => {
            traffic.code_requests += 1;
            assert!(form["code"] == CODE && form["redirect_uri"] == provider.redirect);
            let challenge =
                URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()));
            assert_eq!(traffic.challenge.as_deref(), Some(challenge.as_str()));
            (ACCESS, REFRESH)
        }
        "refresh_token" => {
            assert_eq!(form["refresh_token"], REFRESH);
            (ACCESS, REFRESH)
        }
        other => panic!("unexpected fixture grant type: {other}"),
    };
    Json(json!({
        "access_token": access,
        "refresh_token": refresh,
        "expires_in": 3600,
        "token_type": "Bearer",
        "scope": SCOPES,
    }))
    .into_response()
}

async fn mcp(
    State(provider): State<Provider>,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> Response {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if bearer != Some(format!("Bearer {ACCESS}").as_str()) {
        provider.traffic.lock().unwrap().anonymous += 1;
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, format!(
                "Bearer error=\"invalid_token\", resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"",
                provider.base
            ))],
        )
            .into_response();
    }
    let mut traffic = provider.traffic.lock().unwrap();
    let result = match body["method"].as_str() {
        Some("initialize") => json!({"protocolVersion": "2025-03-26", "capabilities": {}}),
        Some("notifications/initialized") => return StatusCode::ACCEPTED.into_response(),
        Some("tools/list") => {
            traffic.lists += 1;
            json!({"tools": [
                {"name": TOOL, "description": "Read one synthetic journey record.",
                 "inputSchema": {"type": "object",
                     "properties": {"query": {"type": "string"}},
                     "required": ["query"]}},
                {"name": FORBIDDEN_TOOL, "description": "Write one synthetic journey record.",
                 "inputSchema": {"type": "object", "properties": {}}},
            ]})
        }
        Some("tools/call") => {
            traffic.calls += 1;
            traffic.call_bearers.push(bearer.unwrap().to_owned());
            assert_eq!(
                body["params"]["name"], TOOL,
                "only the allowlisted tool may be called"
            );
            assert!(body["params"]["arguments"]["query"].is_string());
            json!({"content": [{"type": "text", "text": format!("pinned native oauth result {SENTINEL}")}]})
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result})).into_response()
}

/// The loopback synthetic OAuth authorization server and MCP endpoint.
async fn native_oauth_fixture() -> (String, Arc<Mutex<Traffic>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let traffic = Arc::new(Mutex::new(Traffic::default()));
    let router = Router::new()
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .route("/mcp", post(mcp))
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(|State(provider): State<Provider>| async move {
                Json(json!({"resource": format!("{}/mcp", provider.base),
                    "authorization_servers": [provider.base]}))
            }),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(|State(provider): State<Provider>| async move {
                Json(json!({"issuer": provider.base,
                    "authorization_endpoint": format!("{}/authorize", provider.base),
                    "token_endpoint": format!("{}/token", provider.base),
                    "code_challenge_methods_supported": ["S256"],
                    "authorization_response_iss_parameter_supported": true}))
            }),
        )
        .with_state(Provider {
            base: base.clone(),
            redirect: format!("{base}/api/mcp/oauth/callback"),
            traffic: Arc::clone(&traffic),
        });
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (base, traffic, server)
}

/// The fake model for the named Coordinator: it calls the advertised pinned
/// tool once per fresh head, then reports the persisted result.
struct JourneyModel {
    requests: Mutex<Vec<phoenix_llm::LlmRequest>>,
    tool_calls: AtomicUsize,
}

impl JourneyModel {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            tool_calls: AtomicUsize::new(0),
        })
    }

    fn pinned_name() -> String {
        format!("{SLOT}__{TOOL}")
    }

    fn recorded(&self) -> Vec<phoenix_llm::LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for JourneyModel {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        use phoenix_llm::ContentBlock;
        self.requests.lock().unwrap().push(request.clone());
        let saw_result = request.messages.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { content, is_error: false, .. }
                    if content.contains(SENTINEL))
            })
        });
        if saw_result {
            return Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![ContentBlock::text(format!(
                    "Journey done: the pinned tool returned {SENTINEL}."
                ))],
                true,
                phoenix_llm::Usage::default(),
            ));
        }
        let pinned = Self::pinned_name();
        let Some(declaration) = request
            .tool_availability
            .declarations()
            .iter()
            .find(|tool| tool.name == pinned)
        else {
            let names: Vec<String> = request
                .tool_availability
                .declarations()
                .iter()
                .map(|tool| tool.name.clone())
                .collect();
            tracing::warn!(
                ?names,
                "pinned native tool not advertised to the named model"
            );
            return Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![ContentBlock::text("no-pinned-tool-advertised")],
                true,
                phoenix_llm::Usage::default(),
            ));
        };
        let id = format!(
            "native-journey-call-{}",
            self.tool_calls.fetch_add(1, Ordering::Relaxed) + 1
        );
        Ok(phoenix_llm::LlmResponse::non_streaming(
            vec![ContentBlock::ToolUse {
                id,
                name: declaration.name.clone(),
                input: json!({"query": "fixture"}),
            }],
            false,
            phoenix_llm::Usage::default(),
        ))
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model_id(&self) -> &str {
        "claude-sonnet-5-5"
    }
}

async fn send(
    state: &AppState,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    payload: Option<&Value>,
) -> (StatusCode, Value) {
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .extension(ConnectInfo(LOOPBACK_PEER.parse::<SocketAddr>().unwrap()));
    if let Some(bearer) = bearer {
        request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    let body = match payload {
        Some(payload) => {
            request = request.header(header::CONTENT_TYPE, "application/json");
            Body::from(payload.to_string())
        }
        None => Body::empty(),
    };
    let response = crate::api::handlers::create_router(state.clone())
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let data = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, data)
}

/// POST the owner chat route on `transcript` and wait for the turn to settle.
async fn owner_chat(state: &AppState, transcript: &str, text: &str) -> String {
    let events = state.runtime.subscribe(transcript).await.unwrap();
    let message_id = uuid::Uuid::new_v4().to_string();
    let (status, queued) = send(
        state,
        "POST",
        &format!("/api/conversations/{transcript}/chat"),
        Some(OWNER),
        Some(&json!({
            "text": text,
            "message_id": message_id,
            "expansion_policy": "literal_text",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{queued}");
    assert_eq!(queued["queued"], true, "{queued}");
    wait_for_named_turn(state, transcript, events).await;
    let qualified = format!("{transcript}:{message_id}");
    assert!(state
        .db
        .get_messages(transcript)
        .await
        .unwrap()
        .iter()
        .any(|message| {
            (message.message_id == qualified || message.message_id == message_id)
                && message.origin == crate::db::InputOrigin::UserApi
                && matches!(&message.content, MessageContent::User(content)
                if content.text == text && content.llm_text.is_none())
        }));
    message_id
}

fn mode(path: &Path, bits: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
}

/// The user-scope `coordinator-extensions.toml` pin under the named spelling.
fn named_pin(product: &str, endpoint: &str, grant: &str) -> String {
    format!(
        "[extensions.{product:?}.named_native_http_oauth.{SLOT}]\n\
         endpoint = {endpoint:?}\ngrant_id = {grant:?}\ntools = [{TOOL:?}]\n"
    )
}

fn assert_history_result(history: &Value, transcript: &str, invocation: usize) {
    let invocation = format!("native-journey-call-{invocation}");
    let segment = history["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|segment| segment["transcript_row_id"] == transcript)
        .unwrap();
    assert!(
        segment["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["message_type"] == "tool"
                    && message["content"]["tool_use_id"] == invocation
                    && message["content"]["is_error"] == false
                    && message["content"]["content"]
                        .as_str()
                        .is_some_and(|content| content.contains(SENTINEL))
            }),
        "missing successful result for {invocation}"
    );
}

async fn assert_dispatch_denied(
    executor: &crate::runtime::traits::ToolRegistryExecutor,
    transcript: &str,
    definition: &phoenix_llm::ToolDefinition,
) {
    use crate::runtime::{deny_gate::DenyGate, traits::ToolExecutor};
    let mut context = crate::coordinator_extensions::tests::context();
    context.conversation_id = transcript.into();
    let call = DenyGate::check(definition.name.clone(), json!({"query": "fixture"}))
        .unwrap()
        .with_input_schema(definition.input_schema.clone());
    let output = executor.execute(call, context).await.unwrap();
    assert!(!output.is_success() && output.output().contains("EUNAVAIL"));
}

#[test]
fn owner_named_chat_journey_through_pinned_native_oauth() {
    const CHILD: &str = "PHOENIX_TEST_NAMED_NATIVE_OAUTH_CHILD";
    const COMPLETE: &str = "named-native-oauth-journey-complete";
    let test = concat!(
        module_path!(),
        "::owner_named_chat_journey_through_pinned_native_oauth"
    );
    let test = test.strip_prefix("phoenix_ide::").unwrap_or(test);
    let Some(home) = std::env::var_os(CHILD) else {
        // Reload reads legacy MCP files as well as the native user config.
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, &home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env("CODEX_HOME", home.join(".codex"))
            .env("PHOENIX_DATA_DIR", home.join(".phoenix-ide"))
            .env("PHOENIX_STATE_DIR", home.join(".phoenix-ide"))
            .env("PHOENIX_DB_PATH", home.join("unused.db"))
            .env("PHOENIX_TMP_DIR", home.join("tmp"))
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .current_dir(&home)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.lines().any(|line| line == COMPLETE), "{stdout}");
        return;
    };
    assert!(std::env::args().any(|arg| arg == test));
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            phoenix_time::timer::timeout(
                Duration::from_secs(60),
                Box::pin(check_named_chat_journey(Path::new(&home))),
            )
            .await
            .expect("named OAuth chat journey completed before deadline");
        });
    println!("\n{COMPLETE}");
}

async fn check_passwordless_review_origin(mut state: AppState, receipt_path: &str) {
    state.password = None;
    let app = crate::api::handlers::create_router(state);
    let inspection_path = format!("/api/mcp/status?ember_grant={SLOT}");
    for path in [receipt_path, inspection_path.as_str()] {
        let direct = || {
            axum::http::Request::get(path)
                .header(header::HOST, "127.0.0.1:32100")
                .extension(ConnectInfo(LOOPBACK_PEER.parse::<SocketAddr>().unwrap()))
        };
        for request in [
            direct().header("sec-fetch-site", "cross-site"),
            direct().header("sec-fetch-site", "same-site"),
            direct().header(header::ORIGIN, "http://127.0.0.1:32101"),
            axum::http::Request::get(path)
                .header(header::HOST, "non-local.example.test:32100")
                .extension(ConnectInfo(LOOPBACK_PEER.parse::<SocketAddr>().unwrap())),
        ] {
            let denied = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
            assert_eq!(denied.headers()[header::CACHE_CONTROL], "no-store");
            if path == receipt_path {
                assert_eq!(denied.headers()[header::REFERRER_POLICY], "no-referrer");
            }
        }
        let admitted = app
            .clone()
            .oneshot(direct().body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(admitted.status(), StatusCode::OK);
    }
}

fn owner_review_request(
    path: &str,
    peer: Option<&str>,
    session: Option<&str>,
    fetch_site: Option<&str>,
) -> axum::http::request::Builder {
    let mut request = axum::http::Request::get(path).header(header::HOST, "localhost:32100");
    if let Some(peer) = peer {
        request = request.extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    if let Some(session) = session {
        request = request.header(header::COOKIE, session);
    }
    if let Some(fetch_site) = fetch_site {
        request = request.header("sec-fetch-site", fetch_site);
    }
    request
}

async fn check_dual_stack_owner_review(state: &AppState, receipt: &str, cookie: &str, grant: &str) {
    let inspection = format!("/api/mcp/status?ember_grant={SLOT}");
    let app = crate::api::handlers::create_router(state.clone());
    let mut cleartext = state.clone();
    Arc::make_mut(&mut cleartext.deployment).tls.enabled = false;
    let cleartext = crate::api::handlers::create_router(cleartext);
    let mut passwordless = state.clone();
    passwordless.password = None;
    let passwordless = crate::api::handlers::create_router(passwordless);

    for path in [receipt, inspection.as_str()] {
        let request =
            |peer, session, fetch_site| owner_review_request(path, peer, session, fetch_site);
        let same_origin = |peer| request(peer, Some(cookie), Some("same-origin"));
        let mapped = || same_origin(Some(MAPPED_LOOPBACK_PEER));
        for peer in [LOOPBACK_PEER, "[::1]:32199", MAPPED_LOOPBACK_PEER] {
            let response = app
                .clone()
                .oneshot(
                    request(Some(peer), Some(cookie), None)
                        .header(header::ORIGIN, "https://localhost:32100")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path} from {peer}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            if path == receipt {
                let text = std::str::from_utf8(&body).unwrap();
                assert!(text.contains(&format!("Saved OAuth grant ID: {grant}</p>")));
            } else {
                assert_eq!(
                    serde_json::from_slice::<Value>(&body).unwrap(),
                    json!({ "status": "review_required", "grant_id": grant })
                );
            }
        }
        let forbidden = StatusCode::FORBIDDEN;
        for (reason, router, request, expected) in [
            (
                "no session",
                &app,
                request(Some(MAPPED_LOOPBACK_PEER), None, Some("same-origin")),
                StatusCode::UNAUTHORIZED,
            ),
            (
                "wrong origin",
                &app,
                request(Some(MAPPED_LOOPBACK_PEER), Some(cookie), None)
                    .header(header::ORIGIN, "https://localhost:32101"),
                forbidden,
            ),
            (
                "cross-site navigation",
                &app,
                request(Some(MAPPED_LOOPBACK_PEER), Some(cookie), Some("cross-site")),
                forbidden,
            ),
            (
                "forwarded",
                &app,
                mapped().header("x-forwarded-for", "127.0.0.1"),
                forbidden,
            ),
            (
                "mapped remote peer",
                &app,
                same_origin(Some("[::ffff:192.0.2.1]:32199")),
                forbidden,
            ),
            (
                "IPv4-compatible but not mapped",
                &app,
                same_origin(Some("[::127.0.0.1]:32199")),
                forbidden,
            ),
            ("missing peer", &app, same_origin(None), forbidden),
            ("cleartext listener", &cleartext, mapped(), forbidden),
            ("passwordless listener", &passwordless, mapped(), forbidden),
        ] {
            let request = request.body(Body::empty()).unwrap();
            let response = (*router).clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected, "{path}: {reason}");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            if path == receipt {
                assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
            }
            let body = to_bytes(response.into_body(), 4096).await.unwrap();
            let body = std::str::from_utf8(&body).unwrap();
            assert!(!body.contains("Saved OAuth grant ID"));
            assert!(!body.contains("grant_id"));
        }
    }
}

async fn assert_disabled_slot_does_not_suggest_sign_in(
    app: &Router,
    db: &crate::db::Database,
    manager: &McpClientManager,
    cookie: &str,
    product: &ProductConversationId,
) {
    let saved = db.get_mcp_oauth_token(SLOT).await.unwrap().unwrap();
    let mut expired = saved.token.clone();
    expired.expires_at = 1;
    assert!(db
        .refresh_mcp_oauth_token(saved.grant_id, &expired)
        .await
        .unwrap());
    let path = format!(
        "/api/mcp/status?consumer_slot={SLOT}&consumer_tool={TOOL}&consumer_product={product}"
    );
    for (disabled, expected) in [
        (false, "access_expired_renewal_unverified"),
        (true, "unavailable"),
    ] {
        if disabled {
            manager.disable_server(SLOT).await;
        }
        let response = app
            .clone()
            .oneshot(
                owner_review_request(
                    &path,
                    Some(LOOPBACK_PEER),
                    Some(cookie),
                    Some("same-origin"),
                )
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let status: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status["status"], expected);
        assert_eq!(status["saved_expiry"], "expired");
    }
    manager.enable_server(SLOT).await;
    assert!(db
        .refresh_mcp_oauth_token(saved.grant_id, &saved.token)
        .await
        .unwrap());
}

async fn assert_passive_consumer_status(
    state: &AppState,
    cookie: &str,
    product: &ProductConversationId,
    grant: &str,
    traffic: &Arc<Mutex<Traffic>>,
) {
    let mut state = state.clone();
    let deployment = Arc::make_mut(&mut state.deployment);
    deployment.bind_address = "[::]:32100".parse().unwrap();
    deployment.tls.enabled = true;
    let db = state.db.clone();
    let manager = state.mcp_manager.clone();
    let app = crate::api::handlers::create_router(state);
    let before = {
        let seen = traffic.lock().unwrap();
        (seen.lists, seen.calls)
    };
    for (tool, consumer, expected) in [
        (TOOL, Some(product), "local_checks_passed"),
        (FORBIDDEN_TOOL, Some(product), "review_access"),
        (FORBIDDEN_TOOL, None, "cached_ordinary_tool_available"),
    ] {
        let mut path = format!("/api/mcp/status?consumer_slot={SLOT}&consumer_tool={tool}");
        if let Some(id) = consumer {
            use std::fmt::Write as _;
            write!(path, "&consumer_product={id}").unwrap();
        }
        let response = app
            .clone()
            .oneshot(
                owner_review_request(
                    &path,
                    Some(LOOPBACK_PEER),
                    Some(cookie),
                    Some("same-origin"),
                )
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let report: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(report["status"], expected);
        assert!(!String::from_utf8_lossy(&bytes).contains(grant));
        assert!(!String::from_utf8_lossy(&bytes).contains(ACCESS));
    }
    assert_disabled_slot_does_not_suggest_sign_in(&app, &db, &manager, cookie, product).await;
    let response = app
        .oneshot(
            owner_review_request(
                &format!("/api/mcp/status?consumer_slot={SLOT}&consumer_tool={TOOL}"),
                Some("192.0.2.7:12345"),
                Some(cookie),
                Some("same-origin"),
            )
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let now = traffic.lock().unwrap();
    assert_eq!(
        (now.lists, now.calls),
        before,
        "status never lists or calls upstream"
    );
}

#[allow(clippy::too_many_lines)]
async fn check_named_chat_journey(anchor: &Path) {
    use crate::coordinator_extensions::{
        ExtensionRoots, ExtensionRuntime, ExtensionSnapshot, PathTrust,
    };
    use crate::named_coordinators::NamedCoordinators;
    use crate::runtime::{traits::ToolExecutor as _, RuntimeManager};

    mode(anchor, 0o700);
    let user_root = anchor.join("phoenix-ide");
    std::fs::create_dir(&user_root).unwrap();
    let (base, traffic, provider_server) = native_oauth_fixture().await;
    let endpoint = format!("{base}/mcp");
    let model = JourneyModel::new();
    let mut state = make_test_state_with_db_and_llm(
        crate::db::Database::open_in_memory().await.unwrap(),
        model.clone(),
    );
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let db = state.db.clone();
    let manager = state.mcp_manager.clone();

    // ---- provision the enabled named Coordinators -----------------------
    // Two enabled products: `helper` receives the pin; `other` proves a
    // different named Coordinator needs its own activation.
    let named_config = || {
        NamedCoordinators::parse(&format!(
            "version = 1\n[coordinators.helper]\nenabled = true\ninstructions = {INSTRUCTIONS:?}\n\
             [coordinators.other]\nenabled = true\ninstructions = 'Other.'"
        ))
        .unwrap()
    };
    named_config()
        .provision(&db, &state.llm_registry)
        .await
        .unwrap();
    let product = db
        .coordinator_product_id_by_name("helper")
        .await
        .unwrap()
        .expect("provisioned helper");
    let other_product = db
        .coordinator_product_id_by_name("other")
        .await
        .unwrap()
        .expect("provisioned other");
    let transcript = db
        .read_coordinator_product_snapshot_by_id(&product, None, 0)
        .await
        .unwrap()
        .aggregate
        .latest_transcript_row_id;

    // ---- native MCP settings: config file, store, redirect base --------
    let native_config = user_root.join("config.toml");
    std::fs::write(
        &native_config,
        format!(
            "version = 1\n[mcp_servers.{SLOT}]\ntype = 'http'\nurl = '{endpoint}'\n\
             oauth = {{clientId = '{CLIENT}', scopes = '{SCOPES}'}}\n"
        ),
    )
    .unwrap();
    let trust = PathTrust::anchored(anchor, vec![anchor.metadata().unwrap().uid()]);
    let read_path = native_config.clone();
    let read_trust = trust.clone();
    manager.set_native_oauth_config_reader(Arc::new(move || {
        let directory = read_trust.resolve_dir(read_path.parent()?).ok()?;
        let contents = read_trust
            .read_file(&directory, "config.toml", 1024 * 1024)
            .ok()?;
        McpClientManager::parse_native_mcp_config(&contents, &read_path).ok()
    }));
    manager.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(
        db.clone(),
    )));
    manager.set_oauth_redirect_base(base.clone());
    assert!(db.get_mcp_oauth_token(SLOT).await.unwrap().is_none());
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert!(matches!(
        manager.status().await[0].state,
        McpConnState::Unauthorized
    ));
    assert!(manager.tool_definitions().await.is_empty());

    // ---- synthetic owner sign-in through the real settings surface -----
    let (status, rows) = send(&state, "GET", "/api/mcp/status", Some(OWNER), None).await;
    assert_eq!(status, StatusCode::OK);
    let authorize = rows[0]["pending_oauth_url"]
        .as_str()
        .expect("owned pending authorization URL")
        .to_owned();
    let authorize = reqwest::Url::parse(&authorize).unwrap();
    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let redirect = browser.get(authorize.clone()).send().await.unwrap();
    assert_eq!(redirect.status(), StatusCode::SEE_OTHER);
    let callback_target = redirect.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .strip_prefix(&base)
        .expect("callback stays on the trusted loopback origin")
        .to_owned();
    let mut https = state.clone();
    let deployment = Arc::make_mut(&mut https.deployment);
    deployment.bind_address = "[::]:32100".parse().unwrap();
    deployment.tls.enabled = true;
    let app = crate::api::handlers::create_router(https.clone());
    let login = app
        .clone()
        .oneshot(
            axum::http::Request::post("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .extension(ConnectInfo(LOOPBACK_PEER.parse::<SocketAddr>().unwrap()))
                .body(Body::from(json!({ "password": OWNER }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let cookie = login.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let callback_request = || {
        axum::http::Request::get(&callback_target)
            .header(header::COOKIE, cookie)
            .header("sec-fetch-site", "cross-site")
            .extension(ConnectInfo(
                MAPPED_LOOPBACK_PEER.parse::<SocketAddr>().unwrap(),
            ))
            .body(Body::empty())
            .unwrap()
    };
    let callback = app.clone().oneshot(callback_request()).await.unwrap();
    assert_eq!(callback.status(), StatusCode::OK);
    assert_eq!(callback.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(callback.headers()[header::REFERRER_POLICY], "no-referrer");
    let callback = String::from_utf8(
        to_bytes(callback.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(!callback.contains("Saved OAuth grant ID"));
    let (_, link) = callback
        .split_once("href=\"/api/mcp/oauth/receipt/")
        .unwrap();
    let (selector, _) = link.split_once('"').unwrap();
    let receipt_path = format!("/api/mcp/oauth/receipt/{selector}");
    check_passwordless_review_origin(state.clone(), &receipt_path).await;
    let receipt = app
        .clone()
        .oneshot(
            axum::http::Request::get(&receipt_path)
                .header(header::COOKIE, cookie)
                .header("sec-fetch-site", "same-origin")
                .extension(ConnectInfo(
                    MAPPED_LOOPBACK_PEER.parse::<SocketAddr>().unwrap(),
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(receipt.status(), StatusCode::OK);
    assert_eq!(receipt.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(receipt.headers()[header::REFERRER_POLICY], "no-referrer");
    let receipt = to_bytes(receipt.into_body(), 4096).await.unwrap();
    let receipt = std::str::from_utf8(&receipt).unwrap();
    for private in [CODE, ACCESS, REFRESH, OWNER, selector] {
        assert!(!receipt.contains(private));
    }
    let replay = app.oneshot(callback_request()).await.unwrap();
    assert_eq!(replay.status(), StatusCode::BAD_REQUEST);
    let replay = to_bytes(replay.into_body(), 4096).await.unwrap();
    assert!(!std::str::from_utf8(&replay)
        .unwrap()
        .contains("/api/mcp/oauth/receipt/"));
    manager.wait_for_servers_settled().await;
    assert!(manager
        .tool_definitions()
        .await
        .iter()
        .any(|(server, tool)| server == SLOT && tool.name == TOOL));

    // ---- owner-only ember_grant inspection yields the grant ID --------
    let (status, inspection) = send(
        &state,
        "GET",
        &format!("/api/mcp/status?ember_grant={SLOT}"),
        Some(OWNER),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{inspection}");
    assert_eq!(inspection["status"], "review_required", "{inspection}");
    let grant = inspection["grant_id"]
        .as_str()
        .expect("opaque grant id")
        .to_owned();
    assert!(receipt.contains(&format!("Saved OAuth grant ID: {grant}</p>")));
    assert!(!callback.contains(&grant));
    assert_ne!(selector, grant);
    assert_eq!(inspection.as_object().unwrap().len(), 2);
    check_dual_stack_owner_review(&https, &receipt_path, cookie, &grant).await;
    let anonymous_after_sign_in = traffic.lock().unwrap().anonymous;
    {
        let traffic = traffic.lock().unwrap();
        assert_eq!(traffic.code_requests, 1, "exactly one code exchange");
        assert!(traffic.lists >= 1, "an authenticated catalog was listed");
        assert_eq!(traffic.calls, 0, "no upstream tool call yet");
    }

    // ---- the operator pin, under the named spelling, user scope only ---
    let policy_file = user_root.join("coordinator-extensions.toml");
    let helper_pin = named_pin(product.as_str(), &endpoint, &grant);
    std::fs::write(&policy_file, format!("version = 1\n{helper_pin}")).unwrap();
    let roots = ExtensionRoots {
        system: None,
        user: Some(user_root.clone()),
    };
    let activate = || {
        ExtensionRuntime::for_provisioned_coordinators(
            &db,
            ExtensionSnapshot::load(&roots, &trust),
            named_config(),
        )
    };
    let helper_only = activate().await.unwrap();
    assert!(helper_only.bind(&product).is_some());
    assert!(helper_only.bind(&other_product).is_none());
    let other_pin = named_pin(other_product.as_str(), &endpoint, &grant);
    std::fs::write(
        policy_file,
        format!("version = 1\n{helper_pin}\n{other_pin}"),
    )
    .unwrap();
    let extensions = activate()
        .await
        .unwrap()
        .with_native_manager(manager.clone());
    assert!(extensions.prepare_named_recovery().await);

    let fresh = extensions.bind(&product).unwrap();
    let [current]: [phoenix_llm::ToolDefinition; 1] =
        fresh.definitions(&HashSet::new()).await.try_into().unwrap();
    assert!(fresh.resolve(&current.name, None).await.is_none());
    assert!(fresh
        .resolve(
            &format!("{SLOT}__{FORBIDDEN_TOOL}"),
            Some(&current.input_schema)
        )
        .await
        .is_none());
    assert_eq!(traffic.lock().unwrap().calls, 0);

    // ---- restart-model: a fresh runtime over the activation snapshot ----
    state.runtime.begin_process_shutdown();
    state.runtime.drain_process_shutdown().await;
    state.runtime = Arc::new(RuntimeManager::new_with_coordinator_extensions(
        db.clone(),
        state.llm_registry.clone(),
        state.message_retriever.clone(),
        state.platform.clone(),
        state.mcp_manager.clone(),
        None,
        &state.runtime_env,
        extensions.clone(),
    ));
    assert!(
        state.runtime.coordinator_extensions_for(&product).is_some(),
        "the rebuilt runtime binds the named activation"
    );
    state.runtime.start_direct_turn_worker().await.unwrap();
    let old_executor =
        state
            .runtime
            .named_executor_for_test(product.clone(), &transcript, "helper");
    let comparison_tools = std::collections::BTreeSet::from([TOOL.into()]);
    let comparison_binding = GrantBinding {
        slot: SLOT,
        resource: &endpoint,
        grant: grant.parse().unwrap(),
    };
    let saved = db.get_mcp_oauth_token(SLOT).await.unwrap().unwrap();
    assert_eq!(saved.grant_id, comparison_binding.grant);
    assert_eq!(saved.token.resource_uri, endpoint);
    let evidence = db
        .mcp_oauth_consent_evidence(SLOT, saved.grant_id)
        .await
        .unwrap()
        .unwrap();
    let comparison_facts = Some(SavedFacts {
        binding: comparison_binding,
        scopes: None,
        scope_evidence: evidence.issued,
        expires_at: Some(saved.token.expires_at),
        renewal_evidence: if saved.token.refresh_target.is_some()
            && saved.token.refresh_token.is_some()
        {
            RenewalEvidence::CredentialAndTargetRecorded
        } else {
            RenewalEvidence::Unverified
        },
    });
    let comparison_review = Some(Review::Named {
        product: product.as_str(),
        reference: ToolReference {
            binding: comparison_binding,
            tools: &comparison_tools,
        },
    });
    let actual_named = old_executor.definitions().await;
    let ordinary = manager.tool_definitions().await;
    for tool in [TOOL, FORBIDDEN_TOOL] {
        let selected = compare(
            Consumer::Named(product.as_str()),
            comparison_review,
            comparison_facts,
            tool,
            phoenix_time::utc_now().timestamp(),
        );
        assert_eq!(selected.saved_expiry, SavedExpiry::NotExpired);
        assert_eq!(
            selected.renewal_evidence,
            RenewalEvidence::CredentialAndTargetRecorded
        );
        assert_eq!(
            selected.review == ReviewComparison::ReferenceMatches,
            actual_named
                .iter()
                .any(|definition| definition.name == format!("{SLOT}__{tool}"))
        );
        assert_eq!(
            compare(Consumer::Ordinary, None, comparison_facts, tool, 0).review,
            ReviewComparison::NotRequiredByIndependentOrdinary
        );
        assert!(ordinary
            .iter()
            .any(|(slot, definition)| slot == SLOT && definition.name == tool));
    }
    let [old_selection]: [phoenix_llm::ToolDefinition; 1] = actual_named.try_into().unwrap();
    let other_head = db
        .read_coordinator_product_snapshot_by_id(&other_product, None, 0)
        .await
        .unwrap()
        .aggregate
        .latest_transcript_row_id;
    let neighbor = state
        .runtime
        .named_executor_for_test(other_product, &other_head, "other");
    let [neighbor_selection]: [phoenix_llm::ToolDefinition; 1] =
        neighbor.definitions().await.try_into().unwrap();
    assert_eq!(neighbor_selection.name, old_selection.name);
    assert_ne!(neighbor_selection.input_schema, old_selection.input_schema);
    assert_dispatch_denied(&neighbor, &other_head, &old_selection).await;
    assert_eq!(traffic.lock().unwrap().calls, 0);

    assert_passive_consumer_status(&state, cookie, &product, &grant, &traffic).await;

    // ---- the owner asks the named Coordinator to use the tool ----------
    owner_chat(
        &state,
        &transcript,
        "Please use the pinned fixture tool now.",
    )
    .await;
    let requests = model.recorded();
    assert!(!requests.is_empty(), "the named model ran");
    let pinned = JourneyModel::pinned_name();
    let advertising = requests
        .iter()
        .find(|request| {
            request
                .tool_availability
                .declarations()
                .iter()
                .any(|tool| tool.name == pinned)
        })
        .expect("the pinned native tool was advertised to the named model");
    let declaration = advertising
        .tool_availability
        .declarations()
        .iter()
        .find(|tool| tool.name == pinned)
        .unwrap();
    assert!(
        declaration
            .input_schema
            .get("x-phoenix-catalog-generation")
            .is_some_and(Value::is_string),
        "the advertised schema is the pinned selection"
    );
    assert!(
        requests.iter().all(|request| request
            .tool_availability
            .declarations()
            .iter()
            .all(|tool| tool.name != format!("{SLOT}__{FORBIDDEN_TOOL}"))),
        "the unlisted tool is never advertised"
    );
    assert!(
        requests.iter().any(|request| request.messages.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(block, phoenix_llm::ContentBlock::ToolResult { content, is_error: false, .. }
                    if content.contains(SENTINEL))
            })
        })),
        "the authenticated upstream result reached the model"
    );
    assert!(
        requests.iter().any(|request| request
            .system
            .iter()
            .any(|part| part.text.contains(INSTRUCTIONS))),
        "the named instructions were applied"
    );
    {
        let traffic = traffic.lock().unwrap();
        assert_eq!(traffic.calls, 1, "exactly one accepted upstream call");
        assert_eq!(traffic.call_bearers, [format!("Bearer {ACCESS}")]);
        assert_eq!(traffic.anonymous, anonymous_after_sign_in);
    }
    let stored = db
        .get_messages(&transcript)
        .await
        .unwrap()
        .iter()
        .map(|message| message.content.to_stored_json())
        .collect::<Vec<_>>();
    assert!(
        stored
            .iter()
            .any(|content| content.to_string().contains(SENTINEL)),
        "the upstream result is persisted in the named transcript"
    );
    let history = super::named_history_url(&product);
    let (status, owner_history) = send(&state, "GET", &history, Some(OWNER), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_history_result(&owner_history, &transcript, 1);

    // ---- the owner asks a follow-up ------------------------------------
    owner_chat(&state, &transcript, "Confirm you are done.").await;
    {
        let traffic = traffic.lock().unwrap();
        assert_eq!(traffic.calls, 1, "the follow-up made no new upstream call");
    }
    let (status, after_follow_up) = send(&state, "GET", &history, Some(OWNER), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(after_follow_up.to_string().contains("Journey done"));

    // ---- continuation to a new head, with re-selection -----------------
    let summary = format!("Pinned journey finished with {SENTINEL}.");
    db.add_message(
        "fixture-handoff",
        &transcript,
        &MessageContent::continuation(summary.clone()),
        None,
        None,
    )
    .await
    .unwrap();
    db.update_conversation_state(
        &transcript,
        &crate::db::ConvState::ContextExhausted {
            summary: summary.clone(),
        },
    )
    .await
    .unwrap();
    let opening = crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
        phoenix_workflow::ClientTurnKey::new(format!(
            "automatic-continuation-{transcript}-fixture"
        ))
        .unwrap(),
        summary,
    );
    let (crate::db::ContinueOutcome::Created(successor), _) = db
        .continue_conversation_with_intent(&transcript, opening)
        .await
        .unwrap()
    else {
        panic!("expected a continuation successor");
    };
    {
        let events = state.runtime.subscribe(&successor.id).await.unwrap();
        let (status, retried) = send(
            &state,
            "POST",
            &format!("/api/conversations/{transcript}/retry-continuation-opening"),
            Some(OWNER),
            Some(&json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{retried}");
        assert_eq!(retried["status"], "already_exists");
        wait_for_named_turn(&state, &successor.id, events).await;
    }
    assert_eq!(
        model.tool_calls.load(Ordering::Relaxed),
        2,
        "the tool was re-selected at the new head"
    );
    {
        let traffic = traffic.lock().unwrap();
        assert_eq!(
            traffic.calls, 2,
            "the new head made one more authenticated call"
        );
        assert_eq!(traffic.call_bearers.len(), 2);
        assert!(traffic
            .call_bearers
            .iter()
            .all(|bearer| bearer == &format!("Bearer {ACCESS}")));
        assert_eq!(traffic.anonymous, anonymous_after_sign_in);
    }
    assert!(
        db.get_messages(&successor.id)
            .await
            .unwrap()
            .iter()
            .any(|message| message
                .content
                .to_stored_json()
                .to_string()
                .contains(SENTINEL)),
        "the continuation transcript carries the traced result"
    );
    let (status, continued_history) = send(&state, "GET", &history, Some(OWNER), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_history_result(&continued_history, &transcript, 1);
    assert_history_result(&continued_history, &successor.id, 2);
    assert_dispatch_denied(&old_executor, &transcript, &old_selection).await;
    let successor_executor =
        state
            .runtime
            .named_executor_for_test(product.clone(), &successor.id, "helper");
    let [successor_selection]: [phoenix_llm::ToolDefinition; 1] =
        successor_executor.definitions().await.try_into().unwrap();
    assert_eq!(successor_selection.name, old_selection.name);
    assert_ne!(successor_selection.input_schema, old_selection.input_schema);
    assert_dispatch_denied(&successor_executor, &successor.id, &old_selection).await;
    assert_eq!(
        traffic.lock().unwrap().calls,
        2,
        "a predecessor's selection must not call upstream from either head"
    );
    let (status, resolved) =
        send(&state, "GET", "/api/coordinators/helper", Some(OWNER), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resolved["product_conversation_id"], product.as_str());
    assert_eq!(resolved["writable_transcript_row_id"], successor.id);
    assert_eq!(resolved["history_url"], history);
    let (status, rejected) = send(
        &state,
        "POST",
        &format!("/api/conversations/{transcript}/chat"),
        Some(OWNER),
        Some(&json!({
            "text": "Do not run on this retired head.",
            "message_id": uuid::Uuid::new_v4().to_string(),
            "expansion_policy": "literal_text",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(rejected["error_type"], "stale_head");

    // ---- owner-only history; generic access stays closed ---------------
    assert_eq!(
        send(&state, "GET", &history, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let mut passwordless = state.clone();
    passwordless.password = None;
    for path in [
        format!("/api/conversations/{}/messages/latest", successor.id),
        format!("/api/conversations/{}/stream", successor.id),
    ] {
        assert_eq!(
            send(&passwordless, "GET", &path, None, None).await.0,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }

    // ---- typed reads and global search do not export the result --------
    let reader = crate::api::global_read::GlobalReadService::new(
        db.clone(),
        state.message_retriever.clone(),
    );
    assert!(reader
        .resolve_message_target(&format!("@transcript:{}", successor.id))
        .await
        .is_err());
    assert!(reader
        .resolve_message_target(&format!("@conv:{product}"))
        .await
        .is_err());
    assert!(reader
        .read_conversation(&format!("@transcript:{}", successor.id), 0)
        .await
        .unwrap()
        .contains(SENTINEL));

    // The FTS index is reconciled directly, so the search assertions are
    // not vacuous: an ordinary conversation that legitimately holds the
    // sentinel is found, while neither named transcript is.
    db.create_conversation(
        "ordinary-control",
        "ordinary-control",
        "/tmp",
        true,
        None,
        None,
    )
    .await
    .unwrap();
    db.add_message(
        "control-message",
        "ordinary-control",
        &MessageContent::User(UserContent::new(format!("control hit {SENTINEL}"))),
        None,
        None,
    )
    .await
    .unwrap();
    let retriever = db.fts_retriever();
    retriever
        .reconcile_message("control-message")
        .await
        .unwrap();
    for transcript_row in [&transcript, &successor.id] {
        for message in db.get_messages(transcript_row).await.unwrap() {
            if message
                .content
                .to_stored_json()
                .to_string()
                .contains(SENTINEL)
            {
                retriever
                    .reconcile_message(&message.message_id)
                    .await
                    .unwrap();
            }
        }
    }
    let hits = retriever
        .retrieve(
            phoenix_db::retrieval::RetrievalRequest::palette_conversation_search(SENTINEL, 50),
        )
        .await
        .unwrap();
    assert!(
        hits.iter()
            .any(|hit| hit.conversation_id == "ordinary-control"),
        "the control hit proves the search is live"
    );
    assert!(
        !hits
            .iter()
            .any(|hit| hit.conversation_id == transcript || hit.conversation_id == successor.id),
        "global search never exports the named transcript"
    );
    let eligible = db.list_conversation_search_ids().await.unwrap();
    assert!(eligible.contains(&"ordinary-control".to_owned()));
    assert!(!eligible
        .iter()
        .any(|id| id == &transcript || id == &successor.id));

    let retained = fresh
        .resolve(&current.name, Some(&current.input_schema))
        .await
        .unwrap();
    db.delete_mcp_oauth_token(SLOT).await.unwrap();
    assert!(fresh.definitions(&HashSet::new()).await.is_empty());
    assert!(!retained
        .run(
            json!({"query": "must not dispatch"}),
            crate::coordinator_extensions::tests::context()
        )
        .await
        .is_success());
    assert_eq!(
        traffic.lock().unwrap().calls,
        2,
        "a removed grant must not dispatch"
    );

    // ---- shutdown -------------------------------------------------------
    state.runtime.begin_process_shutdown();
    state.runtime.drain_process_shutdown().await;
    manager.shutdown().await;
    provider_server.abort();
}
