use super::{get, AppState, Json, RecordedRouter, State, StatusCode};
use crate::api::auth::OwnerAuthenticated;
use phoenix_db::{ProjectBlueprint, ProjectBlueprintRoot, ProjectRootKind};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewProject {
    name: String,
    checkout_one: String,
    checkout_two: String,
    shared_folder: String,
}

#[derive(Serialize)]
struct Project {
    id: String,
    name: String,
    checkout_one: String,
    checkout_two: String,
    shared_folder: String,
}

fn supported(project: ProjectBlueprint) -> Option<Project> {
    match project.roots.as_slice() {
        [first, second, shared]
            if first.kind == ProjectRootKind::GitCheckout
                && second.kind == ProjectRootKind::GitCheckout
                && shared.kind == ProjectRootKind::Directory =>
        {
            Some(Project {
                id: project.id,
                name: project.name,
                checkout_one: first.location.clone(),
                checkout_two: second.location.clone(),
                shared_folder: shared.location.clone(),
            })
        }
        _ => None,
    }
}

fn enabled() -> Result<(), StatusCode> {
    if std::env::var_os("PHOENIX_MANAGED_PROJECTS").is_some_and(|v| v == "1") {
        Ok(())
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

pub(super) fn routes() -> RecordedRouter<AppState> {
    RecordedRouter::new()
        .route("/api/managed-projects", get(list).post(save))
        .route(
            "/api/managed-projects/{project_id}/members",
            super::post(create_member),
        )
}

async fn list(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
) -> Result<Json<Vec<Project>>, StatusCode> {
    enabled()?;
    let projects = state
        .db
        .list_project_blueprints()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(projects.into_iter().filter_map(supported).collect()))
}

async fn save(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
    Json(input): Json<NewProject>,
) -> Result<(StatusCode, Json<Project>), StatusCode> {
    enabled()?;
    let project = ProjectBlueprint {
        id: uuid::Uuid::new_v4().to_string(),
        name: input.name,
        roots: vec![
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: input.checkout_one,
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: input.checkout_two,
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: input.shared_folder,
            },
        ],
    };
    let check = project.clone();
    tokio::task::spawn_blocking(move || {
        crate::project_root_observation::validate_blueprint(&check)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    state
        .db
        .insert_project_blueprint(&project.id, &project.name, &project.roots)
        .await
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok((
        StatusCode::CREATED,
        Json(supported(project).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?),
    ))
}

#[cfg(unix)]
async fn create_member(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
    axum::extract::Path(project_id): axum::extract::Path<String>,
    Json(request): Json<crate::api::types::CreateProductConversationRequest>,
) -> Result<
    (
        StatusCode,
        Json<crate::api::types::ProductConversationCreateAcceptedResponse>,
    ),
    super::AppError,
> {
    use super::AppError;
    if enabled().is_err() {
        return Err(AppError::NotFound("managed Projects are disabled".into()));
    }
    let existing = state
        .db
        .get_product_creation_job(&request.request_id)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
        .is_some();
    if !existing && !state.db.managed_project_parent_available() {
        return Err(AppError::Unavailable(
            "managed Project placement is unavailable".into(),
        ));
    }
    let project = if existing {
        None
    } else {
        state
            .db
            .get_project_blueprint(&project_id)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?
    };
    let capture = if let Some(project) = project {
        if supported(project.clone()).is_none() || project.roots[0].location != request.cwd {
            return Err(AppError::BadRequest(
                "Project root does not match the creation request".into(),
            ));
        }
        Some(
            tokio::task::spawn_blocking(move || {
                crate::project_root_observation::validate_project_capture(&project)
            })
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?
            .map_err(|error| AppError::BadRequest(error.clone()))?,
        )
    } else {
        None
    };
    let accepted = crate::conversation_actions::accept_managed_project_member(
        state.runtime.as_ref(),
        &project_id,
        &request,
        capture.as_ref(),
    )
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(
            crate::api::types::ProductConversationCreateAcceptedResponse {
                request_id: accepted.request_id,
                product_conversation_id: accepted.product_conversation_id.to_string(),
            },
        ),
    ))
}

#[cfg(not(unix))]
async fn create_member() -> StatusCode {
    StatusCode::NOT_FOUND
}
