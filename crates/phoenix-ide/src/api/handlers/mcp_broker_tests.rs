use super::{create_router, hard_delete_cascade_tests::make_test_state};
use axum::{
    body::{to_bytes, Body},
    extract::ConnectInfo,
    http::{header, Request, StatusCode},
    response::Response,
    Router,
};
use phoenix_core::domain::instance_identity::OwnerPassword;
use phoenix_db::McpOAuthTokenWrite;
use phoenix_mcp::{HttpAuth, McpServerConfig};
use serde_json::{json, Value};
use std::{net::SocketAddr, time::Duration};
use tower::ServiceExt;

const OWNER: &str = "fixture-owner-password";
const ROUTE: &str = "/api/mcp/status?broker_grant=fixture-slot";
const LOOPBACK: &str = "127.0.0.1:32001";

async fn request(
    app: &Router,
    route: &str,
    auth: Option<&str>,
    peer: Option<&str>,
    forwarded: bool,
) -> Response {
    let mut request = Request::builder().uri(route);
    if let Some(auth) = auth {
        request = request.header(header::AUTHORIZATION, format!("Bearer {auth}"));
    }
    if let Some(peer) = peer {
        request = request.extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    if forwarded {
        request = request.header("x-forwarded-for", "127.0.0.1");
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap()).unwrap()
}

#[tokio::test]
async fn broker_grant_inspection_is_exact_local_owner_status_not_consumer_authority() {
    const ENDPOINT: &str = "https://127.0.0.1:0/mcp?resource=fixture";
    let mut state = make_test_state().await;
    state.password = Some(OwnerPassword::parse(OWNER.into()).unwrap());
    let manager = state.mcp_manager.clone();
    let db = state.db.clone();
    // Operator inspection is not readiness. Give the ordinary manager a cached
    // definition that cannot establish an upstream session on this loopback port.
    manager
        .reload_with_configs(vec![(
            "fixture-slot".into(),
            McpServerConfig::Http {
                url: ENDPOINT.into(),
                headers: std::collections::HashMap::new(),
                auth: HttpAuth::None,
                tool_call_timeout: Duration::from_secs(1),
            },
        )])
        .await;
    let grant = db
        .replace_mcp_oauth_token(&McpOAuthTokenWrite {
            server_name: "fixture-slot".into(),
            resource_uri: ENDPOINT.into(),
            scopes: "calendar.read".into(),
            access_token: "fixture-access-secret-not-inspected".into(),
            refresh_token: Some("fixture-refresh-secret-not-inspected".into()),
            expires_at: i64::MAX,
            loopback_registration_id: None,
        })
        .await
        .unwrap();
    let app = create_router(state);
    let ok = request(&app, ROUTE, Some(OWNER), Some(LOOPBACK), false).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        body(ok).await,
        json!({
            "status":"review_required", "reason":"verify_account_and_read_only_scopes",
            "grant_id":grant, "granted_scopes":["calendar.read"]
        })
    );
    for (auth, peer, forwarded, expected) in [
        (None, Some(LOOPBACK), false, StatusCode::UNAUTHORIZED),
        (
            Some("0101010101010101010101010101010101010101010101010101010101010101"),
            Some(LOOPBACK),
            false,
            StatusCode::UNAUTHORIZED,
        ),
        (Some(OWNER), None, false, StatusCode::FORBIDDEN),
        (
            Some(OWNER),
            Some("192.0.2.1:32001"),
            true,
            StatusCode::FORBIDDEN,
        ),
        (Some(OWNER), Some(LOOPBACK), true, StatusCode::FORBIDDEN),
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
            false
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    let plain = body(request(&app, "/api/mcp/status", Some(OWNER), None, false).await).await;
    assert!(plain.is_array());
    assert!(!plain.to_string().contains(&grant.to_string()));
    db.disable_mcp_server("fixture-slot").await.unwrap();
    assert_eq!(
        body(request(&app, ROUTE, Some(OWNER), Some(LOOPBACK), false).await).await,
        json!({"status":"not_eligible", "reason":"disabled"})
    );
    manager.shutdown().await;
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
        request(&app, ROUTE, Some(OWNER), Some(LOOPBACK), false)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert!(
        body(request(&app, "/api/mcp/status", Some(OWNER), Some(LOOPBACK), false).await)
            .await
            .is_array()
    );
}
