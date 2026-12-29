use super::{
    create_router,
    hard_delete_cascade_tests::{make_test_state, make_test_state_with_db},
    AppState,
};
use crate::coordinator_extensions::{
    tests, ExtensionRoots, ExtensionRuntime, ExtensionSnapshot, PathTrust,
};
use axum::{
    extract::{Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
    Form, Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use phoenix_core::domain::instance_identity::OwnerPassword;
use phoenix_mcp::{McpClientManager, McpConnState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::SocketAddr,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::net::TcpListener;

const SLOT: &str = "public-catalog";
const OWNER: &str = "synthetic-mcp-browser-owner";
const CLIENT: &str = "synthetic-public-client";
const SCOPES: &str = "fixture.read";

#[derive(Default)]
struct Traffic {
    anonymous: usize,
    lists: usize,
    calls: usize,
    code_requests: usize,
    refresh_requests: usize,
    sibling_metadata_requests: usize,
    invalid_state_sent: bool,
    challenge: Option<String>,
}

#[derive(Clone)]
struct Provider {
    base: String,
    redirect: String,
    resource: String,
    traffic: Arc<Mutex<Traffic>>,
}

async fn authorize(
    State(provider): State<Provider>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    assert!(params["client_id"] == CLIENT && params["scope"] == SCOPES);
    assert!(params["resource"] == provider.resource && params["redirect_uri"] == provider.redirect);
    assert!(params["code_challenge_method"] == "S256" && !params["state"].is_empty());
    let mut traffic = provider.traffic.lock().unwrap();
    let state = if traffic.invalid_state_sent {
        &params["state"]
    } else {
        traffic.invalid_state_sent = true;
        "wrong-state"
    };
    traffic.challenge = Some(params["code_challenge"].clone());
    let mut redirect = reqwest::Url::parse(&provider.redirect).unwrap();
    redirect
        .query_pairs_mut()
        .append_pair("state", state)
        .append_pair("iss", &provider.base)
        .append_pair("code", "fixture-code");
    Redirect::to(redirect.as_str()).into_response()
}

async fn token(
    State(provider): State<Provider>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    assert!(!headers.contains_key(header::AUTHORIZATION) && !form.contains_key("client_secret"));
    assert!(form["client_id"] == CLIENT && form["resource"] == provider.resource);
    let mut traffic = provider.traffic.lock().unwrap();
    let (access, refresh) = match form["grant_type"].as_str() {
        "authorization_code" => {
            traffic.code_requests += 1;
            assert!(form["code"] == "fixture-code" && form["redirect_uri"] == provider.redirect);
            let challenge =
                URL_SAFE_NO_PAD.encode(Sha256::digest(form["code_verifier"].as_bytes()));
            assert!(traffic.challenge.as_deref() == Some(challenge.as_str()));
            if traffic.code_requests == 1 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "invalid_request", "error_description": "client_secret is missing.",
                        "error_uri": "https://fixture-private.test", "extra": "fixture-private"})),
                )
                    .into_response();
            }
            match traffic.code_requests {
                2 => ("initial-access", "initial-refresh"),
                3 => ("renewed-access", "renewed-refresh"),
                4 => ("replacement-access", "replacement-refresh"),
                _ => panic!("unexpected fixture code exchange"),
            }
        }
        "refresh_token" => {
            traffic.refresh_requests += 1;
            if traffic.refresh_requests == 1 {
                assert!(form["refresh_token"] == "initial-refresh");
                ("rotated-access", "rotated-refresh")
            } else {
                assert!(form["refresh_token"] == "rotated-refresh");
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": "invalid_grant"})),
                )
                    .into_response();
            }
        }
        _ => panic!("unexpected fixture grant type"),
    };
    Json(
        json!({"access_token": access, "refresh_token": refresh, "expires_in": 3600,
        "token_type": "Bearer", "scope": SCOPES}),
    )
    .into_response()
}

async fn mcp(
    State(provider): State<Provider>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut traffic = provider.traffic.lock().unwrap();
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    match bearer {
        None => traffic.anonymous += 1,
        Some(
            "Bearer initial-access"
            | "Bearer rotated-access"
            | "Bearer renewed-access"
            | "Bearer replacement-access",
        ) => {}
        Some(_) => return StatusCode::UNAUTHORIZED.into_response(),
    }
    let result = match body["method"].as_str() {
        Some("initialize") => json!({"protocolVersion": "2025-03-26", "capabilities": {}}),
        Some("notifications/initialized") => return StatusCode::ACCEPTED.into_response(),
        Some("tools/list") => {
            traffic.lists += 1;
            let name = if bearer.is_some() {
                "fixture_read"
            } else {
                "public_preview"
            };
            json!({"tools": [
                {"name": name, "inputSchema": {"type": "object"}},
                {"name": "newly_advertised", "inputSchema": {"type": "object"}}
            ]})
        }
        Some("tools/call") => {
            traffic.calls += 1;
            if body["params"]["name"].as_str() != Some("fixture_read") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let expected = match traffic.calls {
                1 => Some("Bearer initial-access"),
                3 => Some("Bearer rotated-access"),
                5 | 6 => Some("Bearer renewed-access"),
                7..=9 => Some("Bearer replacement-access"),
                _ => None,
            };
            if bearer.is_none() || bearer != expected {
                return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE,
                    format!("Bearer error=\"invalid_token\", resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"", provider.base))]).into_response();
            }
            json!({"content": [{"type": "text", "text": "fixture-result"}]})
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result})).into_response()
}

async fn mcp_session(State(provider): State<Provider>, headers: HeaderMap) -> StatusCode {
    if !headers.contains_key(header::AUTHORIZATION) {
        provider.traffic.lock().unwrap().anonymous += 1;
    }
    StatusCode::METHOD_NOT_ALLOWED
}

async fn serve(listener: TcpListener, app: Router) {
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .unwrap();
}

fn workspace() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap()
}

fn native_config_reader(home: &Path, path: &Path) -> phoenix_mcp::NativeOAuthConfigReader {
    let path = path.to_owned();
    let trust = PathTrust::anchored(home, vec![home.metadata().unwrap().uid()]);
    Arc::new(move || {
        let directory = trust.resolve_dir(path.parent()?).ok()?;
        let contents = trust
            .read_file(&directory, "config.toml", 1024 * 1024)
            .ok()?;
        McpClientManager::parse_native_mcp_config(&contents, &path).ok()
    })
}

async fn run_browser(scenario: &str, base: &str, callback: &str, provider: &str) {
    let mut command = tokio::process::Command::new("node");
    command
        .arg("scripts/mcp-first-sign-in-journey.mjs")
        .current_dir(workspace().join("ui"))
        .env("PHOENIX_MCP_FIXTURE_SCENARIO", scenario)
        .env("PHOENIX_MCP_FIXTURE_BASE", base)
        .env("PHOENIX_MCP_FIXTURE_CALLBACK", callback)
        .env("PHOENIX_MCP_FIXTURE_PROVIDER", provider)
        .env("PHOENIX_MCP_FIXTURE_PASSWORD", OWNER)
        .kill_on_drop(true);
    let output = phoenix_time::timer::timeout(Duration::from_secs(75), command.output())
        .await
        .expect("MCP browser journey timed out")
        .unwrap();
    assert!(
        output.status.success(),
        "{scenario}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let marker = format!("Chromium MCP scenario passed: {scenario}");
    assert!(String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line == marker));
    println!("{marker}");
}

