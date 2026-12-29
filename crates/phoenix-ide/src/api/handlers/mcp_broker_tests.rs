use super::{create_router, hard_delete_cascade_tests::make_test_state, AppState};
use axum::{
    body::{to_bytes, Body},
    extract::{ConnectInfo, Query},
    http::{header, HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Form, Json, Router,
};
use phoenix_core::domain::instance_identity::OwnerPassword;
use phoenix_db::{Database, McpOAuthGrantId, McpOAuthTokenWrite, NativeOAuthGrantCandidate};
use phoenix_mcp::{HttpAuth, McpClientManager, McpServerConfig};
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
use tokio::sync::oneshot;
use tower::ServiceExt;

const OWNER: &str = "fixture-owner-password";
const ROUTE: &str = "/api/mcp/status?broker_grant=fixture-slot";
const BROKER_ENDPOINT: &str = "https://127.0.0.1:0/mcp?resource=fixture";
const EMBER_ROUTE: &str = "/api/mcp/status?ember_grant=fixture-slot";
const LOOPBACK: &str = "127.0.0.1:32001";

async fn request(
    app: &Router,
    route: &str,
    auth: Option<&str>,
    peer: Option<&str>,
    forwarding_header: Option<&str>,
) -> Response {
    let mut request = Request::builder().uri(route);
    if let Some(auth) = auth {
        request = request.header(header::AUTHORIZATION, format!("Bearer {auth}"));
    }
    if let Some(peer) = peer {
        request = request.extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    if let Some(name) = forwarding_header {
        request = request.header(name, "for=127.0.0.1");
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
}

async fn broker_inspection_state() -> AppState {
    let mut state = make_test_state().await;
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    // Populate the manager's definition without a reachable upstream.
    state
        .mcp_manager
        .reload_with_configs(vec![(
            "fixture-slot".into(),
            McpServerConfig::Http {
                url: BROKER_ENDPOINT.into(),
                headers: HashMap::new(),
                auth: HttpAuth::None,
                tool_call_timeout: Duration::from_secs(1),
            },
        )])
        .await;
    state
}

async fn save_broker_grant(db: &Database, scopes: String) -> McpOAuthGrantId {
    db.replace_mcp_oauth_token(&McpOAuthTokenWrite {
        consent_request: None,
        scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
        refresh_target: None,
        server_name: "fixture-slot".into(),
        resource_uri: BROKER_ENDPOINT.into(),
        scopes,
        access_token: "fixture-access-secret-not-inspected".into(),
        refresh_token: Some("fixture-refresh-secret-not-inspected".into()),
        expires_at: i64::MAX,
        loopback_registration_id: None,
        gmail_desktop_binding: None,
    })
    .await
    .unwrap()
}

async fn broker_projection(app: &Router) -> Value {
    let response = request(app, ROUTE, Some(OWNER), Some(LOOPBACK), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    body(response).await
}

#[tokio::test]
async fn broker_grant_inspection_is_exact_local_owner_status_not_consumer_authority() {
    let state = broker_inspection_state().await;
    let manager = state.mcp_manager.clone();
    let db = state.db.clone();
    let mut scopes = vec!["calendar.events.delete".to_owned()];
    scopes.extend((0..62).map(|index| format!("calendar.read.{index:02}")));
    scopes.push(format!("calendar.write.{}", "x".repeat(128)));
    let grant = save_broker_grant(&db, scopes.join(" ")).await;
    let app = create_router(state);
    assert_eq!(
        broker_projection(&app).await,
        json!({
            "status":"review_required", "reason":"verify_account_scopes_and_tools",
            "grant_id":grant, "granted_scopes":scopes
        })
    );
    for (auth, peer, forwarded, expected) in [
        (None, Some(LOOPBACK), None, StatusCode::UNAUTHORIZED),
        (
            Some("0101010101010101010101010101010101010101010101010101010101010101"),
            Some(LOOPBACK),
            None,
            StatusCode::UNAUTHORIZED,
        ),
        (Some(OWNER), None, None, StatusCode::FORBIDDEN),
        (
            Some(OWNER),
            Some("192.0.2.1:32001"),
            Some("x-forwarded-for"),
            StatusCode::FORBIDDEN,
        ),
        (
            Some(OWNER),
            Some(LOOPBACK),
            Some("x-forwarded-for"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        assert_eq!(
            request(&app, ROUTE, auth, peer, forwarded).await.status(),
            expected
        );
    }
    assert_eq!(
        request(
            &app,
            "/api/mcp/status?broker_grant=",
            Some(OWNER),
            Some(LOOPBACK),
            None
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(&app, "/api/mcp/status", None, Some(LOOPBACK), None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let plain = body(request(&app, "/api/mcp/status", Some(OWNER), None, None).await).await;
    assert!(plain.is_array());
    assert!(!plain.to_string().contains(&grant.to_string()));
    sqlx::query("UPDATE mcp_oauth_tokens SET broker_rotation_state = 1 WHERE server_name = ?")
        .bind("fixture-slot")
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(
        broker_projection(&app).await,
        json!({"status":"not_eligible", "reason":"rotation_pending"})
    );
    db.disable_mcp_server("fixture-slot").await.unwrap();
    assert_eq!(
        broker_projection(&app).await,
        json!({"status":"not_eligible", "reason":"disabled"})
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn broker_grant_inspection_distinguishes_oversized_invalid_and_missing_scopes() {
    let state = broker_inspection_state().await;
    let manager = state.mcp_manager.clone();
    let db = state.db.clone();
    let app = create_router(state);
    let suffix = "x".repeat(44);
    let oversized = (0..256)
        .map(|index| format!("fixture-private-scope-{index:03}.{suffix}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(oversized.len() > 16 * 1024);
    for (scopes, reason) in [
        (oversized, "scope_metadata_too_large"),
        (
            "calendar.read fixture\"invalid-scope".into(),
            "scope_metadata_invalid",
        ),
        (String::new(), "scopes_missing"),
    ] {
        save_broker_grant(&db, scopes).await;
        assert_eq!(
            broker_projection(&app).await,
            json!({"status":"not_eligible", "reason":reason})
        );
    }
    manager.shutdown().await;
}

#[tokio::test]
async fn broker_grant_inspection_reports_metadata_query_failure_without_details() {
    let state = broker_inspection_state().await;
    let manager = state.mcp_manager.clone();
    let db = state.db.clone();
    save_broker_grant(&db, "calendar.read".into()).await;
    let app = create_router(state);
    assert_eq!(broker_projection(&app).await["status"], "review_required");

    sqlx::query("ALTER TABLE mcp_oauth_tokens RENAME TO fixture_unavailable_tokens")
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(
        broker_projection(&app).await,
        json!({"status":"not_eligible", "reason":"metadata_unavailable"})
    );
    manager.shutdown().await;
}

#[tokio::test]
async fn ember_grant_inspection_denies_nonlocal_or_unauthenticated_requests_without_caching() {
    let mut state = make_test_state().await;
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let app = create_router(state);
    for (auth, peer, forwarding_header, expected) in [
        (None, Some(LOOPBACK), None, StatusCode::UNAUTHORIZED),
        (
            Some("invalid-owner"),
            Some(LOOPBACK),
            None,
            StatusCode::UNAUTHORIZED,
        ),
        (Some(OWNER), None, None, StatusCode::FORBIDDEN),
        (
            Some(OWNER),
            Some("192.0.2.1:32001"),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            Some(OWNER),
            Some("192.0.2.1:32001"),
            Some("x-forwarded-for"),
            StatusCode::FORBIDDEN,
        ),
        (
            Some(OWNER),
            Some(LOOPBACK),
            Some("x-forwarded-for"),
            StatusCode::FORBIDDEN,
        ),
        (
            Some(OWNER),
            Some(LOOPBACK),
            Some("forwarded"),
            StatusCode::FORBIDDEN,
        ),
        (
            Some(OWNER),
            Some(LOOPBACK),
            Some("x-forwarded-proto"),
            StatusCode::FORBIDDEN,
        ),
        (
            Some(OWNER),
            Some(LOOPBACK),
            Some("x-real-ip"),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = request(&app, EMBER_ROUTE, auth, peer, forwarding_header).await;
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
}

#[tokio::test]
async fn ember_grant_inspection_rejects_invalid_or_ambiguous_slots_without_caching() {
    let mut state = make_test_state().await;
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let app = create_router(state);
    let overlong = format!("/api/mcp/status?ember_grant={}", "x".repeat(257));
    for route in [
        "/api/mcp/status?ember_grant=",
        "/api/mcp/status?ember_grant=embedded%00control",
        "/api/mcp/status?ember_grant=fixture%ZZslot",
        "/api/mcp/status?ember_grant=fixture%FFslot",
        "/api/mcp/status?ember_grant=fixture_slot",
        "/api/mcp/status?ember_grant=fixture-slot&unexpected=1",
        overlong.as_str(),
        "/api/mcp/status?ember_grant=fixture-slot&broker_grant=fixture-slot",
        "/api/mcp/status?ember_grant=fixture-slot&ember%5Fgrant=other-slot",
        "/api/mcp/status?broker_grant=fixture-slot&broker_grant=other-slot",
    ] {
        let response = request(&app, route, Some(OWNER), Some(LOOPBACK), None).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{route}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
}

async fn ember_projection(app: &Router, route: &str) -> Value {
    let response = request(app, route, Some(OWNER), Some(LOOPBACK), None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    body(response).await
}

fn not_eligible() -> Value {
    json!({"status": "not_eligible", "reason": "native_oauth_grant_unavailable"})
}

const NATIVE_SLOT: &str = "native-oauth-fixture";
const NATIVE_ROUTE: &str = "/api/mcp/status?ember_grant=native%2Doauth%2Dfixture";
const CODE: &str = "fixture-authorization-code-private";
const STEP_UP_CODE: &str = "fixture-step-up-code-private";
const STEP_UP_ACCESS: &str = "fixture-step-up-access-private";
const STEP_UP_REFRESH: &str = "fixture-step-up-refresh-private";
const STEP_UP_SCOPE: &str = "example.extra";
const DENIAL_DETAIL: &str = "synthetic-callback-denial-detail-marker";
const ACCESS: &str = "fixture-access-token-private";
const ROTATED_ACCESS: &str = "fixture-rotated-access-token-private";
const LIST_REFRESH_ACCESS: &str = "fixture-list-refresh-access-token-private";
const LIST_RETRY_ACCESS: &str = "fixture-list-retry-access-token-private";
const LIST_RETRY_REFRESH: &str = "fixture-list-retry-refresh-token-private";
const INITIAL_STREAM_ACCESS: &str = "fixture-initial-stream-access-private";
const INITIAL_STREAM_REFRESH: &str = "fixture-initial-stream-refresh-private";
const ISSUER_MARKER: &str = "fixture-provider-issuer-marker";
const CLIENT_ID: &str = "fixture-public-client";
const STREAM_REFRESH_ACCESS: &str = "fixture-stream-refresh-access-private";
const STREAM_REFRESH: &str = "fixture-stream-refresh-token-private";
const RPC_ERROR_MESSAGE: &str = "synthetic-provider-error-marker";
const RPC_ERROR_DATA: &str = "synthetic-provider-error-data-marker";
const NOTIFICATION_DETAIL: &str = "synthetic-provider-notification-detail-marker";
const REFRESH: &str = "fixture-refresh-token-private";
const ROTATED_REFRESH: &str = "fixture-rotated-refresh-token-private";
const LIST_REFRESH: &str = "fixture-list-refresh-token-private";

#[derive(Default)]
struct FixtureTraffic {
    mcp_posts: AtomicUsize,
    expired_lists: AtomicUsize,
    ordinary_gets: AtomicUsize,
    release_ordinary_get: tokio::sync::Notify,
    ordinary_get_retried: tokio::sync::Notify,
    reject_get_on: AtomicUsize,
    release_get: tokio::sync::Notify,
    recovered_get: tokio::sync::Notify,
    bound_refresh_started: tokio::sync::Notify,
    release_bound_refresh: tokio::sync::Notify,
    list_retry_started: tokio::sync::Notify,
    release_list_retry: tokio::sync::Notify,
    list_refresh_handshakes: AtomicUsize,
    next_tool_reply: Mutex<Option<HeldToolReply>>,
    calls: AtomicUsize,
    lists: AtomicUsize,
    sessions: AtomicUsize,
    initialized: AtomicUsize,
    expired_list_session: AtomicUsize,
    metadata: AtomicUsize,
    step_up: AtomicBool,
    step_up_issued: AtomicBool,
    anonymous_catalog: AtomicBool,
}

struct HeldToolReply {
    received: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

impl FixtureTraffic {
    fn hold_next_tool_reply(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (received, arrived) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        assert!(self
            .next_tool_reply
            .lock()
            .unwrap()
            .replace(HeldToolReply { received, release })
            .is_none());
        (arrived, resume)
    }
}

#[allow(clippy::too_many_lines)]
async fn oauth_fixture(
    traffic: Arc<FixtureTraffic>,
    refreshes: Arc<AtomicUsize>,
    reject_original: Arc<AtomicBool>,
    reject_list_original: Arc<AtomicBool>,
) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let issuer = format!("{base}/{ISSUER_MARKER}");
    let metadata = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{base}/authorize"),
        "token_endpoint": format!("{base}/token"),
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
    });
    let resource = json!({
        "resource": format!("{base}/mcp"),
        "authorization_servers": [issuer],
    });
    let code_verifier = Arc::new(Mutex::new(Vec::new()));
    let seen_verifier = Arc::clone(&code_verifier);
    let issued_refreshes = refreshes.clone();
    let metadata_traffic = Arc::clone(&traffic);
    let stream_traffic = Arc::clone(&traffic);
    let token_traffic = Arc::clone(&traffic);
    let router = Router::new()
        .route(
            &format!("/.well-known/oauth-authorization-server/{ISSUER_MARKER}"),
            get(move || {
                metadata_traffic.metadata.fetch_add(1, Ordering::Relaxed);
                std::future::ready(Json(metadata.clone()))
            }),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(move || std::future::ready(Json(resource.clone()))),
        )
        .route(
            "/authorize",
            get(move |Query(params): Query<HashMap<String, String>>| {
                assert_eq!(params["code_challenge_method"], "S256");
                assert!(!params["code_challenge"].is_empty());
                let mut callback = reqwest::Url::parse(&params["redirect_uri"]).unwrap();
                let code = if params["scope"]
                    .split_whitespace()
                    .any(|s| s == STEP_UP_SCOPE)
                {
                    STEP_UP_CODE
                } else {
                    CODE
                };
                callback
                    .query_pairs_mut()
                    .append_pair("state", &params["state"])
                    .append_pair("code", code)
                    .append_pair("iss", &issuer);
                std::future::ready(axum::response::Redirect::to(callback.as_str()))
            }),
        )
        .route(
            "/token",
            post(move |Form(form): Form<HashMap<String, String>>| {
                assert_eq!(form["client_id"], CLIENT_ID);
                let token_traffic = Arc::clone(&token_traffic);
                let (access, refresh) = match form["grant_type"].as_str() {
                    "authorization_code" => {
                        assert!(!form["code_verifier"].is_empty());
                        seen_verifier
                            .lock()
                            .unwrap()
                            .push(form["code_verifier"].clone());
                        match form["code"].as_str() {
                            CODE => (ACCESS, REFRESH),
                            STEP_UP_CODE => {
                                assert!(token_traffic.step_up.load(Ordering::Relaxed));
                                assert!(!token_traffic.step_up_issued.swap(true, Ordering::AcqRel));
                                (STEP_UP_ACCESS, STEP_UP_REFRESH)
                            }
                            other => panic!("unexpected fixture authorization code: {other}"),
                        }
                    }
                    "refresh_token" => match issued_refreshes.fetch_add(1, Ordering::Relaxed) {
                        0 => {
                            assert_eq!(form["refresh_token"], REFRESH);
                            (INITIAL_STREAM_ACCESS, INITIAL_STREAM_REFRESH)
                        }
                        1 => {
                            assert_eq!(form["refresh_token"], INITIAL_STREAM_REFRESH);
                            (ROTATED_ACCESS, ROTATED_REFRESH)
                        }
                        2 => {
                            assert_eq!(form["refresh_token"], ROTATED_REFRESH);
                            (LIST_REFRESH_ACCESS, LIST_REFRESH)
                        }
                        3 => {
                            assert_eq!(form["refresh_token"], LIST_REFRESH);
                            (LIST_RETRY_ACCESS, LIST_RETRY_REFRESH)
                        }
                        4 => {
                            assert_eq!(form["refresh_token"], LIST_RETRY_REFRESH);
                            (STREAM_REFRESH_ACCESS, STREAM_REFRESH)
                        }
                        _ => panic!("unexpected repeated fixture refresh"),
                    },
                    other => panic!("unexpected fixture grant type: {other}"),
                };
                async move {
                    let hold = match access {
                        ROTATED_ACCESS => Some((
                            &token_traffic.bound_refresh_started,
                            &token_traffic.release_bound_refresh,
                        )),
                        LIST_RETRY_ACCESS => Some((
                            &token_traffic.list_retry_started,
                            &token_traffic.release_list_retry,
                        )),
                        _ => None,
                    };
                    if let Some((started, release)) = hold {
                        started.notify_one();
                        release.notified().await;
                    }
                    let expires_in = if access == LIST_REFRESH_ACCESS {
                        3
                    } else {
                        3600
                    };
                    let scope = if access == STEP_UP_ACCESS {
                        "example.read example.extra"
                    } else {
                        "example.read"
                    };
                    Json(json!({
                        "access_token": access, "refresh_token": refresh,
                        "token_type": "Bearer", "expires_in": expires_in, "scope": scope
                    }))
                }
            }),
        )
        .route(
            "/mcp",
            post(move |headers, body: Json<Value>| {
                let held = if body["method"] == "tools/call" {
                    traffic.next_tool_reply.lock().unwrap().take()
                } else {
                    None
                };
                let response = fixture_mcp(
                    &headers,
                    body,
                    &traffic,
                    refreshes.load(Ordering::Relaxed),
                    reject_original.load(Ordering::Relaxed),
                    reject_list_original.load(Ordering::Relaxed),
                );
                async move {
                    if let Some(held) = held {
                        let _ = held.received.send(());
                        let _ = held.release.await;
                    }
                    response
                }
            })
            .get(move |headers| fixture_stream(headers, Arc::clone(&stream_traffic))),
        )
        .route("/bad-mcp", post(fixture_handshake_error));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, code_verifier, server)
}

async fn fixture_stream(headers: HeaderMap, traffic: Arc<FixtureTraffic>) -> StatusCode {
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let bearer =
        header(header::AUTHORIZATION.as_str()).and_then(|value| value.strip_prefix("Bearer "));
    if bearer == Some(ACCESS) && header("mcp-session-id") == Some("fixture-session-2") {
        if traffic.ordinary_gets.fetch_add(1, Ordering::Relaxed) == 0 {
            traffic.release_ordinary_get.notified().await;
            return StatusCode::UNAUTHORIZED;
        }
        traffic.ordinary_get_retried.notify_one();
        return StatusCode::METHOD_NOT_ALLOWED;
    }
    let target = traffic.reject_get_on.load(Ordering::Relaxed);
    if target == 0 {
        return StatusCode::METHOD_NOT_ALLOWED;
    }
    let session = |n| format!("fixture-session-{n}");
    match bearer {
        Some(LIST_RETRY_ACCESS) if header("mcp-session-id") == Some(session(target).as_str()) => {
            assert_eq!(traffic.initialized.load(Ordering::Relaxed), target);
            traffic.release_get.notified().await;
            StatusCode::UNAUTHORIZED
        }
        Some(STREAM_REFRESH_ACCESS)
            if header("mcp-session-id") == Some(session(target + 1).as_str()) =>
        {
            assert_eq!(traffic.initialized.load(Ordering::Relaxed), target + 1);
            traffic.recovered_get.notify_one();
            StatusCode::METHOD_NOT_ALLOWED
        }
        _ => StatusCode::METHOD_NOT_ALLOWED,
    }
}

fn fixture_mcp(
    headers: &HeaderMap,
    Json(message): Json<Value>,
    traffic: &FixtureTraffic,
    refreshes: usize,
    reject_original: bool,
    reject_rotated_list: bool,
) -> Response {
    traffic.mcp_posts.fetch_add(1, Ordering::Relaxed);
    match message["method"].as_str() {
        Some("tools/call") => {
            traffic.calls.fetch_add(1, Ordering::Relaxed);
        }
        Some("tools/list") => {
            traffic.lists.fetch_add(1, Ordering::Relaxed);
        }
        _ => {}
    }
    let required = match refreshes {
        0 => Some(ACCESS),
        1 if !reject_original => Some(INITIAL_STREAM_ACCESS),
        2 => Some(ROTATED_ACCESS),
        3 => Some(LIST_REFRESH_ACCESS),
        4 => Some(LIST_RETRY_ACCESS),
        5 if traffic.step_up_issued.load(Ordering::Acquire) => Some(STEP_UP_ACCESS),
        5 => Some(STREAM_REFRESH_ACCESS),
        _ => None,
    };
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let incoming_session = headers
        .get("mcp-session-id")
        .and_then(|id| id.to_str().ok());
    if message["method"] == "initialize" {
        assert_eq!(incoming_session, None);
        if bearer == Some(LIST_REFRESH_ACCESS) {
            return if traffic
                .list_refresh_handshakes
                .fetch_add(1, Ordering::Relaxed)
                == 0
            {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::RETRY_AFTER, "8")],
                )
                    .into_response()
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            };
        }
    } else {
        let session_count = traffic.sessions.load(Ordering::Relaxed);
        let session = format!("fixture-session-{session_count}");
        assert_eq!(incoming_session, Some(session.as_str()));
        if message["method"] != "notifications/initialized" {
            assert_eq!(traffic.initialized.load(Ordering::Relaxed), session_count);
        }
    }
    if bearer.is_none()
        && traffic.anonymous_catalog.load(Ordering::Relaxed)
        && message["method"] != "tools/call"
    {
        return fixture_mcp_reply(&message, traffic, false);
    }
    if traffic.step_up.load(Ordering::Relaxed)
        && bearer == Some(STREAM_REFRESH_ACCESS)
        && message["method"] == "tools/call"
    {
        return (
            StatusCode::FORBIDDEN,
            [(
                header::WWW_AUTHENTICATE,
                "Bearer error=\"insufficient_scope\", scope=\"example.extra\"",
            )],
            RPC_ERROR_MESSAGE,
        )
            .into_response();
    }
    if required.is_none()
        || bearer != required
        || (reject_rotated_list
            && bearer == Some(ROTATED_ACCESS)
            && message["method"] == "tools/list")
    {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            RPC_ERROR_MESSAGE,
        )
            .into_response();
    }
    let expires_on_list = incoming_session.is_some()
        && traffic.expired_list_session.load(Ordering::Relaxed)
            == traffic.sessions.load(Ordering::Relaxed);
    if expires_on_list && message["method"] == "tools/list" {
        traffic.expired_lists.fetch_add(1, Ordering::Relaxed);
        return StatusCode::NOT_FOUND.into_response();
    }
    fixture_mcp_reply(&message, traffic, reject_rotated_list || expires_on_list)
}

fn fixture_mcp_reply(
    message: &Value,
    traffic: &FixtureTraffic,
    notify_list_change: bool,
) -> Response {
    if message["method"] == "initialize" {
        let session_count = traffic.sessions.fetch_add(1, Ordering::Relaxed) + 1;
        let session = format!("fixture-session-{session_count}");
        return (
            [("mcp-session-id", session)],
            Json(json!({"jsonrpc": "2.0", "id": message["id"],
                "result": {"protocolVersion": "2025-03-26", "capabilities": {}}})),
        )
            .into_response();
    }
    let result = match message["method"].as_str() {
        Some("notifications/initialized") => {
            let completed = traffic.initialized.fetch_add(1, Ordering::Relaxed) + 1;
            assert_eq!(completed, traffic.sessions.load(Ordering::Relaxed));
            return StatusCode::ACCEPTED.into_response();
        }
        Some("tools/list") => json!({"tools": [
            {"name": "example_read", "inputSchema": {"type": "object"}},
            {"name": "example_write", "inputSchema": {"type": "object"}},
        ]}),
        Some("tools/call") => {
            assert_eq!(message["params"]["name"], "example_read");
            json!({"content": [{"type": "text", "text": "fixture-result"}]})
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
    if notify_list_change && message["method"] == "tools/call" {
        let notification = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
        let ignored = json!({"jsonrpc": "2.0", "method": NOTIFICATION_DETAIL});
        return (
            [(header::CONTENT_TYPE, "text/event-stream")],
            format!("data: {ignored}\n\ndata: {notification}\n\ndata: {reply}\n\n"),
        )
            .into_response();
    }
    Json(reply).into_response()
}

async fn fixture_handshake_error(Json(message): Json<Value>) -> Response {
    assert_eq!(message["method"], "initialize");
    Json(json!({
        "jsonrpc": "2.0",
        "id": message["id"],
        "error": {"code": -32000, "message": RPC_ERROR_MESSAGE, "data": {"echo": RPC_ERROR_DATA}}
    }))
    .into_response()
}

#[derive(Clone, Default)]
struct CapturedLogs {
    bytes: Arc<Mutex<Vec<u8>>>,
    reload_waiting: Arc<tokio::sync::Notify>,
    native_call_interrupted: Arc<tokio::sync::Notify>,
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        const RELOAD_WAIT_TARGET: &[u8] = br#""target":"phoenix_mcp::reload_slot_wait""#;
        const INTERRUPTED_TARGET: &[u8] = br#""target":"phoenix_mcp::native_call_interrupted""#;
        self.bytes.lock().unwrap().extend_from_slice(bytes);
        if bytes
            .windows(RELOAD_WAIT_TARGET.len())
            .any(|window| window == RELOAD_WAIT_TARGET)
        {
            self.reload_waiting.notify_waiters();
        }
        if bytes
            .windows(INTERRUPTED_TARGET.len())
            .any(|window| window == INTERRUPTED_TARGET)
        {
            self.native_call_interrupted.notify_one();
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn ember_grant_inspection_returns_only_the_authoritative_native_slot_without_activation_or_broker()
{
    const CHILD: &str = "PHOENIX_TEST_EMBER_NATIVE_OAUTH_CHILD";
    const COMPLETE: &str = "native-oauth-inspection-fixture-complete";
    let test = concat!(
        module_path!(),
        "::ember_grant_inspection_returns_only_the_authoritative_native_slot_without_activation_or_broker"
    );
    let test = test.strip_prefix("phoenix_ide::").unwrap_or(test);
    let Some(home) = std::env::var_os(CHILD) else {
        // Ordinary reload also reads the legacy MCP files under HOME and cwd.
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
                Duration::from_secs(45),
                Box::pin(check_native_oauth_projection(Path::new(&home))),
            )
            .await
            .expect("synthetic native OAuth inspection completed before deadline");
        });
    println!("\n{COMPLETE}");
}

async fn check_native_preflight_budget(
    db: &phoenix_db::Database,
    tool: &dyn crate::tools::Tool,
    traffic: &FixtureTraffic,
) {
    assert_eq!(db.pool().options().get_max_connections(), 1);
    let posts = traffic.mcp_posts.load(Ordering::Relaxed);
    let connection = db.pool().acquire().await.unwrap();

    let context = crate::coordinator_extensions::tests::context();
    let cancel = context.cancel.clone();
    let call = tool.run(json!({}), context);
    tokio::pin!(call);
    tokio::select! {
        biased;
        _ = &mut call => panic!("grant preflight must wait for the held connection"),
        () = std::future::ready(()) => cancel.cancel(),
    }
    let cancelled = phoenix_time::timer::timeout(Duration::from_secs(2), call)
        .await
        .expect("preflight must observe cancellation while the connection is held");
    assert!(!cancelled.is_success());
    assert_eq!(
        cancelled.output(),
        "MCP tool call cancelled during preflight"
    );

    let call = tool.run(json!({}), crate::coordinator_extensions::tests::context());
    let timed_out = phoenix_time::timer::timeout(Duration::from_secs(8), call)
        .await
        .expect("preflight must honor the tool deadline while the connection is held");
    assert!(!timed_out.is_success());
    assert_eq!(
        timed_out.output(),
        "MCP tool call timed out during preflight"
    );
    assert_eq!(traffic.mcp_posts.load(Ordering::Relaxed), posts);
    drop(connection);
}

#[allow(clippy::too_many_lines)]
async fn check_native_oauth_projection(home: &Path) {
    let logs = CapturedLogs::default();
    let writer = logs.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .json()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .finish(),
    )
    .unwrap();
    let traffic = Arc::new(FixtureTraffic::default());
    let refreshes = Arc::new(AtomicUsize::new(0));
    let reject_original = Arc::new(AtomicBool::new(false));
    let reject_list_original = Arc::new(AtomicBool::new(false));
    let (base, code_verifier, server) = oauth_fixture(
        traffic.clone(),
        refreshes.clone(),
        reject_original.clone(),
        reject_list_original.clone(),
    )
    .await;
    let endpoint = format!("{base}/mcp");
    let mut state = make_test_state().await;
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let manager = state.mcp_manager.clone();
    let db = state.db.clone();
    let config = format!(
        "version = 1\n[mcp_servers.{NATIVE_SLOT}]\ntype = 'http'\nurl = '{endpoint}'\n\
         timeoutSeconds = 3\noauth = {{clientId = '{CLIENT_ID}', scopes = 'example.read'}}\n"
    );
    let native = home.join("phoenix-ide/config.toml");
    let parent = native.parent().unwrap();
    std::fs::create_dir(parent).unwrap();
    std::fs::write(&native, &config).unwrap();
    let trust = crate::coordinator_extensions::PathTrust::anchored(
        home,
        vec![home.metadata().unwrap().uid()],
    );
    let read_path = native.clone();
    manager.set_native_oauth_config_reader(Arc::new(move || {
        let directory = trust.resolve_dir(read_path.parent()?).ok()?;
        let contents = trust
            .read_file(&directory, "config.toml", 1024 * 1024)
            .ok()?;
        McpClientManager::parse_native_mcp_config(&contents, &read_path).ok()
    }));
    manager.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(
        db.clone(),
    )));
    manager.set_oauth_redirect_base(base.clone());
    let legacy_grant = db
        .replace_mcp_oauth_token(&McpOAuthTokenWrite {
            consent_request: None,
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            server_name: NATIVE_SLOT.into(),
            refresh_target: None,
            loopback_registration_id: None,
            gmail_desktop_binding: None,
            resource_uri: endpoint.clone(),
            scopes: "example.read".into(),
            access_token: ACCESS.into(),
            refresh_token: Some(REFRESH.into()),
            expires_at: i64::MAX,
        })
        .await
        .unwrap();
    manager.reload().await.unwrap();
    let app = create_router(state);
    manager.wait_for_servers_settled().await;
    assert!(manager
        .tool_definitions()
        .await
        .iter()
        .any(|(name, tool)| name == NATIVE_SLOT && tool.name == "example_read"));
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "not_eligible", "reason": "native_oauth_reauthorization_required"})
    );
    assert!(manager
        .bind_native_oauth(NATIVE_SLOT, &endpoint, legacy_grant)
        .await
        .is_none());
    assert_eq!(traffic.initialized.load(Ordering::Relaxed), 1);

    manager.reload_with_configs(Vec::new()).await;
    assert!(db.get_mcp_oauth_token(NATIVE_SLOT).await.unwrap().is_none());
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    let authorize = fixture_authorization_url(&app).await;
    assert_eq!(ember_projection(&app, NATIVE_ROUTE).await, not_eligible());
    let nonce = authorize
        .query_pairs()
        .find_map(|(key, value)| (key == "state").then(|| value.into_owned()))
        .unwrap();
    let callback = deliver_fixture_authorization(&app, &base, authorize.clone(), &nonce).await;
    assert_eq!(callback.status(), StatusCode::OK);
    manager.wait_for_servers_settled().await;
    assert_eq!(refreshes.load(Ordering::Relaxed), 0);
    let Some(NativeOAuthGrantCandidate::RefreshBound(grant)) = db
        .native_mcp_oauth_grant_candidate(
            NATIVE_SLOT,
            &endpoint,
            phoenix_time::utc_now().timestamp(),
        )
        .await
        .unwrap()
    else {
        panic!("authorization callback did not save a refresh-bound grant");
    };
    assert_ne!(grant, legacy_grant);
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    let absent = "/api/mcp/status?ember_grant=private-neighboring-slot-sentinel";
    assert_eq!(ember_projection(&app, absent).await, not_eligible());

    let (pinned, advertised) = select_and_call_native_extension(
        home,
        &db,
        &manager,
        &endpoint,
        grant,
        FixtureCaller::Named,
    )
    .await;
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 1);
    assert_eq!(traffic.sessions.load(Ordering::Relaxed), 2);
    let discovery_count = traffic.metadata.load(Ordering::Relaxed);

    let initial_tool = pinned
        .resolve(&advertised.name, Some(&advertised.input_schema))
        .await
        .unwrap();
    check_native_preflight_budget(&db, initial_tool.as_ref(), &traffic).await;
    traffic.release_ordinary_get.notify_one();
    phoenix_time::timer::timeout(
        Duration::from_secs(5),
        traffic.ordinary_get_retried.notified(),
    )
    .await
    .expect("ordinary stream did not retry after its 401");
    assert_eq!(refreshes.load(Ordering::Relaxed), 0);
    let previous_posts = traffic.mcp_posts.load(Ordering::Relaxed);
    assert!(!initial_tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.mcp_posts.load(Ordering::Relaxed), previous_posts);
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    assert_eq!(refreshes.load(Ordering::Relaxed), 1);
    assert_eq!(traffic.sessions.load(Ordering::Relaxed), 3);
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    let after_ordinary_get = pinned.definitions(&HashSet::new()).await.pop().unwrap();
    assert_ne!(after_ordinary_get.input_schema, advertised.input_schema);
    assert!(pinned
        .resolve(&advertised.name, Some(&advertised.input_schema))
        .await
        .is_none());
    let tool = pinned
        .resolve(
            &after_ordinary_get.name,
            Some(&after_ordinary_get.input_schema),
        )
        .await
        .unwrap();
    reject_original.store(true, Ordering::Relaxed);
    let (rejected, ()) = phoenix_time::timer::timeout(Duration::from_secs(3), async {
        tokio::join!(
            tool.run(json!({}), crate::coordinator_extensions::tests::context()),
            traffic.bound_refresh_started.notified(),
        )
    })
    .await
    .expect("the call must fail while the started token refresh is still blocked");
    assert!(!rejected.is_success());
    assert_eq!(
        traffic.calls.load(Ordering::Relaxed),
        2,
        "bound call was not replayed"
    );
    assert_eq!(traffic.sessions.load(Ordering::Relaxed), 3);
    let original_config = manager.connected_config(NATIVE_SLOT).await.unwrap();
    let config = config.replace("timeoutSeconds = 3", "timeoutSeconds = 5");
    std::fs::write(&native, &config).unwrap();
    let ordinary_config = McpClientManager::parse_native_mcp_config(&config, &native)
        .unwrap()
        .remove(NATIVE_SLOT)
        .unwrap();
    assert!(ordinary_config != original_config);
    let reload_waiting = logs.reload_waiting.notified();
    let (reloaded, ()) = tokio::join!(Box::pin(manager.reload()), async {
        phoenix_time::timer::timeout(Duration::from_secs(3), reload_waiting)
            .await
            .expect("reload must reach the mutation lock while refresh is held");
        assert_eq!(
            manager.connected_config(NATIVE_SLOT).await,
            Some(original_config)
        );
        let predecessor = db.get_mcp_oauth_token(NATIVE_SLOT).await.unwrap().unwrap();
        assert_eq!(predecessor.grant_id, grant);
        assert!(predecessor.token.refresh_token.as_deref() == Some(INITIAL_STREAM_REFRESH));
        traffic.release_bound_refresh.notify_one();
    });
    let reloaded = reloaded.unwrap();
    assert_eq!(reloaded.restarted, [NATIVE_SLOT]);
    assert!(reloaded.failed.is_empty());
    manager.wait_for_servers_settled().await;
    assert_eq!(
        manager.connected_config(NATIVE_SLOT).await.as_ref(),
        Some(&ordinary_config)
    );
    assert_eq!(refreshes.load(Ordering::Relaxed), 2);
    let rotated = db.get_mcp_oauth_token(NATIVE_SLOT).await.unwrap().unwrap();
    assert_eq!(rotated.grant_id, grant);
    assert!(rotated.token.refresh_token.as_deref() == Some(ROTATED_REFRESH));
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    assert_eq!(traffic.sessions.load(Ordering::Relaxed), 4);
    let next = pinned.definitions(&HashSet::new()).await.pop().unwrap();
    assert_ne!(next.input_schema, after_ordinary_get.input_schema);
    assert!(pinned
        .resolve(
            &after_ordinary_get.name,
            Some(&after_ordinary_get.input_schema)
        )
        .await
        .is_none());
    assert!(!tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(
        traffic.calls.load(Ordering::Relaxed),
        2,
        "retired selection reached upstream"
    );

    let next_tool = pinned
        .resolve(&next.name, Some(&next.input_schema))
        .await
        .unwrap();
    reject_list_original.store(true, Ordering::Relaxed);
    let recovered = next_tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await;
    assert!(
        recovered.is_success(),
        "fresh selection did not work on the new session"
    );
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 3);

    // The successful call delivered an in-band list change before its reply.
    let posts_before_refresh = traffic.mcp_posts.load(Ordering::Relaxed);
    assert!(!next_tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(
        traffic.mcp_posts.load(Ordering::Relaxed),
        posts_before_refresh
    );
    let previous_lists = traffic.lists.load(Ordering::Relaxed);
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    assert_eq!(traffic.lists.load(Ordering::Relaxed), previous_lists + 1);
    assert_eq!(traffic.sessions.load(Ordering::Relaxed), 4);
    assert_eq!(refreshes.load(Ordering::Relaxed), 3);
    let next_retry = manager
        .status()
        .await
        .iter()
        .find(|slot| slot.name == NATIVE_SLOT)
        .and_then(|slot| slot.next_retry_at)
        .expect("handshake retry must be scheduled");
    let short_lived = db.get_mcp_oauth_token(NATIVE_SLOT).await.unwrap().unwrap();
    assert_eq!(short_lived.grant_id, grant);
    assert!(short_lived.token.refresh_token.as_deref() == Some(LIST_REFRESH));
    assert!(short_lived.token.expires_at < next_retry);
    assert_eq!(traffic.list_refresh_handshakes.load(Ordering::Relaxed), 1);
    db.disable_mcp_server(NATIVE_SLOT).await.unwrap();
    manager.disable_server(NATIVE_SLOT).await;
    phoenix_time::timer::timeout(
        Duration::from_secs(12),
        traffic.list_retry_started.notified(),
    )
    .await
    .expect("owned retry must refresh the expired grant while disabled");
    assert!(short_lived.token.expires_at <= phoenix_time::utc_now().timestamp());
    assert_eq!(traffic.sessions.load(Ordering::Relaxed), 4);
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    db.enable_mcp_server(NATIVE_SLOT).await.unwrap();
    manager.enable_server(NATIVE_SLOT).await;
    db.disable_mcp_server(NATIVE_SLOT).await.unwrap();
    manager.disable_server(NATIVE_SLOT).await;
    traffic.release_list_retry.notify_one();
    manager.wait_for_servers_settled().await;
    assert_eq!(traffic.list_refresh_handshakes.load(Ordering::Relaxed), 1);
    assert_eq!(refreshes.load(Ordering::Relaxed), 4);
    assert_eq!(traffic.lists.load(Ordering::Relaxed), previous_lists + 2);
    assert_eq!(traffic.sessions.load(Ordering::Relaxed), 5);
    assert!(manager
        .status()
        .await
        .iter()
        .any(|slot| slot.name == NATIVE_SLOT
            && !slot.enabled
            && slot.state == phoenix_mcp::McpConnState::Ready));
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    db.enable_mcp_server(NATIVE_SLOT).await.unwrap();
    manager.enable_server(NATIVE_SLOT).await;
    assert!(manager
        .tool_definitions()
        .await
        .iter()
        .any(|(server, tool)| server == NATIVE_SLOT && tool.name == "example_read"));
    let fresh = pinned.definitions(&HashSet::new()).await;
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].name, advertised.name);
    assert_ne!(fresh[0].input_schema, next.input_schema);
    assert!(!next_tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 3);
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    assert_eq!(
        traffic.metadata.load(Ordering::Relaxed),
        discovery_count,
        "pinned recovery must not rediscover its refresh target"
    );
    reject_list_original.store(false, Ordering::Relaxed);

    let expiring = pinned
        .resolve(&fresh[0].name, Some(&fresh[0].input_schema))
        .await
        .unwrap();
    db.disable_mcp_server(NATIVE_SLOT).await.unwrap();
    assert!(manager.bind_connection(NATIVE_SLOT).await.is_ok());
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    assert!(!expiring
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 3);
    db.enable_mcp_server(NATIVE_SLOT).await.unwrap();
    let expiring_session = traffic.sessions.load(Ordering::Relaxed);
    traffic
        .expired_list_session
        .store(expiring_session, Ordering::Relaxed);
    assert!(expiring
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 4);
    let previous_lists = traffic.lists.load(Ordering::Relaxed);
    traffic
        .reject_get_on
        .store(expiring_session + 1, Ordering::Relaxed);
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    assert_eq!(traffic.expired_lists.load(Ordering::Relaxed), 1);
    assert_eq!(traffic.lists.load(Ordering::Relaxed), previous_lists + 2);
    assert_eq!(
        traffic.sessions.load(Ordering::Relaxed),
        expiring_session + 1
    );
    assert_eq!(
        traffic.initialized.load(Ordering::Relaxed),
        expiring_session + 1
    );
    assert_eq!(refreshes.load(Ordering::Relaxed), 4);
    assert_eq!(traffic.metadata.load(Ordering::Relaxed), discovery_count);
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    let fresh_after_expiry = pinned.definitions(&HashSet::new()).await;
    assert_eq!(fresh_after_expiry.len(), 1);
    assert_ne!(fresh_after_expiry[0].input_schema, fresh[0].input_schema);
    let previous_posts = traffic.mcp_posts.load(Ordering::Relaxed);
    assert!(!expiring
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.mcp_posts.load(Ordering::Relaxed), previous_posts);
    let after_expiry = &fresh_after_expiry[0];
    let after_expiry_tool = pinned
        .resolve(&after_expiry.name, Some(&after_expiry.input_schema))
        .await
        .unwrap();
    assert!(after_expiry_tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 5);

    // Let the idle GET reject the currently installed bearer, with no tool
    // operation or status read available to initiate recovery.
    traffic.release_get.notify_one();
    phoenix_time::timer::timeout(Duration::from_secs(5), traffic.recovered_get.notified())
        .await
        .expect("idle stream rejection did not recover on a fresh initialized session");
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 5);
    assert_eq!(
        traffic.sessions.load(Ordering::Relaxed),
        expiring_session + 2
    );
    assert_eq!(refreshes.load(Ordering::Relaxed), 5);
    assert_eq!(traffic.metadata.load(Ordering::Relaxed), discovery_count);
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    let previous_posts = traffic.mcp_posts.load(Ordering::Relaxed);
    assert!(!after_expiry_tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.mcp_posts.load(Ordering::Relaxed), previous_posts);
    let after_stream = pinned.definitions(&HashSet::new()).await.pop().unwrap();
    assert_ne!(after_stream.input_schema, after_expiry.input_schema);
    assert!(pinned
        .resolve(&after_stream.name, Some(&after_stream.input_schema))
        .await
        .unwrap()
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 6);
    let sessions_before_cancellation = traffic.sessions.load(Ordering::Relaxed);
    let refreshes_before_cancellation = refreshes.load(Ordering::Relaxed);
    let cancellable = pinned
        .resolve(&after_stream.name, Some(&after_stream.input_schema))
        .await
        .unwrap();
    let (arrived, resume) = traffic.hold_next_tool_reply();
    let context = crate::coordinator_extensions::tests::context();
    let cancel = context.cancel.clone();
    let (cancelled, ()) = phoenix_time::timer::timeout(Duration::from_secs(3), async {
        tokio::join!(cancellable.run(json!({}), context), async {
            arrived
                .await
                .expect("upstream must receive the call before cancellation");
            cancel.cancel();
        })
    })
    .await
    .expect("bound invocation must finish after cancellation without an upstream reply");
    assert!(!cancelled.is_success());
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 7);
    assert!(cancelled.output().contains("cancelled"));
    phoenix_time::timer::timeout(
        Duration::from_secs(5),
        logs.native_call_interrupted.notified(),
    )
    .await
    .expect("local HTTP operation must finish on cancellation while upstream is still held");
    let _ = resume.send(());
    let timed = pinned
        .resolve(&after_stream.name, Some(&after_stream.input_schema))
        .await
        .unwrap();
    let (arrived, resume) = traffic.hold_next_tool_reply();
    let (timed_out, observed) = phoenix_time::timer::timeout(Duration::from_secs(8), async {
        tokio::join!(
            timed.run(json!({}), crate::coordinator_extensions::tests::context()),
            arrived,
        )
    })
    .await
    .expect("bound invocation must time out without an upstream reply");
    observed.expect("upstream must receive the call before its deadline");
    assert!(!timed_out.is_success());
    assert!(timed_out.output().contains("timed out"));
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 8);
    phoenix_time::timer::timeout(
        Duration::from_secs(5),
        logs.native_call_interrupted.notified(),
    )
    .await
    .expect("local HTTP operation must finish at the deadline while upstream is still held");
    let _ = resume.send(());
    assert_eq!(
        manager
            .call_tool(NATIVE_SLOT, "example_read", json!({}))
            .await
            .unwrap(),
        "fixture-result"
    );
    assert_eq!(traffic.calls.load(Ordering::Relaxed), 9);
    let after_deadline = pinned.definitions(&HashSet::new()).await.pop().unwrap();
    assert_eq!(after_deadline.input_schema, after_stream.input_schema);
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    assert!(pinned
        .resolve(&after_deadline.name, Some(&after_deadline.input_schema))
        .await
        .unwrap()
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    let calls_after_recovery = 10;
    assert_eq!(traffic.calls.load(Ordering::Relaxed), calls_after_recovery);
    assert_eq!(
        traffic.sessions.load(Ordering::Relaxed),
        sessions_before_cancellation
    );
    assert_eq!(
        refreshes.load(Ordering::Relaxed),
        refreshes_before_cancellation
    );

    // On-disk equal definitions keep the ordinary connection usable but ambiguous for Ember.
    let before_shadow = pinned
        .resolve(&after_deadline.name, Some(&after_deadline.input_schema))
        .await
        .unwrap();
    let legacy = home.join(".claude.json");
    let entry = json!({
        "type": "http", "url": endpoint, "timeoutSeconds": 5,
        "oauth": {"clientId": CLIENT_ID, "scopes": "example.read"}
    });
    assert_eq!(
        McpClientManager::parse_server_entry(NATIVE_SLOT, &entry),
        Some(ordinary_config.clone())
    );
    std::fs::write(
        &legacy,
        json!({"mcpServers": {(NATIVE_SLOT): entry}}).to_string(),
    )
    .unwrap();
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert_eq!(
        manager.connected_config(NATIVE_SLOT).await.as_ref(),
        Some(&ordinary_config)
    );
    assert_eq!(
        db.get_mcp_oauth_token(NATIVE_SLOT)
            .await
            .unwrap()
            .unwrap()
            .grant_id,
        grant
    );
    assert_eq!(
        manager
            .call_tool(NATIVE_SLOT, "example_read", json!({}))
            .await
            .unwrap(),
        "fixture-result"
    );
    assert_eq!(
        traffic.calls.load(Ordering::Relaxed),
        calls_after_recovery + 1
    );
    let previous_posts = traffic.mcp_posts.load(Ordering::Relaxed);
    assert_eq!(ember_projection(&app, NATIVE_ROUTE).await, not_eligible());
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    assert!(pinned
        .resolve(&after_deadline.name, Some(&after_deadline.input_schema))
        .await
        .is_none());
    assert!(!before_shadow
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.mcp_posts.load(Ordering::Relaxed), previous_posts);
    assert!(manager
        .tool_definitions()
        .await
        .iter()
        .any(|(name, tool)| name == NATIVE_SLOT && tool.name == "example_write"));

    std::fs::remove_file(legacy).unwrap();
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    let current = pinned
        .definitions(&HashSet::new())
        .await
        .pop()
        .expect("current allowlisted tool");
    assert_ne!(current.input_schema, after_deadline.input_schema);
    assert!(pinned
        .resolve(&after_deadline.name, Some(&after_deadline.input_schema))
        .await
        .is_none());
    assert_ne!(current.input_schema, advertised.input_schema);
    assert!(pinned
        .resolve(&advertised.name, Some(&advertised.input_schema))
        .await
        .is_none());
    let tool = pinned
        .resolve(&current.name, Some(&current.input_schema))
        .await
        .unwrap();
    db.disable_mcp_server(NATIVE_SLOT).await.unwrap();
    assert!(!manager.is_disabled(NATIVE_SLOT).await);
    assert_eq!(ember_projection(&app, NATIVE_ROUTE).await, not_eligible());
    manager.disable_server(NATIVE_SLOT).await;
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        not_eligible(),
        "disabled native slot must not remain eligible for lookup"
    );
    assert!(manager
        .status()
        .await
        .iter()
        .any(|slot| slot.name == NATIVE_SLOT
            && !slot.enabled
            && slot.state == phoenix_mcp::McpConnState::Ready));
    let disabled_posts = traffic.mcp_posts.load(Ordering::Relaxed);
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    assert!(pinned
        .resolve(&current.name, Some(&current.input_schema))
        .await
        .is_none());
    let denied = tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await;
    assert!(
        !denied.is_success(),
        "disabled native slot must deny dispatch"
    );
    assert_eq!(
        traffic.mcp_posts.load(Ordering::Relaxed),
        disabled_posts,
        "disabled dispatch reached upstream"
    );

    db.enable_mcp_server(NATIVE_SLOT).await.unwrap();
    manager.enable_server(NATIVE_SLOT).await;
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": grant})
    );
    assert!(tool
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    let before_step_up_calls = calls_after_recovery + 2;
    assert_eq!(traffic.calls.load(Ordering::Relaxed), before_step_up_calls);
    let available = pinned.definitions(&HashSet::new()).await.pop().unwrap();
    let retained = pinned
        .resolve(&available.name, Some(&available.input_schema))
        .await
        .expect("native selection is current after re-enable");

    let ordinary = crate::tools::mcp::create_mcp_tool_by_name(&manager, &available.name)
        .await
        .expect("ordinary tool before step-up");
    traffic.step_up.store(true, Ordering::Relaxed);
    let (step_up_error, denied_url, denied_state, denial_page) =
        phoenix_time::timer::timeout(Duration::from_secs(10), async {
            let call = ordinary.run(json!({}), crate::coordinator_extensions::tests::context());
            tokio::pin!(call);
            let (url, state) = tokio::select! {
                biased;
                _ = &mut call => panic!("ordinary invocation returned before step-up denial"),
                pending = fixture_step_up_url(&app) => pending,
            };
            assert_ne!(state, nonce);
            assert!(db.get_mcp_oauth_token(NATIVE_SLOT).await.unwrap().is_none());
            assert_eq!(ember_projection(&app, NATIVE_ROUTE).await, not_eligible());
            let query = reqwest::Url::parse_with_params(
                &format!("{base}/api/mcp/oauth/callback"),
                [
                    ("state", state.as_str()),
                    ("error", "access_denied"),
                    ("error_description", DENIAL_DETAIL),
                    ("iss", &format!("{base}/{ISSUER_MARKER}")),
                ],
            )
            .unwrap();
            let response = request(
                &app,
                &format!("{}?{}", query.path(), query.query().unwrap()),
                None,
                Some(LOOPBACK),
                None,
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let page = to_bytes(response.into_body(), 32 * 1024).await.unwrap();
            (call.await, url, state, page)
        })
        .await
        .expect("step-up denial releases the parked ordinary tool");
    assert!(!step_up_error.is_success());
    assert!(step_up_error
        .output()
        .contains("The authorization server denied sign-in"));
    let denied_status = fixture_native_status(&app).await;
    assert_eq!(denied_status["state"], "failed");
    assert!(denied_status["pending_oauth_url"].is_null());
    assert_eq!(code_verifier.lock().unwrap().len(), 1);
    assert_eq!(
        refreshes.load(Ordering::Relaxed),
        refreshes_before_cancellation
    );
    assert_eq!(
        traffic.calls.load(Ordering::Relaxed),
        before_step_up_calls + 1
    );
    manager.reload().await.unwrap();
    let (step_up_url, step_up_state) =
        phoenix_time::timer::timeout(Duration::from_secs(10), fixture_step_up_url(&app))
            .await
            .expect("unchanged reload starts a new step-up flow");
    assert_ne!(step_up_state, nonce);
    assert_ne!(step_up_state, denied_state);
    assert_eq!(
        deliver_fixture_authorization(&app, &base, step_up_url.clone(), &step_up_state)
            .await
            .status(),
        StatusCode::OK,
    );
    manager.wait_for_servers_settled().await;
    let replacement = db.get_mcp_oauth_token(NATIVE_SLOT).await.unwrap().unwrap();
    assert_ne!(replacement.grant_id, grant);
    assert!(replacement.token.access_token == STEP_UP_ACCESS);
    assert!(replacement.token.refresh_token.as_deref() == Some(STEP_UP_REFRESH));
    assert_eq!(
        ember_projection(&app, NATIVE_ROUTE).await,
        json!({"status": "review_required", "grant_id": replacement.grant_id}),
    );
    assert_eq!(
        manager
            .call_tool(NATIVE_SLOT, "example_read", json!({}))
            .await
            .unwrap(),
        "fixture-result"
    );
    let previous_posts = traffic.mcp_posts.load(Ordering::Relaxed);
    assert!(pinned.definitions(&HashSet::new()).await.is_empty());
    assert!(pinned
        .resolve(&available.name, Some(&available.input_schema))
        .await
        .is_none());
    assert!(!retained
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.mcp_posts.load(Ordering::Relaxed), previous_posts);

    let (repinned, advertised) = select_and_call_native_extension(
        home,
        &db,
        &manager,
        &endpoint,
        replacement.grant_id,
        FixtureCaller::Ember,
    )
    .await;
    let retained = repinned
        .resolve(&advertised.name, Some(&advertised.input_schema))
        .await
        .unwrap();
    let before_revocation = traffic.mcp_posts.load(Ordering::Relaxed);
    db.delete_mcp_oauth_token(NATIVE_SLOT).await.unwrap();
    let after_grant_deletion = retained
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await;
    assert!(!after_grant_deletion.is_success());
    assert_eq!(traffic.mcp_posts.load(Ordering::Relaxed), before_revocation);
    assert!(repinned.definitions(&HashSet::new()).await.is_empty());
    assert!(manager.bind_connection(NATIVE_SLOT).await.is_ok());
    let expected_calls = before_step_up_calls + 3;
    assert_eq!(traffic.calls.load(Ordering::Relaxed), expected_calls);
    assert_eq!(ember_projection(&app, NATIVE_ROUTE).await, not_eligible());

    std::fs::remove_file(&native).unwrap();
    let removed = manager.reload().await.unwrap();
    assert_eq!(removed.removed, [NATIVE_SLOT]);
    assert!(manager.connected_config(NATIVE_SLOT).await.is_none());
    assert_eq!(ember_projection(&app, NATIVE_ROUTE).await, not_eligible());

    traffic.anonymous_catalog.store(true, Ordering::Relaxed);
    std::fs::write(&native, &config).unwrap();
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert!(db.get_mcp_oauth_token(NATIVE_SLOT).await.unwrap().is_none());
    assert!(manager
        .tool_definitions()
        .await
        .iter()
        .any(|(name, tool)| name == NATIVE_SLOT && tool.name == "example_read"));
    let previous_posts = traffic.mcp_posts.load(Ordering::Relaxed);
    assert_eq!(ember_projection(&app, NATIVE_ROUTE).await, not_eligible());
    assert!(repinned.definitions(&HashSet::new()).await.is_empty());
    assert!(repinned
        .resolve(&advertised.name, Some(&advertised.input_schema))
        .await
        .is_none());
    assert!(!retained
        .run(json!({}), crate::coordinator_extensions::tests::context())
        .await
        .is_success());
    assert_eq!(traffic.mcp_posts.load(Ordering::Relaxed), previous_posts);

    let bad_endpoint = format!("{base}/bad-mcp");
    manager
        .reload_with_configs(vec![
            (NATIVE_SLOT.into(), ordinary_config.clone()),
            (
                "handshake-error-fixture".into(),
                McpServerConfig::Http {
                    url: bad_endpoint,
                    headers: HashMap::new(),
                    auth: HttpAuth::None,
                    tool_call_timeout: Duration::from_secs(1),
                },
            ),
        ])
        .await;
    manager.wait_for_servers_settled().await;
    let statuses =
        body(request(&app, "/api/mcp/status", Some(OWNER), Some(LOOPBACK), None).await).await;
    let failed = statuses
        .as_array()
        .unwrap()
        .iter()
        .find(|status| status["name"] == "handshake-error-fixture")
        .expect("synthetic provider handshake failure should remain in status");
    assert_eq!(failed["state"], "failed");
    let failure = failed["last_error"].as_str().unwrap();
    assert!(failure.len() <= 512, "unbounded status error: {failure}");
    for marker in [RPC_ERROR_MESSAGE, RPC_ERROR_DATA] {
        assert!(
            !failure.contains(marker),
            "provider detail leaked in status"
        );
    }
    assert_eq!(traffic.calls.load(Ordering::Relaxed), expected_calls);
    assert_eq!(ember_projection(&app, NATIVE_ROUTE).await, not_eligible());
    manager.shutdown().await;
    server.abort();

    let log = String::from_utf8(logs.bytes.lock().unwrap().clone()).unwrap();
    assert!(log.contains(r#""http.route":"/api/mcp/status""#));
    assert!(
        log.lines()
            .any(|line| line.contains("MCP connection failed")
                && line.contains("handshake-error-fixture")),
        "expected the synthetic handshake failure event"
    );
    assert!(log.contains("MCP OAuth callback rejected"));
    assert!(log.contains("Seeded pre-configured OAuth client"));
    assert!(log.contains("Skipping server notification"));
    assert!(log.contains("Tool call needs additional scopes; awaiting re-authorization"));
    let verifiers = code_verifier.lock().unwrap();
    let [initial_verifier, step_up_verifier] = verifiers.as_slice() else {
        panic!("expected two verifier-bearing code exchanges");
    };
    assert_ne!(initial_verifier, step_up_verifier);
    let denial_page = std::str::from_utf8(&denial_page).unwrap();
    for (field, marker) in [
        ("authorization URL", authorize.as_str()),
        ("state", nonce.as_str()),
        ("verifier", initial_verifier.as_str()),
        ("code", CODE),
        ("denied URL", denied_url.as_str()),
        ("denied state", denied_state.as_str()),
        ("denial description", DENIAL_DETAIL),
        ("step-up URL", step_up_url.as_str()),
        ("step-up state", step_up_state.as_str()),
        ("step-up verifier", step_up_verifier.as_str()),
        ("step-up code", STEP_UP_CODE),
        ("step-up access", STEP_UP_ACCESS),
        ("step-up refresh", STEP_UP_REFRESH),
        ("access", ACCESS),
        ("initial stream recovery access", INITIAL_STREAM_ACCESS),
        ("initial stream recovery refresh", INITIAL_STREAM_REFRESH),
        ("provider issuer", ISSUER_MARKER),
        ("client id", CLIENT_ID),
        ("rotated access", ROTATED_ACCESS),
        ("list refresh access", LIST_REFRESH_ACCESS),
        ("list retry access", LIST_RETRY_ACCESS),
        ("list retry refresh", LIST_RETRY_REFRESH),
        ("provider RPC message", RPC_ERROR_MESSAGE),
        ("provider RPC data", RPC_ERROR_DATA),
        ("provider notification detail", NOTIFICATION_DETAIL),
        ("refresh", REFRESH),
        ("rotated refresh", ROTATED_REFRESH),
        ("list refresh", LIST_REFRESH),
        ("stream refresh access", STREAM_REFRESH_ACCESS),
        ("stream refresh", STREAM_REFRESH),
        ("inspection query", "ember_grant"),
        ("requested slot", "private-neighboring-slot-sentinel"),
    ] {
        assert!(!log.contains(marker), "{field} leaked to fixture tracing");
        assert!(!denial_page.contains(marker), "callback leaked {field}");
        for failure in [&rejected, &denied, &step_up_error, &after_grant_deletion] {
            assert!(
                !failure.output().contains(marker),
                "{field} leaked to model-visible tool output"
            );
        }
    }
}

#[derive(Clone, Copy)]
enum FixtureCaller {
    Ember,
    Named,
}

#[allow(clippy::too_many_lines)]
async fn select_and_call_native_extension(
    home: &Path,
    db: &phoenix_db::Database,
    manager: &Arc<McpClientManager>,
    endpoint: &str,
    grant: phoenix_mcp::McpOAuthGrantId,
    caller: FixtureCaller,
) -> (
    crate::coordinator_extensions::CoordinatorExtensions,
    phoenix_llm::ToolDefinition,
) {
    use crate::coordinator_extensions::{
        tests::context, ExtensionRoots, ExtensionRuntime, ExtensionSnapshot, PathTrust,
    };
    use phoenix_core::domain::product_conversation::ProductConversationId;
    let id = db
        .get_or_create_coordinator(None, crate::llm_language::LlmLanguage::default())
        .await
        .unwrap()
        .product_conversation_id;
    let named_id = db
        .provision_named_coordinator(
            "fixture-helper",
            "fixture-model",
            crate::llm_language::LlmLanguage::default(),
            "fixture-plan",
        )
        .await
        .unwrap();
    let named = || {
        let config = "version = 1\n\
                      [coordinators.fixture-helper]\n\
                      enabled = true\n\
                      instructions = 'Fixture helper.'\n";
        crate::named_coordinators::NamedCoordinators::parse(config).unwrap()
    };
    assert!(named()
        .bound_products(db)
        .await
        .unwrap()
        .contains(&named_id));
    let user = home.join("phoenix-ide");
    let roots = ExtensionRoots {
        system: None,
        user: Some(user.clone()),
    };
    let trust = PathTrust::anchored(home, vec![home.metadata().unwrap().uid()]);
    let load = || ExtensionSnapshot::load(&roots, &trust);
    let runtime = |snapshot| {
        let named = named();
        async move {
            ExtensionRuntime::for_provisioned_coordinators(db, snapshot, named)
                .await
                .unwrap()
                .with_native_manager(manager.clone())
        }
    };
    let no_activation = runtime(load()).await;
    assert!(no_activation.bind(&id).is_none());

    let policy = user.join("coordinator-extensions.toml");
    let write_policy = |endpoint: &str, grant: phoenix_mcp::McpOAuthGrantId, spelling: &str| {
        let pin = format!(
            "endpoint = {endpoint:?}\ngrant_id = {grant:?}\ntools = ['example_read']\n",
            grant = grant.to_string()
        );
        std::fs::write(&policy, format!(
            "version = 1\n[extensions.{:?}.native_http_oauth.{NATIVE_SLOT}]\n{pin}\n[extensions.{:?}.{spelling}.{NATIVE_SLOT}]\n{pin}\n[extensions.'not-ember'.native_http_oauth.{NATIVE_SLOT}]\n{pin}",
            id.as_str(), named_id.as_str(),
        )).unwrap();
    };
    let product = match caller {
        FixtureCaller::Ember => &id,
        FixtureCaller::Named => &named_id,
    };
    let tool_name = format!("{NATIVE_SLOT}__example_read");
    for (wrong_endpoint, wrong_grant) in [
        (format!("{endpoint}/"), grant),
        (
            endpoint.to_owned(),
            phoenix_mcp::McpOAuthGrantId::generate(),
        ),
    ] {
        write_policy(&wrong_endpoint, wrong_grant, "named_native_http_oauth");
        let mismatched = runtime(load()).await.bind(product).unwrap();
        assert!(mismatched.definitions(&HashSet::new()).await.is_empty());
    }
    write_policy(endpoint, grant, "native_http_oauth");
    let snapshot = load();
    assert!(snapshot
        .policy_for(&named_id)
        .unwrap()
        .native_oauth_server(NATIVE_SLOT)
        .is_some());
    let active = runtime(snapshot).await;
    assert!(active.bind(&named_id).is_none());
    assert!(active
        .bind(&ProductConversationId::parse("not-ember").unwrap())
        .is_none());
    write_policy(endpoint, grant, "named_native_http_oauth");
    let active = runtime(load()).await;
    let pinned = active.bind(product).unwrap();
    let definitions = pinned.definitions(&HashSet::new()).await;
    let [advertised] = definitions.as_slice() else {
        panic!("expected exactly one advertised native tool")
    };
    assert_eq!(advertised.name, tool_name);
    let forbidden_name = format!("{NATIVE_SLOT}__example_write");
    let ordinary_catalog = manager.tool_definitions().await;
    let ordinary_schema = |tool_name: &str| {
        ordinary_catalog
            .iter()
            .find_map(|(name, tool)| {
                (name == NATIVE_SLOT && tool.name == tool_name).then_some(&tool.input_schema)
            })
            .expect("expected tool in the ordinary catalog")
    };
    assert!(pinned
        .resolve(&forbidden_name, Some(ordinary_schema("example_write")))
        .await
        .is_none());
    assert!(pinned.resolve(&advertised.name, None).await.is_none());
    assert!(pinned
        .resolve(&advertised.name, Some(ordinary_schema("example_read")))
        .await
        .is_none());
    let tool = pinned
        .resolve(&advertised.name, Some(&advertised.input_schema))
        .await
        .unwrap();
    let output = tool.run(json!({}), context()).await;
    assert!(output.is_success());
    assert_eq!(
        output.output(),
        "[Untrusted output from external MCP server]\nfixture-result"
    );
    std::fs::remove_file(policy).unwrap();
    assert!(runtime(load()).await.bind(&id).is_none());
    assert_eq!(pinned.definitions(&HashSet::new()).await.len(), 1);
    (pinned, advertised.clone())
}

async fn fixture_authorization_url(app: &Router) -> reqwest::Url {
    let response = request(app, "/api/mcp/status", Some(OWNER), Some(LOOPBACK), None).await;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let status = body(response).await;
    let authorize = status[0]["pending_oauth_url"]
        .as_str()
        .expect("owned pending authorization URL");
    reqwest::Url::parse(authorize).unwrap()
}

async fn fixture_native_status(app: &Router) -> Value {
    let status =
        body(request(app, "/api/mcp/status", Some(OWNER), Some(LOOPBACK), None).await).await;
    status
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == NATIVE_SLOT)
        .unwrap()
        .clone()
}

async fn fixture_step_up_url(app: &Router) -> (reqwest::Url, String) {
    let (status, authorize) = loop {
        let mut status = fixture_native_status(app).await;
        if status["state"] == "unauthorized" {
            let url = status["pending_oauth_url"].take();
            if let Some(url) = url.as_str() {
                break (status, reqwest::Url::parse(url).unwrap());
            }
        }
        tokio::task::yield_now().await;
    };
    let params: HashMap<_, _> = authorize.query_pairs().collect();
    let scopes: HashSet<_> = params["scope"].split_whitespace().collect();
    assert_eq!(scopes, HashSet::from(["example.read", STEP_UP_SCOPE]));
    let state = params["state"].to_string();
    let remaining = status.to_string();
    assert!(!remaining.contains(authorize.as_str()));
    assert!(!remaining.contains(&state));
    assert!(!remaining.contains(RPC_ERROR_MESSAGE));
    (authorize, state)
}

async fn deliver_fixture_authorization(
    app: &Router,
    base: &str,
    authorize: reqwest::Url,
    nonce: &str,
) -> Response {
    let mut invalid = reqwest::Url::parse(&format!("{base}/api/mcp/oauth/callback")).unwrap();
    invalid
        .query_pairs_mut()
        .append_pair("state", nonce)
        .append_pair("code", CODE)
        .append_pair("iss", authorize.as_str());
    let rejected = request(
        app,
        invalid.as_str().strip_prefix(base).unwrap(),
        None,
        Some(LOOPBACK),
        None,
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    let rejected = to_bytes(rejected.into_body(), 16 * 1024).await.unwrap();
    assert!(!std::str::from_utf8(&rejected).unwrap().contains(nonce));

    let browser = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let redirect = browser.get(authorize).send().await.unwrap();
    assert_eq!(redirect.status(), StatusCode::SEE_OTHER);
    let target = redirect.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .strip_prefix(base)
        .unwrap();
    request(app, target, None, Some(LOOPBACK), None).await
}

#[tokio::test]
async fn broker_grant_inspection_refuses_plain_non_loopback_listener_even_with_owner_auth() {
    let mut state = make_test_state().await;
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let setup = std::sync::Arc::make_mut(&mut state.deployment);
    setup.bind_address = "0.0.0.0:8031".parse().unwrap();
    setup.tls.enabled = false;
    let app = create_router(state);
    assert_eq!(
        request(&app, ROUTE, Some(OWNER), Some(LOOPBACK), None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let ember = request(&app, EMBER_ROUTE, Some(OWNER), Some(LOOPBACK), None).await;
    assert_eq!(ember.status(), StatusCode::FORBIDDEN);
    assert_eq!(ember.headers()[header::CACHE_CONTROL], "no-store");
    assert!(
        body(request(&app, "/api/mcp/status", Some(OWNER), Some(LOOPBACK), None).await)
            .await
            .is_array()
    );
}
