use super::*;
use axum::{
    extract::Path,
    routing::{get, post},
    Json,
};
use phoenix_db::{ProjectBlueprint, ProjectBlueprintRoot, ProjectRootKind};
use serde::Deserialize;
use serde_json::json;
use tower::ServiceExt;

#[derive(Deserialize)]
struct Input {
    name: String,
    roots: Vec<InputRoot>,
}
#[derive(Deserialize)]
struct EditInput {
    roots: Vec<InputRoot>,
}
#[derive(Deserialize)]
struct InputRoot {
    kind: String,
    location: String,
}

fn wire(project: &ProjectBlueprint) -> serde_json::Value {
    json!({"id": project.id, "name": project.name, "roots": project.roots.iter().map(|r| json!({"kind": match r.kind { ProjectRootKind::GitCheckout => "git_checkout", ProjectRootKind::Directory => "directory" }, "location": r.location})).collect::<Vec<_>>()})
}
async fn save(
    State(state): State<AppState>,
    Json(input): Json<Input>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let bad = |error: String| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": error})),
        )
    };
    let roots: Vec<_> = input
        .roots
        .into_iter()
        .map(|r| {
            Ok(ProjectBlueprintRoot {
                kind: match r.kind.as_str() {
                    "git_checkout" => ProjectRootKind::GitCheckout,
                    "directory" => ProjectRootKind::Directory,
                    _ => return Err(bad("invalid root kind".into())),
                },
                location: r.location,
            })
        })
        .collect::<Result<_, _>>()?;
    let project = ProjectBlueprint {
        id: uuid::Uuid::new_v4().to_string(),
        name: input.name,
        roots,
    };
    let validation_project = project.clone();
    tokio::task::spawn_blocking(move || {
        crate::project_root_observation::validate_blueprint(&validation_project)
    })
    .await
    .map_err(|e| bad(e.to_string()))?
    .map_err(|e| bad(format!("{e:?}")))?;
    state
        .db
        .insert_project_blueprint(&project.id, &project.name, &project.roots)
        .await
        .map_err(|e| bad(e.to_string()))?;
    Ok((StatusCode::CREATED, Json(wire(&project))))
}
async fn edit(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<EditInput>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let error = |status, message: String| (status, Json(json!({"error": message})));
    let mut project = state
        .db
        .get_project_blueprint(&id)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "Project not found".into()))?;
    project.roots = input
        .roots
        .into_iter()
        .map(|r| {
            Ok(ProjectBlueprintRoot {
                kind: match r.kind.as_str() {
                    "git_checkout" => ProjectRootKind::GitCheckout,
                    "directory" => ProjectRootKind::Directory,
                    _ => {
                        return Err(error(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "invalid root kind".into(),
                        ));
                    }
                },
                location: r.location,
            })
        })
        .collect::<Result<_, _>>()?;
    let validation_project = project.clone();
    tokio::task::spawn_blocking(move || {
        crate::project_root_observation::validate_blueprint(&validation_project)
    })
    .await
    .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| error(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:?}")))?;
    let replaced = state
        .db
        .replace_project_blueprint_roots(&id, &project.roots)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    if !replaced {
        return Err(error(StatusCode::NOT_FOUND, "Project not found".into()));
    }
    Ok(Json(wire(&project)))
}
async fn list(State(state): State<AppState>) -> Result<Json<serde_json::Value>, StatusCode> {
    let projects = state
        .db
        .list_project_blueprints()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        json!({"projects": projects.iter().map(wire).collect::<Vec<_>>() }),
    ))
}

async fn archive(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<serde_json::Value>)> {
    let archived = state.db.archive_project_blueprint(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
    })?;
    if archived {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error": "Project not found"})),
        ))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemberInput {
    request_id: String,
}

type FixtureError = (StatusCode, Json<serde_json::Value>);
fn fixture_error(status: StatusCode, message: &(impl ToString + ?Sized)) -> FixtureError {
    (status, Json(json!({"error": message.to_string()})))
}