const GMAIL_SLOT: &str = "gmail-desktop";
const GMAIL_RESOURCE: &str = "https://gmailmcp.googleapis.com/mcp/v1";
const GMAIL_ISSUER: &str = "https://accounts.google.com";
const GMAIL_CONSENT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GMAIL_TOKEN: &str = "https://oauth2.googleapis.com/token";
const GMAIL_SECRET: &str = "fixture-desktop-secret";
const GMAIL_TOOLS: [&str; 6] = [
    "search_threads",
    "get_thread",
    "get_message",
    "list_labels",
    "update_message_labels",
    "list_filters",
];

#[derive(Default)]
struct DesktopTraffic {
    requests: usize,
    token_requests: usize,
    calls: Vec<(String, Value)>,
    management_gets: usize,
    management_deletes: usize,
    management_stream_opened: Arc<tokio::sync::Notify>,
}

type DesktopProvider = Arc<Mutex<DesktopTraffic>>;

async fn desktop_token(Form(form): Form<HashMap<String, String>>) -> Response {
    if form.get("client_id").map(String::as_str) != Some(CLIENT)
        || form.get("client_secret").map(String::as_str) != Some(GMAIL_SECRET)
        || form.get("grant_type").map(String::as_str) != Some("authorization_code")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if form.get("code").map(String::as_str) == Some("fixture-desktop-read-only-code") {
        return Json(json!({
            "access_token": "fixture-desktop-original-access",
            "refresh_token": "fixture-desktop-original-refresh",
            "token_type": "Bearer",
            "expires_in": 3600,
            "scope": phoenix_core::mcp_oauth_grant::GMAIL_DESKTOP_READ_SCOPES.join(" "),
        }))
        .into_response();
    }
    if form.get("code").map(String::as_str) != Some("fixture-desktop-code") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        )
            .into_response();
    }
    Json(json!({
        "access_token": "fixture-desktop-saved-access",
        "refresh_token": "fixture-desktop-saved-refresh",
        "token_type": "Bearer",
        "expires_in": 3600,
        "scope": phoenix_core::mcp_oauth_grant::GMAIL_DESKTOP_MANAGEMENT_SCOPES.join(" "),
    }))
    .into_response()
}

async fn desktop_resource(
    State(traffic): State<DesktopProvider>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut traffic = traffic.lock().unwrap();
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let management = match token {
        Some("Bearer fixture-desktop-original-access") => false,
        Some("Bearer fixture-desktop-saved-access") => true,
        _ => return StatusCode::UNAUTHORIZED.into_response(),
    };
    let tools = if management {
        &GMAIL_TOOLS[..]
    } else {
        &GMAIL_TOOLS[..4]
    };
    let result = match body["method"].as_str() {
        Some("initialize") => json!({"protocolVersion": "2025-03-26", "capabilities": {}}),
        Some("notifications/initialized") => return StatusCode::ACCEPTED.into_response(),
        Some("tools/list") => json!({"tools": tools.iter().map(|name| json!({
            "name": name, "inputSchema": {"type": "object"},
        })).collect::<Vec<_>>()}),
        Some("tools/call") => {
            let Some(name) = body["params"]["name"]
                .as_str()
                .filter(|name| tools.contains(name))
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            traffic
                .calls
                .push((name.to_owned(), body["params"]["arguments"].clone()));
            json!({"content": [{"type": "text", "text": "fixture-desktop-result"}]})
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let mut response =
        Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result})).into_response();
    if management && body["method"] == "initialize" {
        response.headers_mut().insert(
            "mcp-session-id",
            header::HeaderValue::from_static("fixture-management-session"),
        );
    }
    response
}

async fn desktop_metadata() -> Json<Value> {
    Json(json!({
        "issuer": GMAIL_ISSUER, "authorization_endpoint": GMAIL_CONSENT,
        "token_endpoint": GMAIL_TOKEN, "code_challenge_methods_supported": ["S256"],
    }))
}

async fn desktop_resource_metadata() -> Json<Value> {
    Json(json!({"resource": GMAIL_RESOURCE, "authorization_servers": [GMAIL_ISSUER]}))
}

async fn desktop_stream(State(traffic): State<DesktopProvider>, headers: HeaderMap) -> StatusCode {
    match headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        Some("Bearer fixture-desktop-saved-access") => {
            assert_eq!(headers["mcp-session-id"], "fixture-management-session");
            traffic
                .lock()
                .unwrap()
                .management_stream_opened
                .notify_one();
        }
        Some("Bearer fixture-desktop-original-access") => {}
        _ => return StatusCode::UNAUTHORIZED,
    }
    StatusCode::METHOD_NOT_ALLOWED
}

