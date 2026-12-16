use axum::{
    extract::{DefaultBodyLimit, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json,
};
use phoenix_db::ember_topics::{Feedback, FeedbackRequest, Mode};
use serde::{Deserialize, Serialize};

use super::{auth::OwnerAuthenticated, handlers::RecordedRouter, AppState};

pub(super) fn routes() -> RecordedRouter<AppState> {
    RecordedRouter::new()
        .route(
            "/api/global/coordinator/recap",
            get(recap).put(mode).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/global/coordinator/recap/rebuild",
            post(rebuild).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/api/global/coordinator/recap/feedback",
            post(feedback).layer(DefaultBodyLimit::max(4096)),
        )
}

#[derive(Serialize)]
struct RecapView {
    #[serde(flatten)]
    state: phoenix_db::ember_topics::State,
    provider: Option<&'static str>,
}

#[derive(Deserialize)]
struct RecapQuery {
    cursor: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModeInput {
    mode: Mode,
}

async fn recap(
    _: OwnerAuthenticated,
    State(state): State<AppState>,
    Query(query): Query<RecapQuery>,
) -> Result<impl IntoResponse, StatusCode> {
    if query.cursor.is_some_and(|id| id < 0) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let recap = state
        .db
        .ember_topic_state(query.cursor, crate::ember_topics::now())
        .await
        .map_err(storage_error)?;
    let provider = crate::ember_topics::selected_provider(&state.runtime);
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(RecapView {
            state: recap,
            provider,
        }),
    ))
}

async fn mode(
    _: OwnerAuthenticated,
    State(state): State<AppState>,
    Json(input): Json<ModeInput>,
) -> Result<StatusCode, StatusCode> {
    let _authority = state
        .runtime
        .acquire_local_authority_pass()
        .map_err(|()| StatusCode::SERVICE_UNAVAILABLE)?;
    state
        .db
        .ember_topic_set_mode(input.mode)
        .await
        .map_err(storage_error)?;
    if input.mode == Mode::On {
        state.runtime.reconcile_ember_topics();
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn rebuild(
    _: OwnerAuthenticated,
    State(state): State<AppState>,
) -> Result<StatusCode, StatusCode> {
    let _authority = state
        .runtime
        .acquire_local_authority_pass()
        .map_err(|()| StatusCode::SERVICE_UNAVAILABLE)?;
    state
        .db
        .ember_topic_rebuild()
        .await
        .map_err(storage_error)?;
    state.runtime.reconcile_ember_topics();
    Ok(StatusCode::NO_CONTENT)
}

async fn feedback(
    _: OwnerAuthenticated,
    State(state): State<AppState>,
    Json(request): Json<FeedbackRequest>,
) -> Result<StatusCode, StatusCode> {
    if request.topic_id <= 0
        || request.revision <= 0
        || matches!(&request.feedback, Feedback::Correct { text } if text.trim().is_empty() || text.chars().count() > 300 || text.chars().any(char::is_control))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _authority = state
        .runtime
        .acquire_local_authority_pass()
        .map_err(|()| StatusCode::SERVICE_UNAVAILABLE)?;
    if state
        .db
        .ember_topic_feedback(request)
        .await
        .map_err(storage_error)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(StatusCode::CONFLICT)
    }
}

fn storage_error(_: phoenix_db::DbError) -> StatusCode {
    tracing::warn!("Ember recap storage operation failed");
    StatusCode::INTERNAL_SERVER_ERROR
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt as _;

    #[tokio::test]
    async fn ember_recap_requires_owner_and_read_does_not_enable_scanning() {
        let state =
            crate::api::handlers::hard_delete_cascade_tests::make_federated_test_state().await;
        let db = state.db.clone();
        let bearer = format!("Bearer {}", state.password.as_ref().unwrap().expose());
        let router = crate::api::create_router(state);
        let root = "/api/global/coordinator/recap";
        for request in [
            Request::get(root).body(Body::empty()).unwrap(),
            Request::put(root)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"mode":"on"}"#))
                .unwrap(),
        ] {
            assert_eq!(
                router.clone().oneshot(request).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let request = Request::get(root)
            .header(header::AUTHORIZATION, &bearer)
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["mode"], "off");
        assert_eq!(body["attempts_today"], 0);
        assert!(!db.ember_topic_is_on().await.unwrap());
        let request = Request::put(root)
            .header(header::AUTHORIZATION, bearer)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"mode":"on"}"#))
            .unwrap();
        assert_eq!(
            router.oneshot(request).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        assert!(db.ember_topic_is_on().await.unwrap());
    }
}
