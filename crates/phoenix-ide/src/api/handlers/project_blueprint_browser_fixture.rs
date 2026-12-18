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
                        ))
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

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn project_blueprint_real_browser() {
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
        .args(["init", "-q"])
        .arg(&git)
        .status()
        .unwrap()
        .success());
    std::fs::write(git.join("keep"), "git-content").unwrap();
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
        vec![git.to_str().unwrap(), replacement.to_str().unwrap()]
    );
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
}