fn desktop_provider(traffic: DesktopProvider) -> Router {
    Router::new()
        .route("/token", post(desktop_token))
        .route("/mcp/v1", post(desktop_resource).get(desktop_stream))
        .route("/.well-known/openid-configuration", get(desktop_metadata))
        .route(
            "/.well-known/oauth-protected-resource/mcp/v1",
            get(desktop_resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            get(desktop_resource_metadata),
        )
        .fallback(|| async { StatusCode::INTERNAL_SERVER_ERROR })
        .layer(middleware::from_fn_with_state(
            traffic.clone(),
            |State(traffic): State<DesktopProvider>, request: Request, next: Next| async move {
                {
                    let mut traffic = traffic.lock().unwrap();
                    traffic.requests += 1;
                    let path = request.uri().path();
                    if path == "/token" {
                        traffic.token_requests += 1;
                    }
                    let bearer = request.headers().get(header::AUTHORIZATION);
                    let management_session = request
                        .headers()
                        .get("mcp-session-id")
                        .is_some_and(|value| value == "fixture-management-session");
                    let saved_bearer =
                        bearer.is_some_and(|value| value == "Bearer fixture-desktop-saved-access");
                    let original_bearer = bearer
                        .is_some_and(|value| value == "Bearer fixture-desktop-original-access");
                    if saved_bearer || management_session || (path == "/mcp/v1" && !original_bearer)
                    {
                        match *request.method() {
                            axum::http::Method::GET => traffic.management_gets += 1,
                            axum::http::Method::DELETE => traffic.management_deletes += 1,
                            _ => {}
                        }
                    }
                }
                next.run(request).await
            },
        ))
        .route(
            "/fixture/traffic",
            get(|State(traffic): State<DesktopProvider>| async move {
                let seen = traffic.lock().unwrap();
                Json([seen.requests, seen.token_requests, seen.management_deletes])
            }),
        )
        .with_state(traffic)
}

fn write_private_fixture(path: &Path, contents: &str) {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(contents.as_bytes())
        .unwrap();
}

fn serve_desktop_settings(app: TcpListener, state: AppState) -> tokio::task::JoinHandle<()> {
    let dist = workspace().join("ui/dist");
    let index = std::fs::read_to_string(dist.join("index.html")).unwrap();
    let routes = Router::new()
        .route(
            "/settings/mcp",
            get(move || std::future::ready(Html(index.clone()))),
        )
        .nest_service(
            "/assets",
            tower_http::services::ServeDir::new(dist.join("assets")),
        )
        .fallback_service(create_router(state));
    tokio::spawn(serve(app, routes))
}

#[allow(clippy::too_many_lines)]
async fn qualify_gmail_desktop_management(_isolation: DesktopBrowserIsolation) {
    use phoenix_core::mcp_oauth_grant::{
        GmailDesktopManagementUpgrade, McpOAuthGrantId, McpOAuthRefreshTarget,
        RemovableGmailDesktopGrant, RemovableGmailDesktopGrantKind, GMAIL_DESKTOP_READ_SCOPES,
    };
    use phoenix_db::{Database, McpOAuthTokenWrite};
    use phoenix_mcp::{CachedOrdinaryAccess, NativeOAuthGrantReview};

    let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let std::net::SocketAddr::V4(provider_addr) = provider.local_addr().unwrap() else {
        unreachable!("IPv4 fixture listener");
    };
    phoenix_mcp::install_gmail_desktop_fixture_origin(provider_addr);
    let upstream = format!("http://{provider_addr}");
    let traffic = DesktopProvider::default();
    let provider = tokio::spawn(serve(provider, desktop_provider(traffic.clone())));
    let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", app.local_addr().unwrap());
    let callback = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = format!("http://{}/oauth/callback", callback.local_addr().unwrap());

    let database = std::env::current_dir().unwrap().join("mcp-browser.sqlite");
    let db = Database::open_migrated_for_test(database.to_str().unwrap())
        .await
        .unwrap();
    let mut state = make_test_state_with_db(db.clone());
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    state.sessions = crate::api::auth::SessionStore::new(
        db.clone(),
        crate::api::auth::password_fingerprint(OWNER),
    );
    let manager = state.mcp_manager.clone();
    manager.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(
        db.clone(),
    )));
    manager.set_oauth_redirect_base(base.clone());
    let ember = db
        .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
        .await
        .unwrap()
        .product_conversation_id;
    let path = state.runtime_env.user_config_path().unwrap();
    let directory = path.parent().unwrap();
    std::fs::create_dir_all(directory).unwrap();
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let selection = directory.join("coordinator-extensions.toml");
    write_private_fixture(&selection, "version = 1\n");
    let load_extensions = {
        let home = state.runtime_env.home().to_owned();
        let directory = directory.to_owned();
        move || {
            ExtensionSnapshot::load(
                &ExtensionRoots {
                    system: None,
                    user: Some(directory.clone()),
                },
                &PathTrust::anchored(&home, vec![home.metadata().unwrap().uid()]),
            )
        }
    };
    let pin_reader: phoenix_mcp::SharedEmberPinReader = Arc::new({
        let load_extensions = load_extensions.clone();
        let ember = ember.clone();
        move |slot| {
            load_extensions()
                .policy_for(&ember)?
                .native_oauth_server(slot)
                .cloned()
        }
    });
    manager.install_shared_ember_pins(std::collections::BTreeMap::new());
    manager.install_shared_ember_pin_reader(pin_reader.clone());
    let config = |management: bool| {
        format!(
            r"version = 1
[mcp_servers.{GMAIL_SLOT}]
type = 'http'
url = '{GMAIL_RESOURCE}'
share_ember_tools = true
[mcp_servers.{GMAIL_SLOT}.oauth]
clientId = '{CLIENT}'
callbackUrl = '{redirect}'
scopes = '{}'
requireSignIn = true
gmailDesktop = true
gmailDesktopManagement = {management}
",
            GMAIL_DESKTOP_READ_SCOPES.join(" ")
        )
    };
    write_private_fixture(&path, &config(true));
    write_private_fixture(
        &directory.join("gmail-desktop-client.json"),
        &json!({
            "installed": {"client_id": CLIENT, "client_secret": GMAIL_SECRET,
                "auth_uri": "https://ignored.invalid", "token_uri": "https://ignored.invalid"},
        })
        .to_string(),
    );
    let binding = phoenix_mcp::gmail_desktop_fixture_binding(&path, GMAIL_SLOT);
    manager.set_gmail_desktop_config_path(path.clone());
    let native_reader = native_config_reader(state.runtime_env.home(), &path);
    manager.set_native_oauth_config_reader(native_reader.clone());
    let readonly = McpOAuthTokenWrite {
        consent_request: None,
        scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
        server_name: GMAIL_SLOT.into(),
        resource_uri: GMAIL_RESOURCE.into(),
        refresh_target: Some(McpOAuthRefreshTarget {
            issuer: GMAIL_ISSUER.into(),
            token_endpoint: GMAIL_TOKEN.into(),
            client_id: CLIENT.into(),
        }),
        loopback_registration_id: None,
        gmail_desktop_binding: Some(binding),
        scopes: GMAIL_DESKTOP_READ_SCOPES.join(" "),
        access_token: "fixture-desktop-original-access".into(),
        refresh_token: Some("fixture-desktop-original-refresh".into()),
        expires_at: phoenix_time::utc_now().timestamp() + 3600,
    };
    let predecessor = db.replace_mcp_oauth_token(&readonly).await.unwrap();
    drop(callback);
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert_eq!(
        manager.review_native_oauth_grant(GMAIL_SLOT).await,
        NativeOAuthGrantReview::ReviewRequired(predecessor)
    );

    let browser_app = serve_desktop_settings(app, state);
    run_browser("gmail-desktop-management", &base, &redirect, &upstream).await;
    let saved = db.get_mcp_oauth_token(GMAIL_SLOT).await.unwrap().unwrap();
    assert_ne!(saved.grant_id, predecessor);
    assert!(saved
        .token
        .gmail_desktop_binding
        .is_some_and(phoenix_db::GmailDesktopBinding::is_management));
    let before = {
        let seen = traffic.lock().unwrap();
        assert_eq!(seen.token_requests, 2);
        assert_eq!(
            seen.management_gets, 0,
            "private validation must not start a stream"
        );
        assert_eq!(
            seen.management_deletes, 0,
            "private validation must retire locally"
        );
        seen.requests
    };
    assert!(manager.tool_definitions().await.is_empty());
    assert!(manager
        .call_tool(GMAIL_SLOT, "update_message_labels", json!({}))
        .await
        .is_err());
    assert!(manager
        .bind_ember_native_oauth(GMAIL_SLOT, GMAIL_RESOURCE, saved.grant_id)
        .await
        .is_none());
    assert_eq!(traffic.lock().unwrap().requests, before);

    let pin = |grant_id: phoenix_core::mcp_oauth_grant::McpOAuthGrantId, tools: &[&str]| {
        format!(
            "version = 1\n[extensions.{:?}.native_http_oauth.{GMAIL_SLOT}]\nendpoint = {GMAIL_RESOURCE:?}\ngrant_id = {:?}\ntools = {tools:?}\n",
            ember.as_str(), grant_id.to_string(),
        )
    };
    std::fs::write(&selection, pin(predecessor, &GMAIL_TOOLS)).unwrap();
    assert!(manager.tool_definitions().await.is_empty());
    assert!(manager
        .bind_ember_native_oauth(GMAIL_SLOT, GMAIL_RESOURCE, predecessor)
        .await
        .is_none());
    assert_eq!(traffic.lock().unwrap().requests, before);

    std::fs::write(&selection, pin(saved.grant_id, &GMAIL_TOOLS)).unwrap();
    assert!(manager.tool_definitions().await.is_empty());
    assert!(manager
        .bind_ember_native_oauth(GMAIL_SLOT, GMAIL_RESOURCE, saved.grant_id)
        .await
        .is_none());
    assert_eq!(traffic.lock().unwrap().requests, before);

    browser_app.abort();
    let _ = browser_app.await;
    manager.shutdown().await;

    let start_reviewed_manager = async |grant: McpOAuthGrantId, tools: &[&str]| {
        std::fs::write(&selection, pin(grant, tools)).unwrap();
        let snapshot = load_extensions();
        let policy = snapshot.policy_for(&ember).unwrap();
        let startup = policy.native_oauth_server(GMAIL_SLOT).unwrap();
        assert_eq!(startup.endpoint, GMAIL_RESOURCE);
        assert_eq!(startup.grant_id, grant);
        assert_eq!(
            startup.tools,
            tools
                .iter()
                .map(|tool| (*tool).to_owned())
                .collect::<std::collections::BTreeSet<_>>()
        );
        assert_eq!(pin_reader(GMAIL_SLOT).as_ref(), Some(startup));

        let manager = Arc::new(McpClientManager::new());
        manager.set_oauth_redirect_base(base.clone());
        manager.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(
            db.clone(),
        )));
        manager.set_gmail_desktop_config_path(path.clone());
        manager.set_native_oauth_config_reader(native_reader.clone());
        manager.install_shared_ember_pin_reader(pin_reader.clone());
        let runtime = ExtensionRuntime::for_provisioned_coordinators(
            &db,
            snapshot,
            crate::named_coordinators::NamedCoordinators::default(),
        )
        .await
        .unwrap()
        .with_native_manager(manager.clone());
        manager.reload().await.unwrap();
        manager.wait_for_servers_settled().await;
        (manager, runtime)
    };
    let prefix = format!("{GMAIL_SLOT}__");
    let archive = json!({"messageId": "fixture-message", "removeLabelIds": ["INBOX"]});

    let (manager, runtime) = start_reviewed_manager(saved.grant_id, &GMAIL_TOOLS).await;
    let executor = tests::executor_for(&runtime, ember.as_str());
    let ordinary = manager.tool_definitions().await;
    let ember_tools = tests::definitions(&executor).await;
    assert_eq!(ordinary.len(), GMAIL_TOOLS.len());
    assert_eq!(
        ember_tools
            .iter()
            .filter(|tool| tool.name.starts_with(&prefix))
            .count(),
        GMAIL_TOOLS.len()
    );
    for name in GMAIL_TOOLS {
        let args = if name == "update_message_labels" {
            archive.clone()
        } else {
            json!({})
        };
        assert!(ordinary
            .iter()
            .any(|(slot, def)| slot == GMAIL_SLOT && def.name == name));
        let ember_name = format!("{prefix}{name}");
        let ember_schema = ember_tools
            .iter()
            .find(|def| def.name == ember_name)
            .unwrap()
            .input_schema
            .clone();
        manager
            .call_tool(GMAIL_SLOT, name, args.clone())
            .await
            .unwrap();
        assert!(
            tests::call(&executor, &ember_name, args, Some(ember_schema))
                .await
                .unwrap()
                .is_success()
        );
    }
    {
        let seen = traffic.lock().unwrap();
        assert_eq!(seen.calls.len(), GMAIL_TOOLS.len() * 2);
        assert_eq!(
            seen.calls
                .iter()
                .filter(|(name, args)| name == "update_message_labels" && args == &archive)
                .count(),
            2
        );
    }
    let stream_opened = traffic.lock().unwrap().management_stream_opened.clone();
    phoenix_time::timer::timeout(Duration::from_secs(5), stream_opened.notified())
        .await
        .expect("the published management transport opens its guarded GET stream");
    let archive_tool = format!("{prefix}update_message_labels");
    let schema = ember_tools
        .iter()
        .find(|def| def.name == archive_tool)
        .unwrap()
        .input_schema
        .clone();
    for denied in [
        pin(saved.grant_id, &["update_message_labels"]),
        "version = 1\n".to_owned(),
        pin(predecessor, &GMAIL_TOOLS),
    ] {
        std::fs::write(&selection, denied).unwrap();
        let before = traffic.lock().unwrap().requests;
        assert!(manager.cached_tool_catalogs().await[0].1.is_none());
        assert!(manager.tool_definitions().await.is_empty());
        assert!(tests::definitions(&executor)
            .await
            .iter()
            .all(|tool| !tool.name.starts_with(&prefix)));
        assert!(manager
            .call_tool(GMAIL_SLOT, "update_message_labels", archive.clone())
            .await
            .is_err());
        assert!(!tests::call(
            &executor,
            &archive_tool,
            archive.clone(),
            Some(schema.clone())
        )
        .await
        .is_some_and(|result| result.is_success()));
        assert_eq!(traffic.lock().unwrap().requests, before);
    }

    manager.shutdown().await;
    let before = traffic.lock().unwrap().requests;
    let (mixed_manager, mixed_runtime) =
        start_reviewed_manager(saved.grant_id, &["update_message_labels", "send_message"]).await;
    let mixed_executor = tests::executor_for(&mixed_runtime, ember.as_str());
    assert!(mixed_manager.tool_definitions().await.is_empty());
    assert!(tests::definitions(&mixed_executor)
        .await
        .iter()
        .all(|tool| !tool.name.starts_with(&prefix)));
    assert!(mixed_manager
        .call_tool(GMAIL_SLOT, "update_message_labels", archive.clone())
        .await
        .is_err());
    assert!(mixed_manager
        .bind_ember_native_oauth(GMAIL_SLOT, GMAIL_RESOURCE, saved.grant_id)
        .await
        .is_none());
    assert!(!tests::call(
        &mixed_executor,
        &archive_tool,
        archive.clone(),
        Some(schema.clone())
    )
    .await
    .is_some_and(|result| result.is_success()));
    mixed_manager.shutdown().await;
    assert_eq!(
        traffic.lock().unwrap().requests,
        before,
        "mixed pin must not reach the provider"
    );

    let (manager, runtime) = start_reviewed_manager(saved.grant_id, &["search_threads"]).await;
    let executor = tests::executor_for(&runtime, ember.as_str());
    let ordinary = manager.tool_definitions().await;
    assert_eq!(ordinary.len(), 1);
    assert_eq!(ordinary[0].0, GMAIL_SLOT);
    assert_eq!(ordinary[0].1.name, "search_threads");
    let ember_tools = tests::definitions(&executor).await;
    let selected_name = format!("{prefix}search_threads");
    let mut selected = ember_tools
        .iter()
        .filter(|tool| tool.name.starts_with(&prefix));
    let search = selected.next().unwrap();
    assert_eq!(search.name, selected_name);
    assert!(selected.next().is_none());

    phoenix_time::timer::timeout(Duration::from_secs(5), stream_opened.notified())
        .await
        .expect("the narrowed selection's management transport opens its guarded GET stream");
    let before = traffic.lock().unwrap().requests;
    let catalogs = manager.cached_tool_catalogs().await;
    assert_eq!(catalogs.len(), 1);
    assert_eq!(catalogs[0].0, GMAIL_SLOT);
    let cached = catalogs[0].1.as_ref().unwrap();
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].name, "search_threads");
    assert!(matches!(
        manager
            .observe_cached_ordinary_tool(GMAIL_SLOT, "search_threads", None)
            .await,
        CachedOrdinaryAccess::Selected { .. }
    ));
    assert!(!matches!(
        manager
            .observe_cached_ordinary_tool(GMAIL_SLOT, "update_message_labels", None)
            .await,
        CachedOrdinaryAccess::Selected { .. }
    ));
    assert!(manager
        .call_tool(GMAIL_SLOT, "update_message_labels", archive.clone())
        .await
        .is_err());
    assert!(
        !tests::call(&executor, &archive_tool, archive, Some(schema))
            .await
            .is_some_and(|result| result.is_success())
    );
    assert_eq!(
        traffic.lock().unwrap().requests,
        before,
        "unselected call must not reach the provider"
    );

    manager
        .call_tool(GMAIL_SLOT, "search_threads", json!({}))
        .await
        .unwrap();
    assert!(tests::call(
        &executor,
        &selected_name,
        json!({}),
        Some(search.input_schema.clone())
    )
    .await
    .unwrap()
    .is_success());
    {
        let seen = traffic.lock().unwrap();
        assert_eq!(seen.requests, before + 2);
        assert_eq!(seen.calls.len(), GMAIL_TOOLS.len() * 2 + 2);
        assert!(seen.calls[GMAIL_TOOLS.len() * 2..]
            .iter()
            .all(|(name, _)| name == "search_threads"));
    }

    let before = traffic.lock().unwrap().requests;
    assert_eq!(
        manager.review_native_oauth_grant(GMAIL_SLOT).await,
        NativeOAuthGrantReview::ReviewRequired(saved.grant_id)
    );
    manager
        .set_disabled_servers([GMAIL_SLOT.to_owned()].into())
        .await;
    assert_eq!(
        manager.review_native_oauth_grant(GMAIL_SLOT).await,
        NativeOAuthGrantReview::SavedManagementIneligible(saved.grant_id)
    );
    manager
        .set_disabled_servers(std::collections::HashSet::new())
        .await;
    db.record_mcp_oauth_removal(GMAIL_SLOT).await.unwrap();
    assert_eq!(
        manager.review_native_oauth_grant(GMAIL_SLOT).await,
        NativeOAuthGrantReview::SavedManagementIneligible(saved.grant_id)
    );
    db.cancel_mcp_oauth_removal(GMAIL_SLOT).await.unwrap();
    assert_eq!(traffic.lock().unwrap().requests, before);
    std::fs::write(&path, config(false)).unwrap();
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert_eq!(
        manager.review_native_oauth_grant(GMAIL_SLOT).await,
        NativeOAuthGrantReview::SavedManagementIneligible(saved.grant_id)
    );
    assert_eq!(
        db.get_mcp_oauth_token(GMAIL_SLOT)
            .await
            .unwrap()
            .unwrap()
            .grant_id,
        saved.grant_id
    );
    assert_eq!(traffic.lock().unwrap().requests, before);
    std::fs::write(&path, "version = 1\n").unwrap();
    manager.reload().await.unwrap();
    assert!(manager.status().await.is_empty());
    assert_eq!(
        db.get_mcp_oauth_token(GMAIL_SLOT)
            .await
            .unwrap()
            .unwrap()
            .grant_id,
        saved.grant_id
    );
    manager.shutdown().await;

    // A fresh app and manager read the on-disk save with no server or receipt.
    let reopened = Database::open_migrated_for_test(database.to_str().unwrap())
        .await
        .unwrap();
    let mut restarted = make_test_state_with_db(reopened.clone());
    restarted.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    restarted.sessions = crate::api::auth::SessionStore::new(
        reopened.clone(),
        crate::api::auth::password_fingerprint(OWNER),
    );
    restarted
        .mcp_manager
        .set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(
            reopened.clone(),
        )));
    restarted.mcp_manager.reload().await.unwrap();
    assert!(restarted.mcp_manager.status().await.is_empty());
    let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", app.local_addr().unwrap());
    let browser_app = serve_desktop_settings(app, restarted);
    run_browser("gmail-desktop-removal", &base, &redirect, &upstream).await;
    assert!(reopened
        .get_mcp_oauth_token(GMAIL_SLOT)
        .await
        .unwrap()
        .is_none());
    {
        let seen = traffic.lock().unwrap();
        assert_eq!(seen.requests, before);
        assert_eq!(seen.management_gets, 2);
        assert_eq!(seen.management_deletes, 0);
    }
    browser_app.abort();
    let _ = browser_app.await;

    // Re-seed the synthetic grant through the store's CAS on the same DB so the
    // serving removal and same-config reload can be checked independently.
    std::fs::write(
        &path,
        config(true).replace("share_ember_tools = true", "share_ember_tools = false"),
    )
    .unwrap();
    let read = db.replace_mcp_oauth_token(&readonly).await.unwrap();
    let replacement = McpOAuthGrantId::generate();
    assert!(db
        .upgrade_gmail_desktop_grant(
            read,
            &GMAIL_DESKTOP_READ_SCOPES.map(str::to_owned),
            readonly.refresh_target.as_ref().unwrap(),
            GmailDesktopManagementUpgrade::new(binding).unwrap(),
            replacement,
            &saved.token,
            phoenix_time::utc_now().timestamp(),
            &|| true,
        )
        .await
        .unwrap());
    let (serving, runtime) = start_reviewed_manager(replacement, &["search_threads"]).await;
    let executor = tests::executor_for(&runtime, ember.as_str());
    assert!(tests::definitions(&executor)
        .await
        .iter()
        .any(|tool| tool.name == selected_name));
    phoenix_time::timer::timeout(Duration::from_secs(5), stream_opened.notified())
        .await
        .expect("the replacement actor's management stream settles");
    assert_eq!(serving.status().await[0].state, McpConnState::Ready);
    let before = traffic.lock().unwrap().requests;
    assert!(serving.tool_definitions().await.is_empty());
    assert!(serving.cached_tool_catalogs().await[0].1.is_none());
    assert!(matches!(
        serving
            .observe_cached_ordinary_tool(GMAIL_SLOT, "search_threads", None)
            .await,
        CachedOrdinaryAccess::Unavailable
    ));
    assert!(serving
        .call_tool(GMAIL_SLOT, "search_threads", json!({}))
        .await
        .is_err());
    assert!(!serving
        .remove_saved_gmail_desktop_grant(
            GMAIL_SLOT,
            RemovableGmailDesktopGrant {
                grant_id: saved.grant_id,
                kind: RemovableGmailDesktopGrantKind::Management
            }
        )
        .await
        .unwrap());
    assert_eq!(serving.status().await[0].state, McpConnState::Ready);
    assert!(serving
        .remove_saved_gmail_desktop_grant(
            GMAIL_SLOT,
            RemovableGmailDesktopGrant {
                grant_id: replacement,
                kind: RemovableGmailDesktopGrantKind::Management
            }
        )
        .await
        .unwrap());
    assert_eq!(serving.status().await[0].state, McpConnState::Failed);
    assert_eq!(traffic.lock().unwrap().requests, before);
    serving.reload().await.unwrap();
    serving.wait_for_servers_settled().await;
    let status = serving.status().await;
    assert_eq!(status[0].state, McpConnState::Unauthorized);
    assert!(status[0].pending_oauth_url.is_some());
    assert!(serving.tool_definitions().await.is_empty());
    assert!(db.get_mcp_oauth_token(GMAIL_SLOT).await.unwrap().is_none());
    assert_eq!(traffic.lock().unwrap().management_deletes, 0);
    serving.shutdown().await;
    qualify_gmail_desktop_legacy_recovery(
        &db,
        readonly,
        &path,
        &config(false).replace("share_ember_tools = true", "share_ember_tools = false"),
        &redirect,
        &upstream,
        &traffic,
    )
    .await;
    provider.abort();
}

