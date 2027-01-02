#[cfg(any(target_os = "linux", target_os = "macos"))]
mod browser_files;

use super::{get, AppState, Json, RecordedRouter, State, StatusCode};
use crate::api::auth::OwnerAuthenticated;
use phoenix_db::{ProjectBlueprint, ProjectBlueprintRoot, ProjectRootKind};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewProject {
    name: String,
    checkout_one: String,
    checkout_two: Option<String>,
    shared_folder: Option<String>,
}

#[derive(Serialize)]
struct Project {
    id: String,
    name: String,
    checkout_one: String,
    checkout_two: Option<String>,
    shared_folder: Option<String>,
}

fn supported(project: ProjectBlueprint) -> Option<Project> {
    match project.roots.as_slice() {
        [first] if first.kind == ProjectRootKind::GitCheckout => Some(Project {
            id: project.id,
            name: project.name,
            checkout_one: first.location.clone(),
            checkout_two: None,
            shared_folder: None,
        }),
        [first, second, shared]
            if first.kind == ProjectRootKind::GitCheckout
                && second.kind == ProjectRootKind::GitCheckout
                && shared.kind == ProjectRootKind::Directory =>
        {
            Some(Project {
                id: project.id,
                name: project.name,
                checkout_one: first.location.clone(),
                checkout_two: Some(second.location.clone()),
                shared_folder: Some(shared.location.clone()),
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
    let router = RecordedRouter::new();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let router = router.route(
        "/api/managed-projects/members/{id}/files",
        get(browser_files::browse),
    );
    router
        .route("/api/managed-projects", get(list).post(save))
        .route("/api/managed-projects/member-groups", get(member_groups))
        .route(
            "/api/managed-projects/{project_id}",
            axum::routing::put(edit),
        )
        .route(
            "/api/managed-projects/{project_id}/archive",
            super::post(archive),
        )
        .route(
            "/api/managed-projects/{project_id}/members",
            super::post(create_member),
        )
        .route(
            "/api/managed-projects/{project_id}/members/settle",
            super::post(settle_member),
        )
        .route(
            "/api/managed-projects/conversations/{conversation_id}/edit-recovery",
            get(edit_recovery),
        )
}

#[derive(Deserialize)]
struct RecoveryPage {
    before: Option<i64>,
}

#[derive(Serialize)]
struct EditRecoveryRecord {
    sequence: i64,
    outcome: String,
    checkout_leaf: String,
    checkout_path_on_server: String,
    checkout_device_inode: String,
    workspace_device_inode: String,
    candidate_path_on_server: String,
}

#[derive(Serialize)]
struct EditRecoveryPage {
    guidance: &'static str,
    records: Vec<EditRecoveryRecord>,
    next_before: Option<i64>,
}

async fn edit_recovery(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
    axum::extract::Path(conversation_id): axum::extract::Path<String>,
    axum::extract::Query(page): axum::extract::Query<RecoveryPage>,
) -> Result<Json<EditRecoveryPage>, StatusCode> {
    enabled()?;
    let before = page.before.unwrap_or(i64::MAX);
    if before <= 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let request_id: Option<String> = sqlx::query_scalar("SELECT member.request_id FROM conversations conversation JOIN work_scopes scope ON scope.id=conversation.work_scope_id JOIN managed_project_members member ON member.request_id=scope.project_mapping_request_id JOIN product_creation_jobs job ON job.request_id=member.request_id WHERE conversation.id=?1 AND job.status='published'")
        .bind(&conversation_id).fetch_optional(state.db.pool()).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let request_id = request_id.ok_or(StatusCode::NOT_FOUND)?;
    recovery_page(state.db.pool(), &request_id, before)
        .await
        .map(Json)
}

type ManagedRecoveryRow = (i64, String, String, String, String, String, String, String);

async fn recovery_page(
    pool: &sqlx::SqlitePool,
    request_id: &str,
    before: i64,
) -> Result<EditRecoveryPage, StatusCode> {
    let mut rows: Vec<ManagedRecoveryRow> = sqlx::query_as("SELECT rowid, effect_token, custody_workspace, custody_workspace_identity, leaf_name, outcome, checkout_path, checkout_identity FROM managed_direct_turn_edits WHERE request_id=?1 AND rowid<?2 AND outcome != 'refused' ORDER BY rowid DESC LIMIT 101")
        .bind(request_id).bind(before).fetch_all(pool).await.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let has_older = rows.len() > 100;
    rows.truncate(100);
    let next_before = if has_older {
        rows.last().map(|row| row.0)
    } else {
        None
    };
    let records = rows
        .into_iter()
        .map(
            |(
                sequence,
                token,
                workspace,
                workspace_device_inode,
                checkout_leaf,
                outcome,
                checkout_path_on_server,
                checkout_device_inode,
            )| {
                EditRecoveryRecord {
                    sequence,
                    outcome,
                    checkout_leaf,
                    checkout_path_on_server,
                    checkout_device_inode,
                    workspace_device_inode,
                    candidate_path_on_server: format!("{workspace}/.phoenix-edit-{token}"),
                }
            },
        )
        .collect();
    Ok(EditRecoveryPage {
        guidance: "These are unverified server-side candidates. Verify the recorded checkout and workspace identities without following links before inspecting. If moved or mismatched, preserve both objects and locate the recorded identity. For each token also inspect possible .phoenix-observe-{token}-target and .phoenix-observe-{token}-displaced entries in that workspace; these may be retained observation links. Never unlink, replay or roll back blindly. Admitted or uncertain effects fence the checkout. Records are newest first; if next_before is present, append ?before=<next_before> to this report URL to view older records.",
        records, next_before,
    })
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
    let project = blueprint(uuid::Uuid::new_v4().to_string(), input)?;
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

fn blueprint(id: String, input: NewProject) -> Result<ProjectBlueprint, StatusCode> {
    if input.name.trim().is_empty() || input.name.contains('\0') {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let mut roots = vec![ProjectBlueprintRoot {
        kind: ProjectRootKind::GitCheckout,
        location: input.checkout_one,
    }];
    match (input.checkout_two, input.shared_folder) {
        (None, None) => {}
        (Some(checkout), Some(shared)) => {
            roots.push(ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: checkout,
            });
            roots.push(ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: shared,
            });
        }
        _ => return Err(StatusCode::UNPROCESSABLE_ENTITY),
    }
    Ok(ProjectBlueprint {
        id,
        name: input.name,
        roots,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditProject {
    expected: NewProject,
    replacement: NewProject,
}

async fn edit(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(input): Json<EditProject>,
) -> Result<Json<Project>, StatusCode> {
    enabled()?;
    let expected = blueprint(id.clone(), input.expected)?;
    let replacement = blueprint(id, input.replacement)?;
    let check = replacement.clone();
    tokio::task::spawn_blocking(move || {
        crate::project_root_observation::validate_blueprint(&check)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    if !state
        .db
        .compare_replace_project_blueprint(&expected, &replacement)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(Json(
        supported(replacement).ok_or(StatusCode::INTERNAL_SERVER_ERROR)?,
    ))
}

async fn archive(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(expected): Json<NewProject>,
) -> Result<StatusCode, StatusCode> {
    enabled()?;
    let expected = blueprint(id, expected)?;
    if !state
        .db
        .compare_archive_project_blueprint(&expected)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct MemberGroupRow {
    project_id: String,
    name: String,
    archived: bool,
    product_conversation_id: String,
}

async fn member_groups(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
) -> Result<Json<Vec<MemberGroupRow>>, StatusCode> {
    enabled()?;
    let rows: Vec<(String, String, bool, String)> = sqlx::query_as(
        "SELECT DISTINCT p.id, p.name, p.archived, j.product_conversation_id
         FROM managed_project_members m
         JOIN product_creation_projects c ON c.request_id = m.request_id
         JOIN named_projects p ON p.id = c.project_id
         JOIN product_creation_jobs j ON j.request_id = m.request_id
         WHERE j.product_conversation_id IS NOT NULL",
    )
    .fetch_all(state.db.pool())
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        rows.into_iter()
            .map(
                |(project_id, name, archived, product_conversation_id)| MemberGroupRow {
                    project_id,
                    name,
                    archived,
                    product_conversation_id,
                },
            )
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManagedMemberRequest {
    creation: crate::api::types::CreateProductConversationRequest,
    expected_roots: Vec<(String, String)>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum SettlementResponse {
    Accepted {
        request_id: String,
        product_conversation_id: String,
    },
    Successor {
        request_id: String,
        successor_request_id: String,
    },
}

#[cfg(unix)]
fn validate_managed_creation_intent(
    request: &crate::api::types::CreateProductConversationRequest,
) -> Result<(), super::AppError> {
    use super::AppError;
    if uuid::Uuid::parse_str(&request.request_id).is_err()
        || request.objective.trim().is_empty()
        || request
            .model
            .as_ref()
            .is_some_and(|model| model.trim().is_empty())
        || request
            .access_plan
            .as_ref()
            .is_some_and(|plan| plan.trim().is_empty())
        || request.images.len() > 20
        || request
            .images
            .iter()
            .any(|image| image.media_type.trim().is_empty() || image.data.trim().is_empty())
        || request
            .images
            .iter()
            .map(|image| image.data.len())
            .sum::<usize>()
            > 35_000_000
    {
        return Err(AppError::BadRequest(
            "Invalid Project creation intent".into(),
        ));
    }
    Ok(())
}

#[cfg(unix)]
async fn settle_member(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
    axum::extract::Path(project_id): axum::extract::Path<String>,
    Json(input): Json<ManagedMemberRequest>,
) -> Result<Json<SettlementResponse>, super::AppError> {
    use super::AppError;
    if enabled().is_err() {
        return Err(AppError::NotFound("managed Projects are disabled".into()));
    }
    let roots = &input.expected_roots;
    let supported_shape = matches!(roots.as_slice(), [first] if first.0 == "git_checkout")
        || matches!(roots.as_slice(), [first, second, shared] if first.0 == "git_checkout" && second.0 == "git_checkout" && shared.0 == "directory");
    if !supported_shape || roots[0].1 != input.creation.cwd {
        return Err(AppError::BadRequest(
            "Invalid expected Project recipe".into(),
        ));
    }
    validate_managed_creation_intent(&input.creation)?;
    let request_id = input.creation.request_id.clone();
    let outcome = crate::conversation_actions::settle_managed_project_request(
        state.runtime.as_ref(),
        &project_id,
        &input.creation,
        roots,
    )
    .await?;
    Ok(Json(match outcome {
        phoenix_db::PausedProjectSettlement::Accepted(product_conversation_id) => {
            SettlementResponse::Accepted {
                request_id,
                product_conversation_id,
            }
        }
        phoenix_db::PausedProjectSettlement::Successor(successor_request_id) => {
            SettlementResponse::Successor {
                request_id,
                successor_request_id,
            }
        }
        phoenix_db::PausedProjectSettlement::Conflict => {
            return Err(AppError::Conflict(Box::new(
                crate::api::ConflictErrorResponse::new(
                    "request_id conflicts with settled creation intent",
                    "product_creation_request_conflict",
                ),
            )))
        }
    }))
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
async fn create_member(
    _owner: OwnerAuthenticated,
    State(state): State<AppState>,
    axum::extract::Path(project_id): axum::extract::Path<String>,
    Json(input): Json<ManagedMemberRequest>,
) -> Result<
    (
        StatusCode,
        Json<crate::api::types::ProductConversationCreateAcceptedResponse>,
    ),
    super::AppError,
> {
    use super::AppError;
    let request = input.creation;
    let expected_roots = input.expected_roots;
    if enabled().is_err() {
        return Err(AppError::NotFound("managed Projects are disabled".into()));
    }
    validate_managed_creation_intent(&request)?;
    let supported_shape = matches!(expected_roots.as_slice(), [first] if first.0 == "git_checkout")
        || matches!(expected_roots.as_slice(), [first, second, shared] if first.0 == "git_checkout" && second.0 == "git_checkout" && shared.0 == "directory");
    if !supported_shape || expected_roots[0].1 != request.cwd {
        return Err(AppError::BadRequest(
            "Invalid expected Project recipe".into(),
        ));
    }
    match crate::conversation_actions::bind_managed_project_successor(
        state.runtime.as_ref(), &project_id, &request, &expected_roots,
    ).await? {
        phoenix_db::ProjectSubmissionBinding::Proceed => {},
        phoenix_db::ProjectSubmissionBinding::Settled => return Err(AppError::TypedBadRequest {
            message: "This request has already been settled. Return to Project recovery and select the saved successor; do not retry this request.".into(),
            error_type: "managed_request_settled".into(),
        }),
        phoenix_db::ProjectSubmissionBinding::Conflict => return Err(AppError::Conflict(Box::new(
            crate::api::ConflictErrorResponse::new("request_id conflicts with the saved Project request", "product_creation_request_conflict"),
        ))),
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
    if !existing && project.is_none() {
        return Err(AppError::TypedBadRequest { message: "Project is unavailable or archived. Review the original Project; this request may already have been accepted.".into(), error_type: "managed_recipe_changed".into() });
    }
    let capture = if let Some(project) = project {
        let actual: Vec<(String, String)> = project
            .roots
            .iter()
            .map(|root| {
                (
                    match root.kind {
                        ProjectRootKind::GitCheckout => "git_checkout",
                        ProjectRootKind::Directory => "directory",
                    }
                    .into(),
                    root.location.clone(),
                )
            })
            .collect();
        if supported(project.clone()).is_none() || actual != expected_roots {
            return Err(AppError::TypedBadRequest {
                message: "Project recipe changed. Review the saved Project; this request remains bound to the original recipe and may already have been accepted.".into(),
                error_type: "managed_recipe_changed".into(),
            });
        }
        Some(
            tokio::task::spawn_blocking(move || {
                let unavailable = || project.roots.iter().enumerate().find_map(|(index, root)| {
                    if std::fs::metadata(&root.location).is_ok_and(|metadata| metadata.is_dir()) { return None; }
                    let role = ["Git checkout 1", "Git checkout 2", "shared folder"][index];
                    Some(AppError::TypedBadRequest { message: format!("{role} is unavailable on the server: {}. Check Project recovery first; this request may already have been settled. If it is still unresolved, restore this root before retrying.", root.location), error_type: "managed_root_unavailable".into() })
                });
                if let Some(error) = unavailable() { return Err(error); }
                crate::project_root_observation::validate_project_capture(&project)
                    .map_err(|error| {
                        unavailable().or_else(|| unavailable_root_error(&project))
                            .unwrap_or(AppError::BadRequest(error))
                    })
            })
            .await
            .map_err(|error| AppError::Internal(error.to_string()))??,
        )
    } else {
        None
    };
    let accepted = crate::conversation_actions::accept_managed_project_member(
        state.runtime.as_ref(),
        &project_id,
        &request,
        &expected_roots,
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

#[cfg(unix)]
fn unavailable_root_error(project: &ProjectBlueprint) -> Option<super::AppError> {
    use super::AppError;
    let validation = crate::project_root_observation::validate_blueprint(project).err()?;
    unavailable_root_index(project, &validation).map(|index| {
        let role = ["Git checkout 1", "Git checkout 2", "shared folder"][index];
        AppError::TypedBadRequest {
            message: format!(
                "{role} is unavailable on the server: {}. Check Project recovery first; this request may already have been settled. If it is still unresolved, restore this root before retrying.",
                project.roots[index].location
            ),
            error_type: "managed_root_unavailable".into(),
        }
    })
}

#[cfg(unix)]
fn unavailable_root_index(
    project: &ProjectBlueprint,
    error: &crate::project_root_observation::BlueprintValidationError,
) -> Option<usize> {
    use crate::project_root_observation::{BlueprintValidationError, RootObservation};
    let BlueprintValidationError::Root { root, reason } = error else {
        return None;
    };
    let index = project
        .roots
        .iter()
        .position(|configured| configured.location == root.configured_location)?;
    if reason.starts_with("resolve root: ") || reason.starts_with("read root directory: ") {
        return Some(index);
    }
    let observed = crate::project_root_observation::observe_blueprint(project);
    (project.roots[index].kind == ProjectRootKind::GitCheckout
        && observed[index].observation == RootObservation::NonGitDirectory)
        .then_some(index)
}

#[cfg(not(unix))]
async fn settle_member() -> StatusCode {
    StatusCode::NOT_FOUND
}

#[cfg(not(unix))]
async fn create_member() -> StatusCode {
    StatusCode::NOT_FOUND
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recovery_page_shows_newest_fence_and_paginates_older_records() {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!(
            "../../../../phoenix-db/src/migrations/managed_direct_turn_edits.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        for index in 0..102 {
            sqlx::query("INSERT INTO managed_direct_turn_edits (request_id, effect_token, conversation_id, turn_id, workflow_id, workflow_version, generation, effect_id, attempt_id, process_incarnation, tool_use_id, checkout_path, checkout_identity, leaf_name, custody_workspace, custody_workspace_identity, expected_sha256, expected_length, replacement_sha256, replacement_length, outcome, detail) VALUES (?1, ?2, 'conversation', ?3, 1, 1, 1, 1, 1, 1, ?2, '/checkout', ?2, 'target', '/workspace', 'identity', 'old', 1, 'new', 1, ?4, ?5)")
                .bind("request").bind(format!("token-{index}")).bind(index).bind(match index { 100 => "uncertain", 101 => "refused", _ => "exchanged" }).bind(if index >= 100 { Some("detail") } else { None })
                .execute(&pool).await.unwrap();
        }
        let newest = recovery_page(&pool, "request", i64::MAX).await.unwrap();
        assert_eq!(newest.records.len(), 100);
        assert_eq!(newest.records[0].outcome, "uncertain");
        assert!(newest.records[0]
            .candidate_path_on_server
            .ends_with("token-100"));
        let older = recovery_page(&pool, "request", newest.next_before.unwrap())
            .await
            .unwrap();
        assert_eq!(older.records.len(), 1);
        assert!(newest
            .records
            .iter()
            .all(|record| record.sequence != older.records[0].sequence));
        assert!(older.records[0]
            .candidate_path_on_server
            .ends_with("token-0"));
        assert!(older.next_before.is_none());
        assert!(newest.guidance.contains("?before=<next_before>"));
    }

    #[test]
    fn invalid_managed_intent_is_rejected_before_successor_binding() {
        let request = |objective: &str, model: Option<&str>| {
            serde_json::from_value::<crate::api::types::CreateProductConversationRequest>(
                serde_json::json!({
                    "request_id": "6e9405d3-4cb4-49a8-b1fc-72a4c20f6971",
                    "cwd": "/checkout",
                    "objective": objective,
                    "model": model,
                    "images": [{"media_type": "image/png", "data": "aW1hZ2U="}]
                }),
            )
            .unwrap()
        };
        assert!(validate_managed_creation_intent(&request(" ", None)).is_err());
        assert!(validate_managed_creation_intent(&request("objective", Some(" "))).is_err());
        assert!(validate_managed_creation_intent(&request("objective", None)).is_ok());
    }

    #[test]
    fn invalid_project_name_is_an_input_error() {
        for name in ["  ", "bad\0name"] {
            let input = NewProject {
                name: name.into(),
                checkout_one: "/repo".into(),
                checkout_two: None,
                shared_folder: None,
            };
            assert!(matches!(
                blueprint("id".into(), input),
                Err(StatusCode::UNPROCESSABLE_ENTITY)
            ));
        }
    }

    #[test]
    fn empty_remaining_checkout_is_missing_but_other_invalid_roots_are_not() {
        use crate::project_root_observation::{BlueprintValidationError, RootDiagnostic};
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        let second = temp.path().join("second");
        let shared = temp.path().join("shared");
        for path in [&first, &second, &shared] {
            std::fs::create_dir(path).unwrap();
        }
        let mut project = ProjectBlueprint {
            id: "id".into(),
            name: "name".into(),
            roots: vec![
                ProjectBlueprintRoot {
                    kind: ProjectRootKind::GitCheckout,
                    location: first.to_str().unwrap().into(),
                },
                ProjectBlueprintRoot {
                    kind: ProjectRootKind::GitCheckout,
                    location: second.to_str().unwrap().into(),
                },
                ProjectBlueprintRoot {
                    kind: ProjectRootKind::Directory,
                    location: shared.to_str().unwrap().into(),
                },
            ],
        };
        assert_eq!(
            unavailable_root_index(
                &project,
                &crate::project_root_observation::validate_blueprint(&project).unwrap_err()
            ),
            Some(0)
        );
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&first)
            .status()
            .unwrap()
            .success());
        assert_eq!(
            unavailable_root_index(
                &project,
                &crate::project_root_observation::validate_blueprint(&project).unwrap_err()
            ),
            Some(1)
        );
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q"])
            .arg(&second)
            .status()
            .unwrap()
            .success());
        for (index, root) in project.roots.iter().enumerate() {
            for reason in [
                "resolve root: injected permission denied",
                "read root directory: injected permission denied",
            ] {
                let error = BlueprintValidationError::Root {
                    root: RootDiagnostic {
                        configured_location: root.location.clone(),
                        resolved_path: None,
                    },
                    reason: reason.into(),
                };
                assert_eq!(unavailable_root_index(&project, &error), Some(index));
            }
        }
        let invalid = BlueprintValidationError::Root {
            root: RootDiagnostic {
                configured_location: shared.to_str().unwrap().into(),
                resolved_path: None,
            },
            reason: "configured non-Git directory is a Git checkout".into(),
        };
        assert_eq!(unavailable_root_index(&project, &invalid), None);
        project.roots[2].location = temp.path().join("missing").to_string_lossy().into_owned();
        let Some(crate::api::handlers::AppError::TypedBadRequest {
            message,
            error_type,
        }) = unavailable_root_error(&project)
        else {
            panic!("expected unavailable-root guidance");
        };
        assert_eq!(error_type, "managed_root_unavailable");
        assert!(message.contains("may already have been settled"));
        assert!(message.contains("If it is still unresolved"));
        project.roots[2].location = first.to_str().unwrap().into();
        assert!(unavailable_root_error(&project).is_none());
    }

    #[tokio::test]
    async fn unavailable_placement_rejects_before_acceptance() {
        if std::env::var_os("PHOENIX_MANAGED_UNAVAILABLE_CHILD").is_none() {
            let temp = tempfile::tempdir().unwrap();
            let marker = temp.path().join("completed");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "api::handlers::managed_projects::tests::unavailable_placement_rejects_before_acceptance",
                    "--nocapture",
                ])
                .env("PHOENIX_MANAGED_UNAVAILABLE_CHILD", &marker)
                .env("PHOENIX_MANAGED_PROJECTS", "1")
                .spawn()
                .unwrap();
            let deadline = phoenix_time::Instant::now() + std::time::Duration::from_secs(120);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if phoenix_time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("unavailable placement subprocess timed out");
                }
                // test-timing-allow: polling observes subprocess exit under a deadline.
                phoenix_time::timer::sleep(std::time::Duration::from_millis(50)).await;
            };
            assert!(status.success());
            assert!(
                marker.is_file(),
                "unavailable placement test did not complete"
            );
            return;
        }
        assert_eq!(
            std::env::var("PHOENIX_MANAGED_PROJECTS").as_deref(),
            Ok("1")
        );
        let db = phoenix_db::Database::open_in_memory().await.unwrap();
        let state = super::super::hard_delete_cascade_tests::make_test_state_with_db(db.clone());
        let request_id = uuid::Uuid::new_v4().to_string();
        let request = crate::api::types::CreateProductConversationRequest {
            request_id: request_id.clone(),
            cwd: "/unused".into(),
            model: None,
            effort: None,
            objective: "inspect".into(),
            llm_language: None,
            images: Vec::new(),
            access_plan: None,
            workspace:
                phoenix_core::domain::product_creation::ProductCreationWorkspace::ManagedWorktree,
        };
        let result = create_member(
            OwnerAuthenticated,
            State(state),
            axum::extract::Path("unused-project".into()),
            Json(ManagedMemberRequest {
                creation: request,
                expected_roots: vec![
                    ("git_checkout".into(), "/unused".into()),
                    ("git_checkout".into(), "/unused-second".into()),
                    ("directory".into(), "/unused-shared".into()),
                ],
            }),
        )
        .await;
        assert!(matches!(
            result,
            Err(super::super::AppError::Unavailable(_))
        ));
        assert!(db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .is_none());
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM managed_project_members WHERE request_id = ?1",
        )
        .bind(&request_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 0);
        std::fs::write(
            std::env::var_os("PHOENIX_MANAGED_UNAVAILABLE_CHILD").unwrap(),
            "completed",
        )
        .unwrap();
    }
}
