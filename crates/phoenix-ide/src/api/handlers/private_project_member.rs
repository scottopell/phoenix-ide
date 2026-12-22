#[cfg(unix)]
use super::{post, Path, Router, State};
use super::{AppState, Json, StatusCode};
#[cfg(unix)]
use crate::api::auth::OwnerAuthenticated;
use serde_json::json;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MemberInput {
    pub(super) request_id: String,
    #[serde(default)]
    pub(super) workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace,
    pub(super) objective: Option<String>,
}

type FixtureError = (StatusCode, Json<serde_json::Value>);
fn fixture_error(status: StatusCode, message: &(impl ToString + ?Sized)) -> FixtureError {
    (status, Json(json!({"error": message.to_string()})))
}

pub(super) fn member_not_accepted(
    status: StatusCode,
    message: &(impl ToString + ?Sized),
) -> FixtureError {
    (
        status,
        Json(json!({"error": message.to_string(), "notAccepted": true})),
    )
}

pub(super) async fn archived_request_not_accepted(
    db: &phoenix_db::Database,
    project_id: &str,
    request_id: &str,
) -> Result<bool, FixtureError> {
    let mut tx = db
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let (archived, accepted): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM named_projects WHERE id = ?1 AND archived = 1), \
         EXISTS(SELECT 1 FROM product_creation_jobs WHERE request_id = ?2)",
    )
    .bind(project_id)
    .bind(request_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    tx.rollback()
        .await
        .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    Ok(archived && !accepted)
}
pub(super) async fn member_receipt(
    state: &AppState,
    request_id: &str,
) -> Result<serde_json::Value, FixtureError> {
    let product_id: String = sqlx::query_scalar(
        "SELECT product_conversation_id FROM product_creation_jobs WHERE request_id = ?1",
    )
    .bind(request_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?
    .ok_or_else(|| fixture_error(StatusCode::NOT_FOUND, "Member not found"))?;
    let roots: Vec<(String, String)> = sqlx::query_as("SELECT kind, location FROM product_creation_project_roots WHERE request_id = ?1 ORDER BY ordinal")
        .bind(request_id).fetch_all(state.db.pool()).await.map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let job = state
        .db
        .get_product_creation_job(request_id)
        .await
        .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| fixture_error(StatusCode::NOT_FOUND, "Member not found"))?;
    let workspace = job.intent.workspace;
    let roots: Vec<_> = roots.into_iter().map(|(kind, location)| json!({"kind": if kind == "git_checkout" { if workspace == phoenix_core::domain::product_creation::ProductCreationWorkspace::UseThisCheckout { "direct_git" } else { "managed_git" } } else { "shared_folder" }, "location": location})).collect();
    let published_slug: Option<String> = sqlx::query_scalar(
        "SELECT c.slug FROM product_creation_jobs j JOIN conversations c ON c.id = j.published_conversation_id JOIN valid_project_workspace_bindings b ON b.request_id = j.request_id WHERE j.request_id = ?1 AND j.status = 'published'",
    )
    .bind(request_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?
    .flatten();
    if let Some(slug) = published_slug {
        Ok(
            json!({"id": product_id, "requestId": request_id, "status": "published", "slug": slug, "workspace": workspace, "roots": roots}),
        )
    } else {
        Ok(
            json!({"id": product_id, "requestId": request_id, "status": "pending", "workspace": workspace, "roots": roots}),
        )
    }
}

#[cfg(unix)]
pub(super) fn router() -> Router<AppState> {
    Router::new().route("/api/private/projects/{id}/members", post(submit))
}

#[cfg(unix)]
async fn submit(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
    Path(id): Path<String>,
    #[cfg(test)] tasks: Option<
        axum::Extension<super::project_blueprint_browser_fixture::EditTasks>,
    >,
    Json(input): Json<MemberInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), FixtureError> {
    #[cfg(test)]
    if let Some(axum::Extension(tasks)) = tasks {
        use std::sync::atomic::Ordering;
        let guard = tasks.edit_lock.clone().try_lock_owned().map_err(|_| {
            fixture_error(
                StatusCode::CONFLICT,
                "qualification operation already in progress",
            )
        })?;
        if tasks.uncertain.swap(true, Ordering::SeqCst) {
            return Err(fixture_error(
                StatusCode::CONFLICT,
                "qualification runtime quiescence is uncertain",
            ));
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let uncertain = tasks.uncertain.clone();
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gate = tasks.submit_gate.lock().unwrap().take();
        let task = tokio::spawn(async move {
            let _guard = guard;
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
            let result = Box::pin(submit_owned(state, id, input, Some(started.clone()))).await;
            if result.is_ok() || !started.load(Ordering::SeqCst) {
                uncertain.store(false, Ordering::SeqCst);
            }
            let _ = tx.send(result);
        });
        tasks.handles.lock().unwrap().push(task);
        return rx.await.map_err(|_| {
            fixture_error(StatusCode::INTERNAL_SERVER_ERROR, "member task stopped")
        })?;
    }
    tokio::spawn(async move {
        Box::pin(submit_owned(
            state,
            id,
            input,
            #[cfg(test)]
            None,
        ))
        .await
    })
    .await
    .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?
}

#[cfg(unix)]
fn validate_member_input(input: &MemberInput) -> Result<(), FixtureError> {
    if uuid::Uuid::parse_str(&input.request_id).is_err()
        || input
            .objective
            .as_ref()
            .is_none_or(|objective| objective.trim().is_empty())
    {
        return Err(fixture_error(
            StatusCode::BAD_REQUEST,
            "valid request ID and objective required",
        ));
    }
    if input.workspace
        != phoenix_core::domain::product_creation::ProductCreationWorkspace::UseThisCheckout
    {
        return Err(fixture_error(
            StatusCode::BAD_REQUEST,
            "direct checkout required",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_direct_root_order(project: &phoenix_db::ProjectBlueprint) -> Result<(), FixtureError> {
    use phoenix_db::ProjectRootKind;
    if !matches!(project.roots.as_slice(), [first, second] if first.kind == ProjectRootKind::GitCheckout && second.kind == ProjectRootKind::Directory)
    {
        return Err(fixture_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "private direct roots must be checkout then directory",
        ));
    }
    Ok(())
}

#[cfg(unix)]
async fn submit_owned(
    state: AppState,
    id: String,
    input: MemberInput,
    #[cfg(test)] runtime_started: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<(StatusCode, Json<serde_json::Value>), FixtureError> {
    use phoenix_db::ProductCreationAcceptOutcome;
    validate_member_input(&input)?;
    let objective = input
        .objective
        .ok_or_else(|| fixture_error(StatusCode::BAD_REQUEST, "objective required"))?;
    let existing = state
        .db
        .get_product_creation_job(&input.request_id)
        .await
        .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?;
    let capture = if existing.is_none() {
        let project = state
            .db
            .get_project_blueprint(&id)
            .await
            .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?;
        let Some(project) = project else {
            return Err(
                if archived_request_not_accepted(&state.db, &id, &input.request_id).await? {
                    member_not_accepted(StatusCode::NOT_FOUND, "Project not found")
                } else {
                    fixture_error(StatusCode::NOT_FOUND, "Project not found")
                },
            );
        };
        validate_direct_root_order(&project)?;
        Some(
            tokio::task::spawn_blocking(move || {
                crate::project_root_observation::validate_project_capture(&project)
            })
            .await
            .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?
            .map_err(|error| fixture_error(StatusCode::UNPROCESSABLE_ENTITY, &error))?,
        )
    } else {
        None
    };
    let request = crate::api::CreateProductConversationRequest {
        request_id: input.request_id.clone(),
        cwd: id.clone(),
        model: None,
        effort: None,
        objective,
        llm_language: None,
        images: Vec::new(),
        access_plan: None,
        workspace: input.workspace,
    };
    #[cfg(test)]
    if let Some(started) = &runtime_started {
        started.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let outcome = crate::conversation_actions::accept_private_direct_project(
        &state.runtime,
        &request,
        capture.as_ref(),
    )
    .await
    .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?;
    match outcome {
        ProductCreationAcceptOutcome::Conflict => {
            #[cfg(test)]
            if let Some(started) = &runtime_started {
                started.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            return Err(fixture_error(StatusCode::CONFLICT, "request conflict"));
        }
        ProductCreationAcceptOutcome::Accepted(_) | ProductCreationAcceptOutcome::Replayed(_) => {}
    }
    let (_, wake) = crate::runtime::creation_worker::start_direct_project_member(
        &state.runtime,
        &id,
        &input.request_id,
    )
    .await
    .map_err(|error| fixture_error(StatusCode::SERVICE_UNAVAILABLE, &error))?;
    let wake = wake.map_err(|error| fixture_error(StatusCode::SERVICE_UNAVAILABLE, &error))?;
    if !matches!(
        wake,
        crate::runtime::SteeringWakeOutcome::Applied
            | crate::runtime::SteeringWakeOutcome::NothingToDrain
    ) {
        return Err(fixture_error(
            StatusCode::SERVICE_UNAVAILABLE,
            &format!("Project objective wake did not complete: {wake:?}"),
        ));
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(member_receipt(&state, &input.request_id).await?),
    ))
}