async fn member_receipt(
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
    let roots: Vec<_> = roots.into_iter().map(|(kind, location)| json!({"kind": if kind == "git_checkout" { "managed_git" } else { "shared_folder" }, "location": location})).collect();
    Ok(json!({"id": product_id, "requestId": request_id, "status": "pending", "roots": roots}))
}

async fn list_members(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, FixtureError> {
    if state
        .db
        .get_project_blueprint(&id)
        .await
        .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .is_none()
    {
        return Err(fixture_error(StatusCode::NOT_FOUND, "Project not found"));
    }
    let ids: Vec<String> = sqlx::query_scalar("SELECT request_id FROM product_creation_projects WHERE project_id = ?1 ORDER BY request_id")
        .bind(id).fetch_all(state.db.pool()).await.map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let mut members = Vec::new();
    for request_id in ids {
        members.push(member_receipt(&state, &request_id).await?);
    }
    Ok(Json(json!({"members": members})))
}

async fn accept_member(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<MemberInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), FixtureError> {
    use phoenix_db::{ProductCreationAcceptOutcome, ProductCreationIntent, ProductCreationOrigin};
    uuid::Uuid::parse_str(&input.request_id)
        .map_err(|e| fixture_error(StatusCode::UNPROCESSABLE_ENTITY, &e))?;
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT project_id FROM product_creation_projects WHERE request_id = ?1",
    )
    .bind(&input.request_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let capture = if existing.is_none() {
        let project = state
            .db
            .get_project_blueprint(&id)
            .await
            .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?
            .ok_or_else(|| fixture_error(StatusCode::NOT_FOUND, "Project not found"))?;
        Some(
            tokio::task::spawn_blocking(move || {
                crate::project_root_observation::validate_project_capture(&project)
            })
            .await
            .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?
            .map_err(|e| fixture_error(StatusCode::UNPROCESSABLE_ENTITY, &e))?,
        )
    } else {
        None
    };
    let intent = ProductCreationIntent {
        access_plan: None,
        origin: ProductCreationOrigin::UserApi,
        cwd: id.clone(),
        objective: "Project member".into(),
        model: None,
        effort: None,
        images: Vec::new(),
        llm_language: phoenix_core::llm_language::LlmLanguage::default(),
        workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
    };
    match state
        .db
        .accept_project_member(&input.request_id, &id, &intent, capture.as_ref())
        .await
        .map_err(|e| fixture_error(StatusCode::CONFLICT, &e))?
    {
        ProductCreationAcceptOutcome::Accepted(_) | ProductCreationAcceptOutcome::Replayed(_) => {
            Ok((
                StatusCode::ACCEPTED,
                Json(member_receipt(&state, &input.request_id).await?),
            ))
        }
        ProductCreationAcceptOutcome::Conflict => Err(fixture_error(
            StatusCode::CONFLICT,
            "request identity conflict",
        )),
    }
}

async fn read(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    state
        .db
        .get_project_blueprint(&id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
        })?
        .map(|p| Json(wire(&p)))
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "Project not found"})),
            )
        })
}