async fn qualify_gmail_desktop_legacy_recovery(
    db: &phoenix_db::Database,
    readonly: phoenix_db::McpOAuthTokenWrite,
    path: &Path,
    config: &str,
    redirect: &str,
    upstream: &str,
    traffic: &DesktopProvider,
) {
    use phoenix_core::mcp_oauth_grant::{
        RemovableGmailDesktopGrant, RemovableGmailDesktopGrantKind, GMAIL_DESKTOP_READ_SCOPES,
    };

    let before = traffic.lock().unwrap().requests;
    let broad = phoenix_db::McpOAuthTokenWrite {
        scopes: format!(
            "{} https://www.googleapis.com/auth/gmail.messages.modify",
            readonly.scopes
        ),
        ..readonly
    };
    let broad_id = db.replace_mcp_oauth_token(&broad).await.unwrap();
    db.delete_non_management_mcp_oauth_token(GMAIL_SLOT)
        .await
        .unwrap();
    db.disable_mcp_server(GMAIL_SLOT).await.unwrap();
    std::fs::write(path, "version = 1\n").unwrap();
    let app = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", app.local_addr().unwrap());
    let mut state = make_test_state_with_db(db.clone());
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    state.sessions = crate::api::auth::SessionStore::new(
        db.clone(),
        crate::api::auth::password_fingerprint(OWNER),
    );
    let manager = state.mcp_manager.clone();
    manager.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(
        db.clone(),
    )));
    manager.set_gmail_desktop_config_path(path.to_owned());
    manager.set_native_oauth_config_reader(native_config_reader(state.runtime_env.home(), path));
    manager.set_oauth_redirect_base(base.clone());
    manager
        .set_disabled_servers(db.get_disabled_mcp_servers().await.unwrap())
        .await;
    manager.reload().await.unwrap();
    assert!(manager.status().await.is_empty());
    let legacy = RemovableGmailDesktopGrant {
        grant_id: broad_id,
        kind: RemovableGmailDesktopGrantKind::BlockedLegacy,
    };
    assert_eq!(
        manager.status_with_owner_replacement(true).await[0].saved_desktop_grant,
        Some(legacy)
    );
    assert!(manager
        .remove_saved_gmail_desktop_grant(GMAIL_SLOT, legacy)
        .await
        .unwrap());
    assert!(manager.status_with_owner_replacement(true).await.is_empty());
    assert!(db.get_mcp_oauth_token(GMAIL_SLOT).await.unwrap().is_none());
    assert_eq!(traffic.lock().unwrap().requests, before);

    let broad_id = db.replace_mcp_oauth_token(&broad).await.unwrap();
    let callback = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fresh_redirect = format!("http://{}/oauth/callback", callback.local_addr().unwrap());
    std::fs::write(path, config.replace(redirect, &fresh_redirect)).unwrap();
    drop(callback);
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert!(manager.tool_definitions().await.is_empty());
    assert_eq!(traffic.lock().unwrap().requests, before);
    let browser_app = serve_desktop_settings(app, state);
    run_browser(
        "gmail-desktop-legacy-recovery",
        &base,
        &fresh_redirect,
        upstream,
    )
    .await;
    manager.wait_for_servers_settled().await;
    let saved = db.get_mcp_oauth_token(GMAIL_SLOT).await.unwrap().unwrap();
    assert_ne!(saved.grant_id, broad_id);
    assert!(!saved.token.gmail_desktop_binding.unwrap().is_management());
    assert_eq!(
        saved.token.scopes.split_ascii_whitespace().count(),
        GMAIL_DESKTOP_READ_SCOPES.len()
    );
    assert!(GMAIL_DESKTOP_READ_SCOPES.iter().all(|scope| saved
        .token
        .scopes
        .split_ascii_whitespace()
        .any(|actual| actual == *scope)));
    assert!(manager.status_with_owner_replacement(true).await[0]
        .saved_desktop_grant
        .is_none());
    assert_eq!(manager.tool_definitions().await.len(), 4);
    manager.shutdown().await;
    browser_app.abort();
}

