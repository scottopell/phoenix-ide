use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
    response::Response,
    Router,
};
use phoenix_core::domain::instance_identity::{FederationCredentialVerifier, InstanceId};
use tower::ServiceExt as _;

use super::{FEDERATION_REQUIRES_OWNER_PASSWORD, TEST_OWNER_PASSWORD};
use crate::api::handlers::hard_delete_cascade_tests::{make_federated_test_state, make_test_state};

/// Every owner-management federation route, with a request that is
/// well-formed enough to reach its handler once federation is enabled.
fn owner_requests() -> Vec<(&'static str, String, Option<serde_json::Value>)> {
    let instance = InstanceId::new();
    let subscription = serde_json::json!({
        "instance": instance.to_string(),
        "product_conversation_id": "missing-product",
        "subscription_id": uuid::Uuid::new_v4(),
    });
    vec![
        (
            "POST",
            "/api/federation/enrollments".to_owned(),
            Some(serde_json::json!({
                "caller_instance_id": instance,
                "caller_display_name": "caller",
                "receiver_base_url": "https://receiver.example",
            })),
        ),
        (
            "POST",
            format!("/api/federation/enrollments/{instance}/revoke"),
            None,
        ),
        (
            "POST",
            "/api/federation/peers/import".to_owned(),
            Some(serde_json::json!({})),
        ),
        ("GET", "/api/federation/subscriptions".to_owned(), None),
        (
            "GET",
            format!(
                "/api/federation/subscriptions/notifications?destination_instance_id={instance}&subscription_id={}",
                uuid::Uuid::new_v4()
            ),
            None,
        ),
        (
            "POST",
            "/api/federation/subscriptions/create".to_owned(),
            Some(subscription.clone()),
        ),
        (
            "POST",
            "/api/federation/subscriptions/sync-once".to_owned(),
            Some(subscription.clone()),
        ),
        (
            "POST",
            "/api/federation/subscriptions/unsubscribe".to_owned(),
            Some(subscription),
        ),
    ]
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<&serde_json::Value>,
) -> Response {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(bearer) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
    }
    let body = match body {
        Some(body) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(serde_json::to_vec(body).unwrap())
        }
        None => Body::empty(),
    };
    app.clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap()
}

async fn is_federation_refusal(response: Response) -> bool {
    if response.status() != StatusCode::FORBIDDEN {
        return false;
    }
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    serde_json::from_slice::<serde_json::Value>(&bytes).ok()
        == Some(serde_json::json!({
            "error_type": "forbidden",
            "error": FEDERATION_REQUIRES_OWNER_PASSWORD,
        }))
}

#[tokio::test]
async fn passwordless_owner_federation_routes_refuse() {
    let state = make_test_state().await;
    assert!(state.password.is_none());
    let app = crate::api::handlers::create_router(state);
    for (method, uri, body) in owner_requests() {
        let response = send(&app, method, &uri, None, body.as_ref()).await;
        assert!(
            is_federation_refusal(response).await,
            "{method} {uri} was not refused"
        );
    }
}

#[tokio::test]
async fn owner_federation_routes_require_owner_auth_and_serve_with_password() {
    let state = make_federated_test_state().await;
    let app = crate::api::handlers::create_router(state);
    for (method, uri, body) in owner_requests() {
        let anonymous = send(&app, method, &uri, None, body.as_ref()).await;
        assert_eq!(
            anonymous.status(),
            StatusCode::UNAUTHORIZED,
            "{method} {uri} served without owner auth"
        );
        let owner = send(&app, method, &uri, Some(TEST_OWNER_PASSWORD), body.as_ref()).await;
        let status = owner.status();
        assert!(
            status != StatusCode::UNAUTHORIZED && !is_federation_refusal(owner).await,
            "{method} {uri} rejected the owner: {status}"
        );
    }

    let issued = send(
        &app,
        "POST",
        "/api/federation/enrollments",
        Some(TEST_OWNER_PASSWORD),
        Some(&serde_json::json!({
            "caller_instance_id": InstanceId::new(),
            "caller_display_name": "caller",
            "receiver_base_url": "https://receiver.example",
        })),
    )
    .await;
    assert_eq!(issued.status(), StatusCode::CREATED);
    let listed = send(
        &app,
        "GET",
        "/api/federation/subscriptions",
        Some(TEST_OWNER_PASSWORD),
        None,
    )
    .await;
    assert_eq!(listed.status(), StatusCode::OK);
}