async fn assert_replaced_checkout_refused(
    db: &phoenix_db::Database,
    claimed: &phoenix_db::ClaimedProductCreationJob,
    git: &std::path::Path,
) {
    let saved = git.with_extension("saved");
    let before = db
        .get_product_creation_resource_reservations(&claimed.job.request_id)
        .await
        .unwrap();
    std::fs::rename(git, &saved).unwrap();
    std::fs::create_dir(git).unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q"])
        .arg(git)
        .status()
        .unwrap()
        .success());
    std::fs::write(git.join("sentinel"), b"unchanged").unwrap();
    assert!(
        crate::runtime::creation_worker::prepare_project_root_start(db, claimed, 0)
            .await
            .is_err()
    );
    assert!(db
        .project_root_start(&claimed.job.request_id, 0, &claimed.claim, None)
        .await
        .is_err());
    assert_eq!(std::fs::read(git.join("sentinel")).unwrap(), b"unchanged");
    assert!(!git.join(".git/phoenix-creation.lock").exists());
    let after = db
        .get_product_creation_resource_reservations(&claimed.job.request_id)
        .await
        .unwrap();
    assert_eq!(before.len(), after.len());
    for (old, new) in before.iter().zip(&after) {
        assert_eq!(old.generation, new.generation);
        assert_eq!(old.status, new.status);
    }
    std::fs::remove_dir_all(git).unwrap();
    std::fs::rename(saved, git).unwrap();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn project_blueprint_real_browser() {
    use phoenix_db::{ProductCreationIntent, ProductCreationOrigin};
    if std::env::var_os("PHOENIX_PROJECT_BROWSER_QUALIFY").is_none() {
        return;
    }
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let git = temp.path().join("git");
    let shared = temp.path().join("shared");
    let replacement = temp.path().join("replacement");
    std::fs::create_dir(&git).unwrap();
    std::fs::create_dir(&shared).unwrap();
    std::fs::create_dir(&replacement).unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q", "-b", "main"])
        .arg(&git)
        .status()
        .unwrap()
        .success());
    std::fs::write(git.join("keep"), "git-content").unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "initial"
        ])
        .current_dir(&git)
        .status()
        .unwrap()
        .success());
    std::fs::write(shared.join("keep"), "shared-content").unwrap();
    std::fs::write(replacement.join("keep"), "replacement-content").unwrap();
    let before = phoenix_core::git::test_command(&[])
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .current_dir(&git)
        .output()
        .unwrap();
    assert!(before.status.success());
    let dbpath = temp.path().join("fixture.db");
    let db = phoenix_db::Database::open_migrated_for_test(dbpath.to_str().unwrap())
        .await
        .unwrap();
    let state = super::hard_delete_cascade_tests::make_federated_test_state_with_db(db.clone());
    let mut ungated_state = state.clone();
    ungated_state.password = None;
    let (production_router, inventory) = super::create_router_with_inventory(ungated_state);
    for path in inventory.owner_layer.iter().chain(&inventory.peer_layer) {
        assert!(!path.starts_with("/api/test/projects"));
        assert!(!(path.starts_with("/api/") && path.contains("{*")));
    }
    let absent = production_router
        .oneshot(
            axum::http::Request::builder()
                .uri("/api/test/projects/capability")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(absent.status(), StatusCode::UNAUTHORIZED);
    let production = super::create_router(state.clone());
    let test_routes = axum::Router::new()
        .route(
            "/api/test/projects/capability",
            get(|| async { Json(json!({"enabled": true})) }),
        )
        .route("/api/test/projects/blueprints", post(save).get(list))
        .route("/api/test/projects/blueprints/{id}", get(read).put(edit))
        .route("/api/test/projects/blueprints/{id}/archive", post(archive))
        .route(
            "/api/test/projects/blueprints/{id}/members",
            get(list_members).post(accept_member),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::api::auth::auth_middleware,
        ))
        .with_state(state.clone());
    let index = workspace.join("ui/dist/index.html");
    let app = test_routes
        .route(
            "/new",
            get(move || {
                let index = index.clone();
                async move { axum::response::Html(std::fs::read_to_string(index).unwrap()) }
            }),
        )
        .nest_service(
            "/assets",
            tower_http::services::ServeDir::new(workspace.join("ui/dist/assets")),
        )
        .fallback_service(production);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base = format!("http://{addr}");
    let response = reqwest::get(format!("{base}/api/test/projects/capability"))
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    let missing = reqwest::Client::new()
        .put(format!(
            "{base}/api/test/projects/blueprints/{}",
            uuid::Uuid::new_v4()
        ))
        .bearer_auth(crate::api::federation::gate::TEST_OWNER_PASSWORD)
        .json(&json!({"roots": [{"kind": "directory", "location": shared}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    #[cfg(unix)]
    {
        use std::os::unix::{ffi::OsStringExt, fs::symlink};
        let invalid = temp
            .path()
            .join(std::ffi::OsString::from_vec(b"non-utf8-\xff".to_vec()));
        std::fs::create_dir(&invalid).unwrap();
        let link = temp.path().join("utf8-link");
        symlink(&invalid, &link).unwrap();
        let project_id = uuid::Uuid::new_v4().to_string();
        db.insert_project_blueprint(
            &project_id,
            "Non UTF-8",
            &[ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: link.to_str().unwrap().to_owned(),
            }],
        )
        .await
        .unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let response = reqwest::Client::new()
            .post(format!(
                "{base}/api/test/projects/blueprints/{project_id}/members"
            ))
            .bearer_auth(crate::api::federation::gate::TEST_OWNER_PASSWORD)
            .json(&json!({"requestId": request_id}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
        let body: serde_json::Value = response.json().await.unwrap();
        assert!(body["error"].as_str().unwrap().contains("not UTF-8"));
        let jobs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM product_creation_jobs WHERE request_id = ?1")
                .bind(&request_id)
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(jobs, 0);
    }
    let output = tokio::process::Command::new("node")
        .arg("scripts/project-blueprint-journey.mjs")
        .current_dir(workspace.join("ui"))
        .env("PHOENIX_PROJECT_BASE_URL", &base)
        .env("PHOENIX_PROJECT_GIT_ROOT", &git)
        .env("PHOENIX_PROJECT_SHARED_ROOT", &shared)
        .env("PHOENIX_PROJECT_REPLACEMENT_ROOT", &replacement)
        .env(
            "PHOENIX_PROJECT_PASSWORD",
            crate::api::federation::gate::TEST_OWNER_PASSWORD,
        )
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "browser failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let receipt: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("browser receipt");
    let id = receipt["projectId"].as_str().unwrap();
    let rejected_name = receipt["rejectedName"].as_str().unwrap();
    assert!(db.get_project_blueprint(id).await.unwrap().is_none());
    let archived: i64 = sqlx::query_scalar("SELECT archived FROM named_projects WHERE id = ?1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(archived, 1);
    let locations: Vec<String> = sqlx::query_scalar(
        "SELECT location FROM named_project_roots WHERE project_id = ?1 ORDER BY ordinal",
    )
    .bind(id)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        locations,
        vec![git.to_str().unwrap(), shared.to_str().unwrap()]
    );
    let request_id = receipt["requestId"].as_str().unwrap();
    let member_id = receipt["memberId"].as_str().unwrap();
    let (product_id, status): (String, String) = sqlx::query_as(
        "SELECT product_conversation_id, status FROM product_creation_jobs WHERE request_id = ?1",
    )
    .bind(request_id)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(product_id, member_id);
    assert_eq!(status, "accepted");
    let captured: Vec<(String, String, String)> = sqlx::query_as("SELECT kind, location, resolved_path FROM product_creation_project_roots WHERE request_id = ?1 ORDER BY ordinal")
        .bind(request_id).fetch_all(db.pool()).await.unwrap();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[0].1, git.to_str().unwrap());
    assert_eq!(captured[1].1, replacement.to_str().unwrap());
    assert_eq!(
        captured[0].2,
        std::fs::canonicalize(&git).unwrap().to_str().unwrap()
    );
    assert_eq!(
        captured[1].2,
        std::fs::canonicalize(&replacement)
            .unwrap()
            .to_str()
            .unwrap()
    );
    let deadline = phoenix_time::utc_now();
    assert!(db
        .claim_product_creation(
            request_id,
            "test",
            "test",
            deadline,
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());
    let claimed = db
        .claim_project_product_creation(
            request_id,
            "project-worker",
            "first",
            deadline,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .expect("Project claim");
    assert!(db
        .claim_project_product_creation(
            request_id,
            "other",
            "other",
            deadline,
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());
    let identities: (String, String, String) = sqlx::query_as("SELECT checkout_identity, git_dir_identity, common_dir_identity FROM product_creation_project_roots WHERE request_id = ?1 AND ordinal = 0")
        .bind(request_id).fetch_one(db.pool()).await.unwrap();
    sqlx::query("UPDATE product_creation_project_roots SET checkout_identity = NULL WHERE request_id = ?1 AND ordinal = 0")
        .bind(request_id).execute(db.pool()).await.unwrap();
    assert!(
        crate::runtime::creation_worker::prepare_project_root_start(&db, &claimed, 0)
            .await
            .is_err()
    );
    assert!(db
        .get_product_creation_resource_reservations(request_id)
        .await
        .unwrap()
        .is_empty());
    sqlx::query("UPDATE product_creation_project_roots SET checkout_identity = ?2 WHERE request_id = ?1 AND ordinal = 0")
        .bind(request_id).bind(&identities.0).execute(db.pool()).await.unwrap();
    assert_replaced_checkout_refused(&db, &claimed, &git).await;
    let start = crate::runtime::creation_worker::prepare_project_root_start(&db, &claimed, 0)
        .await
        .unwrap();
    let original = phoenix_core::git::test_command(&[])
        .args(["rev-parse", "refs/heads/main"])
        .current_dir(&git)
        .output()
        .unwrap();
    assert!(original.status.success());
    assert_eq!(start.0, String::from_utf8(original.stdout).unwrap().trim());
    assert_eq!(start.1, "main");
    assert!(!std::path::Path::new(&start.2).exists());
    assert!(db
        .project_root_start(request_id, 1, &claimed.claim, None)
        .await
        .is_err());
    assert!(phoenix_core::git::test_command(&[])
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "advance"
        ])
        .current_dir(&git)
        .status()
        .unwrap()
        .success());
    let moved = phoenix_core::git::test_command(&[])
        .args(["rev-parse", "refs/heads/main"])
        .current_dir(&git)
        .output()
        .unwrap();
    assert!(moved.status.success());
    assert_ne!(start.0, String::from_utf8(moved.stdout).unwrap().trim());
    let replacement_claim = db
        .claim_project_product_creation(
            request_id,
            "replacement-worker",
            "second",
            deadline + chrono::Duration::seconds(601),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .expect("expired Project claim is replaceable");
    assert!(db
        .project_root_start(request_id, 0, &claimed.claim, None)
        .await
        .is_err());
    assert_replaced_checkout_refused(&db, &replacement_claim, &git).await;
    let retried =
        crate::runtime::creation_worker::prepare_project_root_start(&db, &replacement_claim, 0)
            .await
            .unwrap();
    assert_eq!(start, retried);
    assert!(!std::path::Path::new(&retried.2).exists());
    let reservations = db
        .get_product_creation_resource_reservations(request_id)
        .await
        .unwrap();
    assert_eq!(reservations.len(), 1);
    assert_eq!(
        reservations[0].generation,
        replacement_claim.claim.generation
    );
    assert_eq!(reservations[0].status, "reserved");
    assert!(reservations[0].ownership_token.is_none());
    assert!(!db
        .admit_project_creation_effect(request_id, 0, &claimed.claim, "stale")
        .await
        .unwrap());
    let (first, second) = tokio::join!(
        db.admit_project_creation_effect(request_id, 0, &replacement_claim.claim, "first-effect"),
        db.admit_project_creation_effect(request_id, 0, &replacement_claim.claim, "second-effect"),
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first, second);
    let winner = if first {
        "first-effect"
    } else {
        "second-effect"
    };
    assert!(!db
        .complete_project_creation_no_effect(request_id, 0, &replacement_claim.claim, "wrong")
        .await
        .unwrap());
    assert!(db
        .complete_project_creation_no_effect(request_id, 0, &replacement_claim.claim, winner)
        .await
        .unwrap());
    assert!(db
        .admit_project_creation_effect(request_id, 0, &replacement_claim.claim, "unresolved")
        .await
        .unwrap());
    assert!(db
        .claim_project_product_creation(
            request_id,
            "third-worker",
            "third",
            deadline + chrono::Duration::seconds(1202),
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());
    assert!(db
        .project_root_start(request_id, 0, &replacement_claim.claim, None)
        .await
        .is_err());
    assert!(!db
        .reset_product_creation_resource_after_cleanup(
            request_id,
            &replacement_claim.claim,
            &retried.2,
            deadline
        )
        .await
        .unwrap());
    assert!(db
        .cancel_product_creation(request_id, deadline + chrono::Duration::seconds(1203))
        .await
        .unwrap());
    assert!(db.next_product_creation_deadline().await.unwrap().is_none());
    assert!(db
        .claim_next_product_creation_cleanup(
            "cleanup",
            "cleanup-token",
            deadline + chrono::Duration::seconds(1204),
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());
    let reopened = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    let outstanding: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id = ?1 AND effect_token = 'unresolved'")
        .bind(request_id).fetch_one(reopened.pool()).await.unwrap();
    assert_eq!(outstanding, 1);
    assert!(reopened
        .claim_next_product_creation_cleanup(
            "cleanup",
            "cleanup-token",
            deadline + chrono::Duration::seconds(1205),
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());
    assert!(!std::path::Path::new(&retried.2).exists());
    assert!(!reopened
        .admit_project_creation_effect(request_id, 0, &replacement_claim.claim, "after-cancel")
        .await
        .unwrap());
    assert!(!reopened
        .complete_project_creation_no_effect(request_id, 0, &replacement_claim.claim, "wrong")
        .await
        .unwrap());
    assert!(reopened
        .next_product_creation_deadline()
        .await
        .unwrap()
        .is_none());
    assert!(reopened
        .complete_project_creation_no_effect(request_id, 0, &replacement_claim.claim, "unresolved")
        .await
        .unwrap());
    assert!(reopened
        .next_product_creation_deadline()
        .await
        .unwrap()
        .is_some());
    let cleanup = reopened
        .claim_next_product_creation_cleanup(
            "cleanup",
            "cleanup-token",
            deadline + chrono::Duration::seconds(1205),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .expect("no-effect completion unblocks cancellation cleanup");
    assert_eq!(cleanup.job.request_id, request_id);
    let ordinary_intent = ProductCreationIntent {
        cwd: git.to_str().unwrap().to_string(),
        objective: "Single root control".into(),
        origin: ProductCreationOrigin::UserApi,
        model: None,
        effort: None,
        access_plan: None,
        workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
        llm_language: phoenix_core::llm_language::LlmLanguage::default(),
        images: Vec::new(),
    };
    db.accept_product_creation("single-root-control", &ordinary_intent)
        .await
        .unwrap();
    assert!(db
        .claim_project_product_creation(
            "single-root-control",
            "wrong-worker",
            "wrong-token",
            deadline,
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());
    assert!(db
        .claim_product_creation(
            "single-root-control",
            "ordinary-worker",
            "ordinary-token",
            deadline,
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_some());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM named_projects WHERE name = ?1")
        .bind(rejected_name)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM named_project_roots WHERE project_id = ?1")
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        std::fs::read_to_string(git.join("keep")).unwrap(),
        "git-content"
    );
    assert_eq!(
        std::fs::read_to_string(shared.join("keep")).unwrap(),
        "shared-content"
    );
    assert_eq!(std::fs::read_dir(&shared).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&replacement).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_to_string(replacement.join("keep")).unwrap(),
        "replacement-content"
    );
    let after = phoenix_core::git::test_command(&[])
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .current_dir(&git)
        .output()
        .unwrap();
    assert!(after.status.success());
    assert_eq!(before.stdout, after.stdout);
    server.abort();
    reopened.pool().close().await;
    db.pool().close().await;
    drop(reopened);
    drop(db);
    let restarted = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    let persisted: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id = ?1 AND effect_token = 'unresolved'")
        .bind(request_id).fetch_one(restarted.pool()).await.unwrap();
    assert_eq!(persisted, 1);
    assert!(restarted
        .claim_next_product_creation_cleanup(
            "restart-cleanup",
            "restart-token",
            deadline + chrono::Duration::seconds(1206),
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());
}