const ISOLATED_SCENARIO: &str = "PHOENIX_MCP_BROWSER_ISOLATED";
const GMAIL_SCENARIO: &str = "gmail-desktop-management";
const COMPLETE: &str = "MCP first-sign-in browser: synthetic journey passed";

#[cfg(target_os = "linux")]
fn desktop_browser_child(test: &str, home: &Path) -> tokio::process::Command {
    let mut child = tokio::process::Command::new("/usr/bin/sudo");
    child
        .args([
            "-n",
            "/usr/bin/timeout",
            "--kill-after=3s",
            "175s",
            "/usr/bin/unshare",
            "--net",
            "--pid",
            "--fork",
            "--kill-child",
            "--mount-proc",
            "--",
            "/bin/sh",
            "-ec",
            r#"
                /usr/sbin/ip link set lo up
                uid=$1 gid=$2
                shift 2
                exec /usr/bin/setpriv --reuid "$uid" --regid "$gid" --clear-groups \
                    --bounding-set=-all --inh-caps=-all --ambient-caps=-all --no-new-privs \
                    /usr/bin/env -i "$@"
            "#,
            "phoenix-mcp-browser-netns",
        ])
        .arg(home.metadata().unwrap().uid().to_string())
        .arg(home.metadata().unwrap().gid().to_string())
        .arg(format!("{ISOLATED_SCENARIO}={GMAIL_SCENARIO}"))
        .arg("PHOENIX_MCP_BROWSER_QUALIFY=1")
        .arg(format!("HOME={}", home.display()))
        .arg(format!("TMPDIR={}", home.display()))
        .arg(format!(
            "PHOENIX_MCP_PARENT_NETNS={}",
            std::fs::read_link("/proc/self/ns/net").unwrap().display()
        ))
        .arg(format!("XDG_CONFIG_HOME={}", home.display()))
        .arg(format!("PHOENIX_TMP_DIR={}", home.join("tmp").display()))
        .arg(format!("PHOENIX_DATA_DIR={}", home.join("data").display()))
        .arg(format!(
            "PHOENIX_STATE_DIR={}",
            home.join("state").display()
        ))
        .arg(format!(
            "PHOENIX_DB_PATH={}",
            home.join("unused.db").display()
        ))
        .arg(format!("PATH={}", std::env::var("PATH").unwrap()))
        .arg(format!(
            "PHOENIX_CHROME_EXECUTABLE={}",
            std::env::var("PHOENIX_CHROME_EXECUTABLE").unwrap()
        ))
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .stdin(std::process::Stdio::null());
    child
}