#[tokio::test]
async fn passwordless_peer_route_refuses_active_peer_before_credential_lookup() {
    let state = make_test_state().await;
    let caller = InstanceId::new();
    let bearer = format!("phx_peer_{}", "p".repeat(43));
    state
        .db
        .replace_federation_enrollment(
            caller,
            &"caller".parse().unwrap(),
            &FederationCredentialVerifier::from_bearer(bearer.as_bytes()),
        )
        .await
        .unwrap();
    let destination = state.db.instance_id().await.unwrap();
    let body = serde_json::json!({
        "destination_instance_id": destination,
        "sql": "SELECT 1",
    });
    let app = crate::api::handlers::create_router(state.clone());
    let unknown = format!("phx_peer_{}", "u".repeat(43));
    for credential in [Some(bearer.as_str()), Some(unknown.as_str()), None] {
        let response = send(
            &app,
            "POST",
            "/api/federation/peer/query-database",
            credential,
            Some(&body),
        )
        .await;
        assert!(
            is_federation_refusal(response).await,
            "peer request with {credential:?} was not refused"
        );
    }

    // The same enrollment is served once an owner password is configured.
    let mut federated = state;
    super::enable_test_federation(&mut federated);
    let app = crate::api::handlers::create_router(federated);
    let response = send(
        &app,
        "POST",
        "/api/federation/peer/query-database",
        Some(&bearer),
        Some(&body),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}

/// Owner-layer federation route templates, matched against the router's own
/// inventory so a new owner federation route must be added to
/// [`owner_requests`] and exercised by the passwordless refusal test.
const OWNER_FEDERATION_ROUTES: &[&str] = &[
    "/api/federation/enrollments",
    "/api/federation/enrollments/{caller_instance_id}/revoke",
    "/api/federation/peers/import",
    "/api/federation/subscriptions",
    "/api/federation/subscriptions/notifications",
    "/api/federation/subscriptions/create",
    "/api/federation/subscriptions/sync-once",
    "/api/federation/subscriptions/unsubscribe",
];

fn template_matches(template: &str, path: &str) -> bool {
    let path = path.split('?').next().unwrap_or_default();
    let template: Vec<&str> = template.split('/').collect();
    let path: Vec<&str> = path.split('/').collect();
    template.len() == path.len()
        && template
            .iter()
            .zip(&path)
            .all(|(expected, actual)| expected.starts_with('{') || expected == actual)
}

#[tokio::test]
async fn every_owner_federation_route_is_exercised_by_the_refusal_tests() {
    let state = make_test_state().await;
    let (_, inventory) = crate::api::handlers::create_router_with_inventory(state);
    let registered: std::collections::BTreeSet<&str> = inventory
        .owner_layer
        .iter()
        .copied()
        .filter(|path| path.starts_with("/api/federation/"))
        .collect();
    let expected: std::collections::BTreeSet<&str> =
        OWNER_FEDERATION_ROUTES.iter().copied().collect();
    assert_eq!(registered, expected);
    let requests = owner_requests();
    for template in OWNER_FEDERATION_ROUTES {
        assert!(
            requests
                .iter()
                .any(|(_, uri, _)| template_matches(template, uri)),
            "{template} has no request in owner_requests"
        );
    }
}

#[tokio::test]
async fn every_peer_route_refuses_an_active_peer_when_passwordless() {
    let state = make_test_state().await;
    let bearer = format!("phx_peer_{}", "p".repeat(43));
    state
        .db
        .replace_federation_enrollment(
            InstanceId::new(),
            &"caller".parse().unwrap(),
            &FederationCredentialVerifier::from_bearer(bearer.as_bytes()),
        )
        .await
        .unwrap();
    let (app, inventory) = crate::api::handlers::create_router_with_inventory(state);
    assert!(!inventory.peer_layer.is_empty());
    for template in &inventory.peer_layer {
        let uri = template
            .split('/')
            .map(|segment| {
                if segment.starts_with('{') {
                    "sample"
                } else {
                    segment
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        let response = send(
            &app,
            "POST",
            &uri,
            Some(&bearer),
            Some(&serde_json::json!({})),
        )
        .await;
        assert!(
            is_federation_refusal(response).await,
            "{template} served a peer on a passwordless instance"
        );
    }
}
