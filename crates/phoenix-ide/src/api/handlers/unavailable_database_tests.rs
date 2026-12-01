//! A database that cannot answer must never look like a conversation that is gone.

use crate::api::handlers::{create_router, hard_delete_cascade_tests::make_test_state, AppError};
use crate::api::AppState;
use crate::db::DbError;
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    response::IntoResponse,
};
use serde_json::{json, Value};
use tower::ServiceExt;

const ID: &str = "kept";

/// Method, route and body of routes that load the conversation they are given.
fn conversation_routes(id: &str) -> Vec<(&'static str, String, Option<Value>)> {
    let conversation = |suffix: &str| format!("/api/conversations/{id}{suffix}");
    vec![
        ("GET", conversation("/stream"), None),
        (
            "GET",
            format!("/api/conversation-reads/stream?reference={id}"),
            None,
        ),
        ("GET", conversation(""), None),
        ("GET", conversation("/slug"), None),
        ("GET", conversation("/route"), None),
        ("GET", conversation("/messages"), None),
        ("GET", conversation("/messages/latest"), None),
        ("GET", conversation("/messages/around/1"), None),
        ("GET", conversation("/handoff-candidates"), None),
        ("GET", conversation("/skills"), None),
        ("GET", conversation("/tasks"), None),
        ("GET", conversation("/tasks/count"), None),
        ("GET", conversation("/files/search?q=a"), None),
        ("GET", conversation("/diff"), None),
        ("GET", conversation("/git-status"), None),
        ("GET", conversation("/pr-status"), None),
        ("GET", conversation("/active-pr/diff"), None),
        ("GET", conversation("/reminders"), None),
        ("GET", format!("/api/conversations/by-slug/{id}"), None),
        ("GET", format!("/api/product-conversations/{id}"), None),
        (
            "GET",
            format!("/api/product-conversations/{id}/route"),
            None,
        ),
        ("DELETE", conversation("/browser-session"), None),
        ("DELETE", conversation("/steering-queue/m"), None),
        ("POST", conversation("/cancel"), None),
        ("POST", conversation("/delete"), None),
        ("POST", conversation("/archive"), None),
        ("POST", conversation("/dismiss-error"), None),
        ("POST", conversation("/approve-task"), None),
        ("POST", conversation("/reject-task"), None),
        (
            "POST",
            conversation("/task-feedback"),
            Some(json!({ "annotations": "x" })),
        ),
        (
            "POST",
            conversation("/messages/reconcile"),
            Some(json!({ "message_ids": ["m"] })),
        ),
        (
            "POST",
            format!("/api/product-conversations/{id}/close"),
            None,
        ),
    ]
}

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<&Value>,
) -> (StatusCode, String) {
    let mut request = Request::builder().method(method).uri(uri);
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
    let response = create_router(state.clone())
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    if status.is_success() {
        return (status, String::new());
    }
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

async fn state_with_conversation() -> AppState {
    let state = make_test_state().await;
    state
        .db
        .create_conversation(ID, ID, "/tmp", true, None, None)
        .await
        .unwrap();
    state
}

/// Hold every connection, so that the next acquire really times out. Time is
/// paused only while `work` runs: the wait then ends as soon as nothing else can.
async fn with_exhausted_pool<T>(state: &AppState, work: impl std::future::Future<Output = T>) -> T {
    let pool = state.db.pool();
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await.unwrap());
    }
    tokio::time::pause();
    let result = work.await;
    tokio::time::resume();
    drop(held);
    result
}

#[tokio::test]
async fn an_exhausted_pool_never_answers_that_a_conversation_is_gone() {
    let state = state_with_conversation().await;
    for (method, uri, body) in conversation_routes(ID) {
        let (status, text) =
            with_exhausted_pool(&state, call(&state, method, &uri, body.as_ref())).await;
        assert!(status.is_server_error(), "{method} {uri}: {status} {text}");
        assert!(
            text.contains("pool timed out"),
            "{method} {uri} failed for another reason: {text}"
        );
    }
    assert!(state.db.get_conversation(ID).await.is_ok());
}

#[tokio::test]
async fn the_stream_and_the_lists_are_unavailable_and_then_answer_again() {
    let state = state_with_conversation().await;
    for uri in [
        "/api/conversations/kept/stream",
        "/api/conversation-reads/stream?reference=kept",
        "/api/conversations",
        "/api/product-conversations",
    ] {
        let (status, text) = with_exhausted_pool(&state, call(&state, "GET", uri, None)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}: {text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["error_type"], "database_unavailable", "{uri}");
        let (status, text) = call(&state, "GET", uri, None).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {text}");
    }
}

#[tokio::test]
async fn a_missing_conversation_is_still_not_found() {
    let state = state_with_conversation().await;
    for (method, uri, body) in conversation_routes("absent") {
        let (status, text) = call(&state, method, &uri, body.as_ref()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {text}");
    }
}

#[tokio::test]
async fn only_a_missing_conversation_becomes_not_found() {
    let status = |error: DbError| AppError::from(error).into_response().status();
    assert_eq!(
        status(DbError::ConversationNotFound("c".into())),
        StatusCode::NOT_FOUND
    );
    for unavailable in [sqlx::Error::PoolTimedOut, sqlx::Error::PoolClosed] {
        assert_eq!(status(unavailable.into()), StatusCode::SERVICE_UNAVAILABLE);
    }
    for failed in [
        DbError::MessageNotFound("m".into()),
        DbError::Sqlx(sqlx::Error::RowNotFound),
        DbError::Sqlx(sqlx::Error::WorkerCrashed),
        DbError::Serialization("bad row".into()),
    ] {
        let text = failed.to_string();
        assert_eq!(status(failed), StatusCode::INTERNAL_SERVER_ERROR, "{text}");
    }
}

#[tokio::test]
async fn a_locked_database_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("locked.db"))
        .create_if_missing(true)
        .busy_timeout(std::time::Duration::ZERO);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect_with(options)
        .await
        .unwrap();
    let _writer = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let Err(error) = pool.begin_with("BEGIN IMMEDIATE").await else {
        panic!("a second writer must be refused");
    };
    let response = AppError::from(DbError::from(error)).into_response();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn an_unreadable_row_is_an_error_not_a_missing_conversation() {
    let state = state_with_conversation().await;
    sqlx::query("UPDATE conversations SET user_initiated = 'not-a-bool' WHERE id = 'kept'")
        .execute(state.db.pool())
        .await
        .unwrap();
    let (status, text) = call(&state, "GET", "/api/conversations/kept/stream", None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{text}");
}
