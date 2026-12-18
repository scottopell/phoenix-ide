//! Test-server-only named Project ingress.
use axum::{
    extract::{Path as RoutePath, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::path::Path;

use super::{handlers::AppError, AppState};
use crate::db::{ProjectBlueprint, ProjectBlueprintRoot, ProjectRootKind};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateBlueprint {
    name: String,
    roots: Vec<Root>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditBlueprint {
    roots: Vec<Root>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Root {
    kind: String,
    location: String,
}

#[derive(Serialize)]
pub(super) struct Blueprint {
    id: String,
    name: String,
    roots: Vec<Root>,
    members: Vec<ProjectMember>,
}

#[derive(Serialize)]
struct ProjectMember {
    product_conversation_id: String,
    title: String,
}

impl From<ProjectBlueprint> for Blueprint {
    fn from(value: ProjectBlueprint) -> Self {
        Self {
            id: value.id,
            name: value.name,
            members: Vec::new(),
            roots: value
                .roots
                .into_iter()
                .map(|root| Root {
                    kind: match root.kind {
                        ProjectRootKind::GitCheckout => "git_checkout",
                        ProjectRootKind::Directory => "directory",
                    }
                    .to_owned(),
                    location: root.location,
                })
                .collect(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateMember {
    request_id: String,
    objective: String,
    model: Option<String>,
    effort: Option<phoenix_core::domain::llm_types::ModelEffort>,
    llm_language: Option<phoenix_core::llm_language::LlmLanguage>,
}

pub(super) async fn create_member(
    State(state): State<AppState>,
    RoutePath(project_id): RoutePath<String>,
    Json(input): Json<CreateMember>,
) -> Result<
    (
        StatusCode,
        Json<super::ProductConversationCreateAcceptedResponse>,
    ),
    AppError,
> {
    let req = super::CreateProductConversationRequest {
        request_id: input.request_id,
        objective: input.objective,
        model: input.model,
        effort: input.effort,
        llm_language: input.llm_language,
        cwd: String::new(),
        images: Vec::new(),
        access_plan: None,
        workspace: crate::db::ProductCreationWorkspace::ManagedWorktree,
    };
    let accepted = crate::conversation_actions::accept_private_project_create(
        &state.runtime,
        &project_id,
        req,
    )
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(super::ProductConversationCreateAcceptedResponse {
            request_id: accepted.request_id,
            product_conversation_id: accepted.product_conversation_id.to_string(),
        }),
    ))
}

#[derive(Serialize)]
pub(super) struct Membership {
    project_id: String,
    name: String,
    archived: bool,
    cwd: String,
    roots: Vec<MembershipRoot>,
}

#[derive(Serialize)]
struct MembershipRoot {
    kind: String,
    location: String,
    exposure_path: String,
}

pub(super) async fn membership(
    State(state): State<AppState>,
    RoutePath(product_id): RoutePath<String>,
) -> Result<Json<Membership>, AppError> {
    let rows = sqlx::query("SELECT p.project_id, n.name, n.archived, s.cwd, w.root_count, r.kind, r.configured_location, pr.exposure_path FROM project_managed_scope_bindings b JOIN product_creation_projects p ON p.request_id = b.request_id JOIN named_projects n ON n.id = p.project_id JOIN product_creation_jobs j ON j.request_id = b.request_id AND j.product_conversation_id = b.product_conversation_id AND j.published_product_id = b.product_conversation_id JOIN conversations c ON c.id = j.published_conversation_id AND c.product_conversation_id = b.product_conversation_id AND c.work_scope_id = b.work_scope_id JOIN work_scopes s ON s.id = b.work_scope_id AND s.environment_kind = 'project_composition' JOIN project_workspace_plans w ON w.request_id = b.request_id AND w.project_id = p.project_id AND w.owned_workspace_path = s.cwd JOIN product_creation_project_roots r ON r.request_id = b.request_id JOIN project_workspace_plan_roots pr ON pr.request_id = r.request_id AND pr.ordinal = r.ordinal WHERE b.product_conversation_id = ?1 AND p.git_policy = 'managed_worktree' AND j.status = 'published' ORDER BY r.ordinal")
        .bind(product_id).fetch_all(state.db.pool()).await.map_err(|e| AppError::Internal(e.to_string()))?;
    let first = rows
        .first()
        .ok_or_else(|| AppError::NotFound("Project membership not found".into()))?;
    let get_string = |row: &sqlx::sqlite::SqliteRow, column| {
        row.try_get::<String, _>(column)
            .map_err(|e| AppError::Internal(e.to_string()))
    };
    let count: i64 = first
        .try_get("root_count")
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if usize::try_from(count).ok() != Some(rows.len()) {
        return Err(AppError::Internal(
            "incomplete Project membership roots".into(),
        ));
    }
    let mut roots = Vec::with_capacity(rows.len());
    for row in &rows {
        roots.push(MembershipRoot {
            kind: get_string(row, "kind")?,
            location: get_string(row, "configured_location")?,
            exposure_path: get_string(row, "exposure_path")?,
        });
    }
    Ok(Json(Membership {
        project_id: get_string(first, "project_id")?,
        name: get_string(first, "name")?,
        archived: first
            .try_get::<i64, _>("archived")
            .map_err(|e| AppError::Internal(e.to_string()))?
            != 0,
        cwd: get_string(first, "cwd")?,
        roots,
    }))
}

pub(super) async fn capability() -> Json<serde_json::Value> {
    Json(serde_json::json!({"enabled": true}))
}

pub(super) async fn list(State(state): State<AppState>) -> Result<Json<Vec<Blueprint>>, AppError> {
    let rows = sqlx::query("SELECT id FROM named_projects WHERE archived = 0 ORDER BY name, id")
        .fetch_all(state.db.pool())
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut projects = Vec::with_capacity(rows.len());
    for row in rows {
        let id: String = row
            .try_get("id")
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if let Some(project) = state
            .db
            .get_project_blueprint(&id)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
        {
            let members = sqlx::query("SELECT b.product_conversation_id, COALESCE(c.title, '') AS title FROM project_managed_scope_bindings b JOIN product_creation_projects p ON p.request_id=b.request_id JOIN product_creation_jobs j ON j.request_id=b.request_id AND j.product_conversation_id=b.product_conversation_id AND j.published_product_id=b.product_conversation_id AND j.status='published' JOIN product_conversations pc ON pc.id=b.product_conversation_id AND pc.kind='ordinary' AND pc.ordinary_lifecycle='open' JOIN conversations c ON c.id=j.published_conversation_id AND c.product_conversation_id=b.product_conversation_id AND c.work_scope_id=b.work_scope_id JOIN work_scopes s ON s.id=b.work_scope_id AND s.environment_kind='project_composition' JOIN project_workspace_plans w ON w.request_id=b.request_id AND w.project_id=p.project_id AND w.owned_workspace_path=s.cwd WHERE p.project_id=?1 AND p.git_policy='managed_worktree' ORDER BY b.product_conversation_id")
                .bind(&id).fetch_all(state.db.pool()).await.map_err(|e| AppError::Internal(e.to_string()))?;
            let mut blueprint: Blueprint = project.into();
            for member in members {
                blueprint.members.push(ProjectMember {
                    product_conversation_id: member
                        .try_get("product_conversation_id")
                        .map_err(|e| AppError::Internal(e.to_string()))?,
                    title: member
                        .try_get("title")
                        .map_err(|e| AppError::Internal(e.to_string()))?,
                });
            }
            projects.push(blueprint);
        }
    }
    Ok(Json(projects))
}

pub(super) async fn create(
    State(state): State<AppState>,
    Json(input): Json<CreateBlueprint>,
) -> Result<Json<Blueprint>, AppError> {
    if input.name.trim().is_empty() {
        return Err(AppError::BadRequest("a name is required".into()));
    }
    let roots = validate_roots(input.roots)?;
    let id = uuid::Uuid::new_v4().to_string();
    state
        .db
        .put_project_blueprint(&id, &input.name, &roots)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(Blueprint {
        id,
        name: input.name,
        members: Vec::new(),
        roots: roots
            .into_iter()
            .map(|r| Root {
                kind: match r.kind {
                    ProjectRootKind::GitCheckout => "git_checkout",
                    ProjectRootKind::Directory => "directory",
                }
                .into(),
                location: r.location,
            })
            .collect(),
    }))
}

fn validate_roots(input: Vec<Root>) -> Result<Vec<ProjectBlueprintRoot>, AppError> {
    if input.len() != 2 {
        return Err(AppError::BadRequest(
            "a name and exactly two mixed roots are required".into(),
        ));
    }
    let mut roots = Vec::with_capacity(input.len());
    for root in input {
        let path = Path::new(&root.location);
        if !path.is_absolute() || !path.is_dir() {
            return Err(AppError::BadRequest(
                "each root must be an existing absolute directory".into(),
            ));
        }
        let kind = match root.kind.as_str() {
            "git_checkout" => ProjectRootKind::GitCheckout,
            "directory" => ProjectRootKind::Directory,
            _ => return Err(AppError::BadRequest("unknown root kind".into())),
        };
        roots.push(ProjectBlueprintRoot {
            kind,
            location: root.location,
        });
    }
    if roots
        .iter()
        .filter(|root| root.kind == ProjectRootKind::GitCheckout)
        .count()
        != 1
    {
        return Err(AppError::BadRequest(
            "one Git checkout and one directory are required".into(),
        ));
    }
    let paths = roots
        .iter()
        .map(|root| std::path::PathBuf::from(&root.location))
        .collect::<Vec<_>>();
    let captured = crate::db::project_root_capture::RootCapture::new(&paths)
        .map_err(|e| AppError::BadRequest(e.to_string()))?;
    for (root, observed) in roots.iter().zip(captured.roots()) {
        use crate::db::project_root_capture::RootClassification;
        let matches = matches!(
            (&root.kind, observed.classification()),
            (
                ProjectRootKind::GitCheckout,
                RootClassification::GitCheckout(_)
            ) | (
                ProjectRootKind::Directory,
                RootClassification::NonGitDirectory
            )
        );
        if !matches {
            return Err(AppError::BadRequest(
                "declared root kind does not match the filesystem".into(),
            ));
        }
    }
    Ok(roots)
}

pub(super) async fn edit(
    State(state): State<AppState>,
    RoutePath(project_id): RoutePath<String>,
    Json(input): Json<EditBlueprint>,
) -> Result<Json<Blueprint>, AppError> {
    let roots = validate_roots(input.roots)?;
    if !state
        .db
        .replace_active_project_blueprint_roots(&project_id, &roots)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound("active Project not found".into()));
    }
    let Json(projects) = list(State(state)).await?;
    projects
        .into_iter()
        .find(|p| p.id == project_id)
        .map(Json)
        .ok_or_else(|| AppError::NotFound("active Project not found".into()))
}

pub(super) async fn archive(
    State(state): State<AppState>,
    RoutePath(project_id): RoutePath<String>,
) -> Result<StatusCode, AppError> {
    if !state
        .db
        .archive_project_blueprint(&project_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
    {
        return Err(AppError::NotFound("active Project not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}