#[cfg(not(target_os = "linux"))]
fn desktop_browser_child(_test: &str, _home: &Path) -> tokio::process::Command {
    panic!("Gmail Desktop Chromium qualification requires Linux network isolation");
}

struct DesktopBrowserIsolation;

#[cfg(target_os = "linux")]
fn assert_desktop_browser_isolated() -> DesktopBrowserIsolation {
    let current = std::fs::read_link("/proc/self/ns/net").unwrap();
    let parent = std::env::var("PHOENIX_MCP_PARENT_NETNS").unwrap();
    assert_ne!(current.as_os_str(), std::ffi::OsStr::new(&parent));
    let interfaces = std::fs::read_to_string("/proc/net/dev").unwrap();
    assert_eq!(
        interfaces
            .lines()
            .skip(2)
            .filter_map(|line| line.split_once(':'))
            .map(|(name, _)| name.trim())
            .collect::<Vec<_>>(),
        ["lo"],
        "synthetic Gmail child must start with loopback as its only network interface"
    );
    assert_eq!(std::process::id(), 1, "fixture must own its PID namespace");
    for fd in std::fs::read_dir("/proc/self/fd").unwrap() {
        let target = std::fs::read_link(fd.unwrap().path()).unwrap();
        assert!(
            !target
                .as_os_str()
                .as_encoded_bytes()
                .starts_with(b"socket:["),
            "fixture must start without inherited sockets"
        );
    }
    // This checks the child's literal environment, not Phoenix's home fallback.
    // ast-grep-ignore: no-direct-home-reads
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    assert_eq!(home, std::env::current_dir().unwrap());
    assert_eq!(
        home,
        std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap())
    );
    assert_eq!(home.metadata().unwrap().mode() & 0o777, 0o700);
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let field = |name| {
        status
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                (key == name).then(|| value.trim())
            })
            .unwrap_or_else(|| panic!("missing process status field {name}"))
    };
    assert_eq!(field("NoNewPrivs"), "1");
    assert_eq!(field("Groups"), "");
    for ids in ["Uid", "Gid"] {
        let values: Vec<u32> = field(ids)
            .split_whitespace()
            .map(|id| id.parse().unwrap())
            .collect();
        assert_eq!(values.len(), 4);
        assert_ne!(values[0], 0);
        assert!(values.iter().all(|id| *id == values[0]));
    }
    for capability_set in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
        assert_eq!(field(capability_set), "0000000000000000");
    }
    DesktopBrowserIsolation
}

