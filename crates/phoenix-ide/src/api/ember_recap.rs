use axum::{
    extract::{DefaultBodyLimit, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json,
};
use phoenix_db::ember_topics::{Feedback, FeedbackRequest, Mode};
use serde::Deserialize;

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
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(recap)))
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
