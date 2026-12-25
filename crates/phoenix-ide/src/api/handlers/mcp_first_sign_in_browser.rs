use super::{create_router, hard_delete_cascade_tests::make_test_state};
use crate::coordinator_extensions::{
    tests, ExtensionRoots, ExtensionRuntime, ExtensionSnapshot, PathTrust,
};
use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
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
    os::unix::fs::MetadataExt,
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

#[tokio::test]
async fn mcp_first_sign_in_real_browser() {
    const CHILD: &str = "PHOENIX_MCP_BROWSER_ISOLATED";
    const COMPLETE: &str = "MCP first-sign-in browser: synthetic journey passed";
    if std::env::var_os("PHOENIX_MCP_BROWSER_QUALIFY").is_none() {
        return;
    }
    if std::env::var_os(CHILD).is_none() {
        let test = concat!(module_path!(), "::mcp_first_sign_in_real_browser");
        let test = test.strip_prefix("phoenix_ide::").unwrap_or(test);
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &home)
            .env_remove("CODEX_HOME")
            .env("PHOENIX_TMP_DIR", home.join("tmp"))
            .env("PHOENIX_DATA_DIR", home.join("data"))
            .env("PHOENIX_STATE_DIR", home.join("state"))
            .env("PHOENIX_DB_PATH", home.join("unused.db"))
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .current_dir(&home)
            .kill_on_drop(true);
        let output = phoenix_time::timer::timeout(Duration::from_secs(100), child.output())
            .await
            .expect("isolated MCP browser fixture timed out")
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == COMPLETE));
    } else {
        qualify().await;
    }
    println!("{COMPLETE}");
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
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .unwrap();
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
    let native_reader: phoenix_mcp::NativeOAuthConfigReader = {
        let path = path.clone();
        let trust = PathTrust::anchored(&home, vec![home.metadata().unwrap().uid()]);
        Arc::new(move || {
            let directory = trust.resolve_dir(path.parent()?).ok()?;
            let contents = trust
                .read_file(&directory, "config.toml", 1024 * 1024)
                .ok()?;
            McpClientManager::parse_native_mcp_config(&contents, &path).ok()
        })
    };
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
    let mut command = tokio::process::Command::new("node");
    command
        .arg("scripts/mcp-first-sign-in-journey.mjs")
        .current_dir(workspace.join("ui"))
        .env("PHOENIX_MCP_FIXTURE_BASE", base)
        .env("PHOENIX_MCP_FIXTURE_CALLBACK", &redirect)
        .env("PHOENIX_MCP_FIXTURE_PROVIDER", provider_base)
        .env("PHOENIX_MCP_FIXTURE_PASSWORD", OWNER)
        .kill_on_drop(true);
    let output = phoenix_time::timer::timeout(Duration::from_secs(75), command.output())
        .await
        .expect("MCP browser journey timed out")
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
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