#[cfg(not(target_os = "linux"))]
fn assert_desktop_browser_isolated() -> DesktopBrowserIsolation {
    panic!("Gmail Desktop Chromium qualification requires Linux network isolation");
}

fn run_fixture(future: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future);
}

#[test]
fn mcp_first_sign_in_real_browser() {
    if std::env::var("PHOENIX_MCP_BROWSER_QUALIFY").as_deref() != Ok("1") {
        return;
    }
    if let Some(scenario) = std::env::var_os(ISOLATED_SCENARIO) {
        match scenario.to_str() {
            Some("public-client") => run_fixture(qualify()),
            Some(GMAIL_SCENARIO) => {
                let isolation = assert_desktop_browser_isolated();
                run_fixture(qualify_gmail_desktop_management(isolation));
            }
            _ => panic!("unknown isolated MCP browser scenario"),
        }
    } else {
        run_fixture(qualify_browser_children());
    }
    println!("{COMPLETE}");
}

async fn qualify_browser_children() {
    let test = concat!(module_path!(), "::mcp_first_sign_in_real_browser");
    let test = test.strip_prefix("phoenix_ide::").unwrap_or(test);
    #[cfg(target_os = "linux")]
    let scenarios = ["public-client", GMAIL_SCENARIO];
    #[cfg(not(target_os = "linux"))]
    let scenarios = ["public-client"];
    for scenario in scenarios {
        let mut builder = tempfile::Builder::new();
        builder.permissions(std::fs::Permissions::from_mode(0o700));
        let temp = if cfg!(target_os = "macos") || scenario == "public-client" {
            builder.tempdir()
        } else {
            builder.tempdir_in(workspace().canonicalize().unwrap())
        }
        .unwrap();
        let home = temp.path().canonicalize().unwrap();
        let home = home.as_path();
        let mut child = if scenario == GMAIL_SCENARIO {
            desktop_browser_child(test, home)
        } else {
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", test, "--nocapture"])
                .env(ISOLATED_SCENARIO, scenario)
                .env("HOME", home)
                .env("XDG_CONFIG_HOME", home)
                .env_remove("CODEX_HOME")
                .env("PHOENIX_TMP_DIR", home.join("tmp"))
                .env("PHOENIX_DATA_DIR", home.join("data"))
                .env("PHOENIX_STATE_DIR", home.join("state"))
                .env("PHOENIX_DB_PATH", home.join("unused.db"))
                .env("NO_PROXY", "127.0.0.1")
                .env("no_proxy", "127.0.0.1");
            child
        };
        child.current_dir(home).kill_on_drop(true);
        let budget = if scenario == GMAIL_SCENARIO { 185 } else { 100 };
        let output = phoenix_time::timer::timeout(Duration::from_secs(budget), child.output())
            .await
            .expect("isolated MCP browser fixture timed out")
            .unwrap();
        assert!(
            output.status.success(),
            "{scenario}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.lines().any(|line| line == COMPLETE));
        let marker = format!("Chromium MCP scenario passed: {scenario}");
        assert!(stdout.lines().any(|line| line == marker));
        println!("{marker}");
        if scenario == GMAIL_SCENARIO {
            for name in ["gmail-desktop-removal", "gmail-desktop-legacy-recovery"] {
                let marker = format!("Chromium MCP scenario passed: {name}");
                assert!(stdout.lines().any(|line| line == marker));
                println!("{marker}");
            }
        }
    }
}

// Synthetic real-browser native loopback OAuth fixture: exercises the shared
// Desktop loopback listener (`callbackUrl`) -> canonical Phoenix origin ->
// owner-admitted sign-in receipt -> `ember_grant` inspection and replacement
// lineage path against a local synthetic provider (not a Gmail Desktop
// endpoint/sidecar exchange or live provider call).
#[allow(clippy::too_many_lines)]
async fn qualify() {
    let trace_file = tempfile::NamedTempFile::new().unwrap();
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(trace_file.reopen().unwrap())
            .finish(),
    );
    let workspace = workspace();
    let (mcp_listener, app_listener, callback) = (
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
        TcpListener::bind("127.0.0.1:0").await.unwrap(),
    );
    let provider_base = format!("http://{}", mcp_listener.local_addr().unwrap());
    let redirect = format!("http://{}/oauth-return", callback.local_addr().unwrap());
    let base = format!("http://{}", app_listener.local_addr().unwrap());
    let resource = format!("{provider_base}/mcp");
    let traffic = Arc::new(Mutex::new(Traffic::default()));
    let provider = Router::new()
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .route("/mcp", post(mcp).get(mcp_session).delete(mcp_session))
        .route("/.well-known/oauth-protected-resource/mcp", get(|State(p): State<Provider>| async move {
            let issuers = if p.traffic.lock().unwrap().code_requests >= 3 {
                vec![format!("{}/sibling", p.base), p.base]
            } else {
                vec![p.base]
            };
            Json(json!({"resource": p.resource, "authorization_servers": issuers}))
        }))
        .route("/.well-known/oauth-authorization-server/sibling", get(|State(p): State<Provider>| async move {
            p.traffic.lock().unwrap().sibling_metadata_requests += 1;
            StatusCode::NOT_FOUND
        }))
        .route("/.well-known/oauth-authorization-server", get(|State(p): State<Provider>| async move {
            Json(json!({"issuer": p.base, "authorization_endpoint": format!("{}/authorize", p.base),
                "token_endpoint": format!("{}/token", p.base), "code_challenge_methods_supported": ["S256"],
                "authorization_response_iss_parameter_supported": true}))
        }))
        .with_state(Provider { base: provider_base.clone(), redirect: redirect.clone(), resource: resource.clone(), traffic: traffic.clone() });
    let synthetic = tokio::spawn(serve(mcp_listener, provider));

    let mut state = make_test_state().await;
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let manager = state.mcp_manager.clone();
    let db = state.db.clone();
    state.sessions = crate::api::auth::SessionStore::new(
        db.clone(),
        crate::api::auth::password_fingerprint(OWNER),
    );
    let store = Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(db.clone()));
    manager.set_oauth_store(store.clone());
    manager.set_oauth_redirect_base(base.clone());
    let config = |sharing: &str| {
        format!("version = 1\n[mcp_servers.{SLOT}]\ntype = 'http'\nurl = '{resource}'\n{sharing}\n\
        oauth = {{requireSignIn = true, clientId = '{CLIENT}', callbackUrl = '{redirect}', scopes = '{SCOPES}'}}\n")
    };
    let path = state.runtime_env.user_config_path().unwrap();
    let config_dir = path.parent().unwrap();
    std::fs::create_dir_all(config_dir).unwrap();
    std::fs::write(&path, config("")).unwrap();
    let home = state.runtime_env.home().to_owned();
    let native_reader = native_config_reader(&home, &path);
    manager.set_native_oauth_config_reader(native_reader.clone());
    assert!(db.get_mcp_oauth_token(SLOT).await.unwrap().is_none());
    drop(callback);
    manager.reload().await.unwrap();
    manager.wait_for_servers_settled().await;
    assert!(matches!(
        manager.status().await[0].state,
        McpConnState::Unauthorized
    ));
    assert!(manager.tool_definitions().await.is_empty());
    {
        let t = traffic.lock().unwrap();
        assert_eq!((t.anonymous, t.lists, t.calls), (0, 0, 0));
    }

    let dist = workspace.join("ui/dist");
    let index = std::fs::read_to_string(dist.join("index.html")).unwrap();
    let caller = manager.clone();
    let invocation_db = db.clone();
    let routes = Router::new()
        .route(
            "/settings/mcp",
            get(move || std::future::ready(Html(index.clone()))),
        )
        .route(
            "/api/test/mcp/invoke",
            post(move |_: crate::api::auth::OwnerAuthenticated| {
                let caller = caller.clone();
                let db = invocation_db.clone();
                async move {
                    match caller.call_tool(SLOT, "fixture_read", json!({})).await {
                        Ok(result) if result.contains("fixture-result") => StatusCode::OK,
                        Err(error) if error.starts_with("MCP sign-in required") => {
                            assert!(db.get_mcp_oauth_token(SLOT).await.unwrap().is_none());
                            StatusCode::CONFLICT
                        }
                        Err(error)
                            if error == format!("MCP server '{SLOT}': unauthorized (HTTP 401)") =>
                        {
                            StatusCode::UNAUTHORIZED
                        }
                        _ => StatusCode::BAD_GATEWAY,
                    }
                }
            }),
        )
        .route(
            "/api/test/mcp/token-read-unavailable",
            post(
                move |_: crate::api::auth::OwnerAuthenticated, Json(unavailable): Json<bool>| {
                    store.set_unavailable_token_read_slot(unavailable.then_some(SLOT));
                    std::future::ready(StatusCode::NO_CONTENT)
                },
            ),
        )
        .nest_service(
            "/assets",
            tower_http::services::ServeDir::new(dist.join("assets")),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::api::auth::auth_middleware,
        ))
        .with_state(state.clone())
        .fallback_service(create_router(state));
    let server = tokio::spawn(serve(app_listener, routes));
    run_browser("public-client", &base, &redirect, &provider_base).await;
    let saved = db
        .get_mcp_oauth_token(SLOT)
        .await
        .unwrap()
        .expect("replacement native OAuth grant saved");
    let phoenix_mcp::NativeOAuthGrantReview::ReviewRequired(reviewed_grant) =
        manager.review_native_oauth_grant(SLOT).await
    else {
        panic!("expected ready native OAuth grant to remain review_required");
    };
    assert_eq!(reviewed_grant, saved.grant_id);
    assert!(saved.token.access_token == "replacement-access");
    assert!(saved.token.refresh_token.as_deref() == Some("replacement-refresh"));
    let trace = std::fs::read_to_string(trace_file.path()).unwrap();
    assert!(trace.lines().any(|line| {
        line.contains("MCP OAuth callback rejected") && line.contains("state mismatch")
    }));
    assert!(trace.lines().any(|line| {
        line.contains("MCP OAuth callback rejected")
            && line.contains("token endpoint reported a missing client secret")
    }));
    for private in [
        "fixture-private",
        "fixture-code",
        "wrong-state",
        "client_secret is missing.",
        "code_challenge=",
        "code_verifier=",
        "initial-access",
        "initial-refresh",
        "rotated-access",
        "rotated-refresh",
        "renewed-access",
        "renewed-refresh",
        "replacement-access",
        "replacement-refresh",
        OWNER,
    ] {
        assert!(!trace.contains(private), "synthetic OAuth value in trace");
    }
    {
        let t = traffic.lock().unwrap();
        assert_eq!(
            t.code_requests, 4,
            "only state-valid callbacks exchanged codes"
        );
        assert_eq!(t.refresh_requests, 2, "rotation and definitive rejection");
        assert_eq!(
            t.sibling_metadata_requests, 0,
            "replacement uses only its retained issuer"
        );
        assert_eq!(t.calls, 7, "no failed tool call was replayed");
        assert!(
            t.lists >= 2,
            "authenticated catalog before and after refresh"
        );
        assert_eq!(
            t.anonymous, 0,
            "no anonymous MCP traffic, including recovery"
        );
    }
    manager.shutdown().await;
    server.abort();

    // Use the grant created by the browser, not a token or pin injected into the manager.
    let ember = db
        .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
        .await
        .unwrap();
    std::fs::write(&path, config("share_ember_tools = true")).unwrap();
    std::fs::write(config_dir.join("coordinator-extensions.toml"), format!(
        "version = 1\n[extensions.{:?}.native_http_oauth.{SLOT}]\nendpoint = {resource:?}\ngrant_id = {:?}\ntools = ['fixture_read']\n",
        ember.product_conversation_id.as_str(), saved.grant_id.to_string(),
    )).unwrap();
    let restarted = Arc::new(McpClientManager::new());
    restarted.set_oauth_store(Arc::new(crate::mcp_oauth_store::DbOAuthStore::new(
        db.clone(),
    )));
    restarted.set_native_oauth_config_reader(native_reader);
    let snapshot = ExtensionSnapshot::load(
        &ExtensionRoots {
            system: None,
            user: Some(config_dir.to_owned()),
        },
        &PathTrust::anchored(&home, vec![home.metadata().unwrap().uid()]),
    );
    let runtime = ExtensionRuntime::for_provisioned_coordinators(
        &db,
        snapshot,
        crate::named_coordinators::NamedCoordinators::default(),
    )
    .await
    .unwrap()
    .with_native_manager(restarted.clone());
    restarted.reload().await.unwrap();
    restarted.wait_for_servers_settled().await;
    let ordinary = restarted.tool_definitions().await;
    assert_eq!(
        ordinary
            .iter()
            .filter(|(slot, _)| slot == SLOT)
            .map(|(_, tool)| tool.name.as_str())
            .collect::<Vec<_>>(),
        ["fixture_read"]
    );
    let executor = tests::executor_for(&runtime, ember.product_conversation_id.as_str());
    let defs = tests::definitions(&executor).await;
    let selected = format!("{SLOT}__fixture_read");
    let denied = format!("{SLOT}__newly_advertised");
    assert_eq!(
        defs.iter()
            .filter(|tool| tool.name.starts_with(&format!("{SLOT}__")))
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        [selected.as_str()]
    );
    assert!(restarted
        .call_tool(SLOT, "newly_advertised", json!({}))
        .await
        .unwrap_err()
        .contains("EUNAVAIL"));
    assert!(!tests::call(
        &executor,
        &denied,
        json!({}),
        Some(json!({"type":"object"}))
    )
    .await
    .is_some_and(|result| result.is_success()));
    assert_eq!(
        traffic.lock().unwrap().calls,
        7,
        "unselected tool never reaches transport"
    );
    assert!(restarted
        .call_tool(SLOT, "fixture_read", json!({}))
        .await
        .unwrap()
        .contains("fixture-result"));
    let schema = defs
        .into_iter()
        .find(|tool| tool.name == selected)
        .unwrap()
        .input_schema;
    assert!(tests::call(&executor, &selected, json!({}), Some(schema))
        .await
        .unwrap()
        .is_success());
    assert_eq!(
        db.get_mcp_oauth_token(SLOT)
            .await
            .unwrap()
            .unwrap()
            .grant_id,
        saved.grant_id
    );
    {
        let t = traffic.lock().unwrap();
        assert_eq!(
            (t.calls, t.code_requests, t.refresh_requests, t.anonymous),
            (9, 4, 2, 0)
        );
    }
    restarted.shutdown().await;
    synthetic.abort();
}
