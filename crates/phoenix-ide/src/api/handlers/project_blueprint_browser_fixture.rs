#[cfg(any(target_os = "linux", target_os = "macos"))]
fn private_explorer_runtime(
    root: &std::path::Path,
) -> phoenix_core::runtime_env::PhoenixRuntimeEnvironment {
    use std::os::unix::fs::DirBuilderExt;

    let home = root.join("explorer-private-runtime");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&home)
        .unwrap();
    phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(&home)
}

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

#[derive(Default)]
struct ProjectQualificationLlm {
    allow_any_objective: bool,
    gate: Option<std::sync::Arc<QualificationGate>>,
}

struct QualificationGate {
    calls: std::sync::atomic::AtomicUsize,
    expect_no_tools: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Semaphore,
    provider_dropped: tokio::sync::Notify,
}

impl Default for QualificationGate {
    fn default() -> Self {
        Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
            expect_no_tools: std::sync::atomic::AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Semaphore::new(0),
            provider_dropped: tokio::sync::Notify::new(),
        }
    }
}

struct ProviderDropNotice(std::sync::Arc<QualificationGate>);
impl Drop for ProviderDropNotice {
    fn drop(&mut self) {
        self.0.provider_dropped.notify_one();
    }
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for ProjectQualificationLlm {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        use phoenix_core::domain::llm_types::{ContentBlock, MessageRole, Usage, UsageObservation};
        assert!(request.messages.iter().any(|message| message.role == MessageRole::User
            && message.content.iter().any(|block| matches!(block, ContentBlock::Text { text } if !text.trim().is_empty() && (self.allow_any_objective || text.contains("Project member"))))),
            "qualification provider did not receive the initial objective");
        if let Some(gate) = &self.gate {
            if gate
                .expect_no_tools
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                assert!(
                    request.tool_availability.declarations().is_empty(),
                    "private Project runtime exposed tools"
                );
            }
            gate.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _notice = ProviderDropNotice(gate.clone());
            gate.entered.notify_one();
            gate.release
                .acquire()
                .await
                .expect("qualification gate remains open")
                .forget();
        }
        Ok(phoenix_llm::LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::Text {
                text: "I've analyzed the situation and here's what I found.".into(),
            }],
            end_turn: true,
            usage: Usage {
                input_tokens: 150,
                output_tokens: 80,
                reasoning_tokens: None,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
            usage_observation: UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        })
    }

    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

#[derive(Debug, Default)]
struct PrivateBrowserLlm {
    objectives: std::sync::Mutex<Vec<String>>,
    calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for PrivateBrowserLlm {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        use phoenix_core::domain::llm_types::{ContentBlock, MessageRole};
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        assert!(
            request.tool_availability.declarations().is_empty(),
            "private Project runtime exposed tools"
        );
        {
            let mut objectives = self.objectives.lock().unwrap();
            objectives.extend(
                request
                    .messages
                    .iter()
                    .filter(|message| message.role == MessageRole::User)
                    .flat_map(|message| message.content.iter())
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.clone()),
                        _ => None,
                    }),
            );
        }
        phoenix_llm::LlmService::complete(
            &ProjectQualificationLlm {
                allow_any_objective: true,
                gate: None,
            },
            request,
        )
        .await
    }

    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

#[cfg(unix)]
const EDIT_TEXT: &str = "Edit the managed Project fixture file.";
#[cfg(unix)]
const WRONG_ORDINAL_TEXT: &str =
    "Try to edit the first checkout while authorized for the second checkout.";
#[cfg(unix)]
const EDIT_TOOL_ID: &str = "project-qualification-managed-edit";
#[cfg(unix)]
const WRONG_ORDINAL_TOOL_ID: &str = "project-qualification-wrong-ordinal-edit";

#[cfg(unix)]
#[derive(Clone, Copy)]
enum FixtureEdit {
    Managed,
    Shared,
}

#[cfg(unix)]
impl FixtureEdit {
    fn text(self) -> &'static str {
        match self {
            Self::Managed => EDIT_TEXT,
            Self::Shared => "Edit the shared Project fixture sentinel.",
        }
    }
    fn tool_id(self) -> &'static str {
        match self {
            Self::Managed => EDIT_TOOL_ID,
            Self::Shared => "project-qualification-shared-edit",
        }
    }
    fn path(self) -> &'static str {
        match self {
            Self::Managed => "0-managed/keep",
            Self::Shared => "1-shared/qualification-runtime-patch",
        }
    }
    fn before(self) -> &'static str {
        match self {
            Self::Managed => "git-content",
            Self::Shared => "shared-runtime-patch-before",
        }
    }
    fn after(self) -> &'static str {
        match self {
            Self::Managed => "git-content-edited",
            Self::Shared => "shared-runtime-patch-after",
        }
    }
    fn reply(self) -> &'static str {
        match self {
            Self::Managed => "Managed fixture edit complete.",
            Self::Shared => "Shared fixture edit complete.",
        }
    }
}

#[cfg(unix)]
const RECOVERY_POSITIVE_REPLY: &str = "The recovering manager completed the new follow-up.";

#[cfg(unix)]
#[derive(Default)]
struct RecoveryPositiveLlm {
    calls: std::sync::atomic::AtomicUsize,
    requests: std::sync::Mutex<Vec<phoenix_llm::LlmRequest>>,
}

#[cfg(unix)]
#[async_trait::async_trait]
impl phoenix_llm::LlmService for RecoveryPositiveLlm {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        use phoenix_core::domain::llm_types::{ContentBlock, Usage};

        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.clone());
        Ok(phoenix_llm::LlmResponse::non_streaming(
            vec![ContentBlock::Text {
                text: RECOVERY_POSITIVE_REPLY.into(),
            }],
            true,
            Usage {
                input_tokens: 150,
                output_tokens: 80,
                reasoning_tokens: None,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        ))
    }

    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

#[cfg(unix)]
struct ProjectEditLlm(
    std::sync::atomic::AtomicUsize,
    FixtureEdit,
    std::sync::OnceLock<(std::sync::Weak<crate::runtime::RuntimeManager>, String)>,
    Option<String>,
);

#[cfg(unix)]
fn assert_current_patch_result(
    current_turn: &[phoenix_core::domain::llm_types::LlmMessage],
    invocation_id: &str,
    expect_error: bool,
) {
    use phoenix_core::domain::llm_types::ContentBlock;
    let blocks = || current_turn.iter().flat_map(|message| &message.content);
    let patch_attempts: Vec<_> = blocks()
        .filter(|block| matches!(block, ContentBlock::ToolUse { .. }))
        .collect();
    assert!(
        matches!(patch_attempts.as_slice(), [ContentBlock::ToolUse { id, name, .. }] if id == invocation_id && name == "patch"),
        "expected one current patch attempt: {patch_attempts:?}"
    );
    let results: Vec<_> = blocks()
        .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
        .collect();
    assert_eq!(
        results.len(),
        1,
        "expected only the current patch result: {results:?}"
    );
    assert!(
        matches!(results.as_slice(), [ContentBlock::ToolResult { tool_use_id, is_error, .. }] if tool_use_id == invocation_id && *is_error == expect_error),
        "current patch result did not match invocation and expected outcome: {results:?}"
    );
}

#[cfg(unix)]
#[async_trait::async_trait]
impl phoenix_llm::LlmService for ProjectEditLlm {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        use phoenix_core::domain::llm_types::{ContentBlock, MessageRole, Usage};

        let round = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let turn_start = request.messages.iter().rposition(|message| {
            message.role == MessageRole::User && message.content.iter().any(|block| matches!(block, ContentBlock::Text { text } if !text.trim().is_empty()))
        }).expect("fixture request has no user text");
        let current_turn = &request.messages[turn_start..];
        let current_user_text = current_turn[0]
            .content
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
                _ => None,
            });
        assert!(
            matches!(current_user_text, Some(text) if text == self.1.text() || text == WRONG_ORDINAL_TEXT)
        );
        let wrong_ordinal_attempt = current_user_text == Some(WRONG_ORDINAL_TEXT);
        let invocation_id = if wrong_ordinal_attempt {
            WRONG_ORDINAL_TOOL_ID
        } else {
            self.1.tool_id()
        };
        assert!(request.messages.iter().any(|message| {
            message.content.iter().any(|block| matches!(block, ContentBlock::Text { text } if text == self.1.text() || text == WRONG_ORDINAL_TEXT))
        }));
        if let Some((manager, conversation_id)) = self.2.get() {
            let manager = manager.upgrade().expect("private runtime manager");
            assert!(
                manager
                    .probe_private_followup_tool(conversation_id, None)
                    .await
            );
            assert!(
                !manager
                    .probe_private_followup_tool(conversation_id, Some(u64::MAX))
                    .await
            );
            assert_eq!(
                request
                    .tool_availability
                    .callable_names()
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                vec!["patch"]
            );
        }
        let (content, end_turn) = match round % 2 {
            0 => (
                vec![ContentBlock::ToolUse {
                    id: invocation_id.into(),
                    name: "patch".into(),
                    input: json!({"path":if wrong_ordinal_attempt { "0-managed/keep" } else { self.3.as_deref().unwrap_or_else(|| self.1.path()) }, "patches":[{"operation":"replace", "oldText":self.1.before(), "newText":self.1.after()}]}),
                }],
                false,
            ),
            1 => {
                assert_current_patch_result(current_turn, invocation_id, wrong_ordinal_attempt);
                if wrong_ordinal_attempt {
                    (
                        vec![ContentBlock::Text {
                            text: "The wrong-ordinal edit was refused; no fallback was attempted."
                                .into(),
                        }],
                        true,
                    )
                } else {
                    (
                        vec![ContentBlock::Text {
                            text: self.1.reply().into(),
                        }],
                        true,
                    )
                }
            }
            _ => panic!("unexpected Project edit provider round"),
        };
        Ok(phoenix_llm::LlmResponse::non_streaming(
            content,
            end_turn,
            Usage {
                input_tokens: 150,
                output_tokens: 80,
                reasoning_tokens: None,
                cache_creation_tokens: 0,
                cache_read_tokens: 0,
            },
        ))
    }
    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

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

use super::private_project_member::{
    archived_request_not_accepted, member_not_accepted, MemberInput,
};

type FixtureError = (StatusCode, Json<serde_json::Value>);
fn fixture_error(status: StatusCode, message: &(impl ToString + ?Sized)) -> FixtureError {
    (status, Json(json!({"error": message.to_string()})))
}

#[cfg(unix)]
async fn finish_qualification_check(
    private: crate::runtime::PrivateQualificationRuntime,
    result: Result<(), FixtureError>,
) -> Result<crate::runtime::PrivateQualificationRuntime, FixtureError> {
    match result {
        Ok(()) => Ok(private),
        Err(error) => match private.cancel_bounded().await {
            Ok(()) => Err(error),
            Err(cleanup) => Err(fixture_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!(
                    "qualification failed: {}; cleanup failed: {cleanup}",
                    error.1 .0
                ),
            )),
        },
    }
}

use super::private_project_member::member_receipt;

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

#[cfg(target_os = "linux")]
async fn accept_member_http(
    State(state): State<AppState>,
    Path(id): Path<String>,
    axum::Extension(tasks): axum::Extension<EditTasks>,
    Json(input): Json<MemberInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), FixtureError> {
    if input.objective.is_none() {
        return Box::pin(accept_member_owned(state, id, input, None)).await;
    }
    let guard = tasks.edit_lock.clone().try_lock_owned().map_err(|_| {
        fixture_error(
            StatusCode::CONFLICT,
            "qualification operation already in progress",
        )
    })?;
    let uncertain = tasks.uncertain.clone();
    if uncertain.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err(fixture_error(
            StatusCode::CONFLICT,
            "qualification runtime quiescence is uncertain",
        ));
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _guard = guard;
        let runtime_started = std::sync::atomic::AtomicBool::new(false);
        let result = Box::pin(accept_member_owned(
            state,
            id,
            input,
            Some(&runtime_started),
        ))
        .await;
        if result.is_ok() || !runtime_started.load(std::sync::atomic::Ordering::SeqCst) {
            uncertain.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        let _ = tx.send(result);
    });
    tasks.handles.lock().unwrap().push(task);
    rx.await
        .map_err(|_| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, "member task stopped"))?
}

#[cfg(not(target_os = "linux"))]
async fn accept_member_http(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<MemberInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), FixtureError> {
    Box::pin(accept_member_owned(state, id, input, None)).await
}

#[allow(dead_code)]
async fn accept_member(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<MemberInput>,
) -> Result<(StatusCode, Json<serde_json::Value>), FixtureError> {
    Box::pin(accept_member_owned(state, id, input, None)).await
}

#[allow(clippy::too_many_lines)]
async fn accept_member_owned(
    state: AppState,
    id: String,
    input: MemberInput,
    runtime_started: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(StatusCode, Json<serde_json::Value>), FixtureError> {
    use phoenix_db::{ProductCreationAcceptOutcome, ProductCreationIntent, ProductCreationOrigin};
    #[cfg(not(target_os = "linux"))]
    let _ = runtime_started;
    if let Some(objective) = &input.objective {
        if !cfg!(target_os = "linux")
            || objective.trim().is_empty()
            || input.workspace
                != phoenix_core::domain::product_creation::ProductCreationWorkspace::UseThisCheckout
        {
            return Err(fixture_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "private direct objective is unavailable",
            ));
        }
    }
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
            .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
        let Some(project) = project else {
            return Err(
                if archived_request_not_accepted(&state.db, &id, &input.request_id).await? {
                    member_not_accepted(StatusCode::NOT_FOUND, "Project not found")
                } else {
                    fixture_error(StatusCode::NOT_FOUND, "Project not found")
                },
            );
        };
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
        objective: input
            .objective
            .clone()
            .unwrap_or_else(|| "[[scenario:plain_text]] [[ttft:0]] Project member".into()),
        model: Some("claude-sonnet-5-5".into()),
        effort: None,
        images: Vec::new(),
        llm_language: phoenix_core::llm_language::LlmLanguage::default(),
        workspace: input.workspace,
    };
    #[cfg(target_os = "linux")]
    let outcome = if input.workspace
        == phoenix_core::domain::product_creation::ProductCreationWorkspace::UseThisCheckout
    {
        state
            .db
            .accept_unowned_project_for_qualification(
                &input.request_id,
                &id,
                &intent,
                capture.as_ref(),
            )
            .await
    } else {
        state
            .db
            .accept_project_member(&input.request_id, &id, &intent, capture.as_ref())
            .await
    };
    #[cfg(not(target_os = "linux"))]
    let outcome = state
        .db
        .accept_project_member(&input.request_id, &id, &intent, capture.as_ref())
        .await;
    match outcome.map_err(|e| fixture_error(StatusCode::CONFLICT, &e))? {
        ProductCreationAcceptOutcome::Accepted(_) | ProductCreationAcceptOutcome::Replayed(_) => {
            #[cfg(target_os = "linux")]
            if input.objective.is_some() {
                Box::pin(finish_private_member(
                    &state,
                    &id,
                    &input.request_id,
                    runtime_started,
                ))
                .await?;
            }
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

#[cfg(target_os = "linux")]
async fn finish_private_member(
    state: &AppState,
    project_id: &str,
    request_id: &str,
    runtime_started: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(), FixtureError> {
    let internal = |error: String| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error);
    if let Some(started) = runtime_started {
        started.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let (conversation_id, wake) = match Box::pin(
        crate::runtime::creation_worker::start_direct_project_member(
            &state.runtime,
            project_id,
            request_id,
        ),
    )
    .await
    {
        Ok(started) => started,
        Err(error) => {
            if let Some(started) = runtime_started {
                if let Ok(Some(job)) = state.db.get_product_creation_job(request_id).await {
                    let active = match job.published_conversation_id.as_deref() {
                        Some(id) => state
                            .runtime
                            .private_project_test_handle(id)
                            .await
                            .is_some(),
                        None => false,
                    };
                    if !active {
                        started.store(false, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
            return Err(internal(error));
        }
    };
    let wake = wake.map_err(internal)?;
    if !matches!(
        wake,
        crate::runtime::SteeringWakeOutcome::Applied
            | crate::runtime::SteeringWakeOutcome::NothingToDrain
    ) {
        return Err(internal(format!(
            "private manager did not apply the objective wake: {wake:?}"
        )));
    }
    let handle = state
        .runtime
        .private_project_test_handle(&conversation_id)
        .await;
    if handle.is_none() && wake == crate::runtime::SteeringWakeOutcome::NothingToDrain {
        let messages = state
            .db
            .get_messages(&conversation_id)
            .await
            .map_err(|e| internal(e.to_string()))?;
        if messages.iter().any(|message| {
            message.message_id == request_id
                && message.message_type == phoenix_core::domain::db_schema::MessageType::User
        }) && messages.iter().any(|message| {
            message.message_type == phoenix_core::domain::db_schema::MessageType::Agent
        }) {
            return Ok(());
        }
    }
    let handle =
        handle.ok_or_else(|| internal("private manager did not retain the runtime".into()))?;
    let mut states = handle.state_rx.clone();
    phoenix_time::timer::timeout(std::time::Duration::from_secs(120), async {
        loop {
            if states.borrow_and_update().phase == crate::state_machine::ConvState::Idle {
                let messages = state
                    .db
                    .get_messages(&conversation_id)
                    .await
                    .map_err(|e| e.to_string())?;
                if messages.iter().any(|message| {
                    message.message_type == phoenix_core::domain::db_schema::MessageType::Agent
                }) {
                    return Ok::<(), String>(());
                }
            }
            states.changed().await.map_err(|e| e.to_string())?;
        }
    })
    .await
    .map_err(|_| internal("private exchange did not settle".into()))?
    .map_err(internal)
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

#[cfg(unix)]
struct FixturePhysicalEvidence {
    checkout: String,
    registration: String,
    common: String,
}

#[cfg(unix)]
fn fixture_dir_identity(path: &std::path::Path) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !metadata.is_dir() || std::fs::canonicalize(path).map_err(|e| e.to_string())? != path {
        return Err("fixture directory is redirected or not canonical".into());
    }
    Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
}

#[cfg(unix)]
struct FixtureParents {
    private_path: std::path::PathBuf,
    private: String,
    worktrees: String,
}

#[cfg(unix)]
fn verify_fixture_parents(parents: &FixtureParents) -> Result<(), String> {
    if fixture_dir_identity(&parents.private_path)? != parents.private
        || fixture_dir_identity(&parents.private_path.join("worktrees"))? != parents.worktrees
    {
        return Err("fixture parent identity changed".into());
    }
    Ok(())
}

#[cfg(unix)]
fn fixture_materialize(
    source: &std::path::Path,
    destination: &std::path::Path,
    pin: &str,
    ownership: &str,
    expected: &crate::project_root_observation::CheckoutIdentity,
    parents: &FixtureParents,
) -> Result<FixturePhysicalEvidence, String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let parent = parents.private_path.join("worktrees");
    if destination.parent() != Some(parent.as_path()) {
        return Err("destination outside fixture-private directory".into());
    }
    crate::project_root_observation::verify_checkout_identity(source, expected)?;
    verify_fixture_parents(parents)?;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(destination)
        .map_err(|e| e.to_string())?;
    let created = std::fs::metadata(destination).map_err(|e| e.to_string())?;
    let created_identity = format!("{}:{}", created.dev(), created.ino());
    crate::project_root_observation::verify_checkout_identity(source, expected)?;
    verify_fixture_parents(parents)?;
    if fixture_dir_identity(destination)? != created_identity {
        return Err("destination identity changed".into());
    }
    let output = phoenix_core::git::test_command(&[])
        .args(["worktree", "add", "--detach"])
        .arg(destination)
        .arg(pin)
        .current_dir(source)
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "worktree add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    crate::project_root_observation::verify_checkout_identity(source, expected)?;
    verify_fixture_parents(parents)?;
    let identity = crate::project_root_observation::checkout_identity(destination)?;
    if identity.checkout != created_identity || identity.common_dir != expected.common_dir {
        return Err("common repository changed".into());
    }
    let registration = phoenix_core::git::observe_linked_worktree_fingerprint(destination)
        .ok_or("linked registration missing")?;
    let git_output = |args: &[&str]| -> Result<std::process::Output, String> {
        phoenix_core::git::test_command(&[])
            .args(args)
            .current_dir(destination)
            .output()
            .map_err(|e| e.to_string())
    };
    let git_dir_output = git_output(&["rev-parse", "--absolute-git-dir"])?;
    if !git_dir_output.status.success() {
        return Err("cannot inspect Git directory".into());
    }
    let git_dir = String::from_utf8(git_dir_output.stdout).map_err(|e| e.to_string())?;
    let git_dir = std::path::PathBuf::from(git_dir.trim());
    let (_, backlink) = phoenix_core::git::read_worktree_registration_file(&git_dir.join("gitdir"))
        .map_err(|e| e.to_string())?;
    let backlink = std::str::from_utf8(&backlink)
        .map_err(|e| e.to_string())?
        .trim_end_matches(['\r', '\n']);
    if std::fs::canonicalize(backlink).map_err(|e| e.to_string())?
        != std::fs::canonicalize(destination.join(".git")).map_err(|e| e.to_string())?
    {
        return Err("registration backlink mismatch".into());
    }
    let head = git_output(&["rev-parse", "HEAD"])?;
    let detached = git_output(&["symbolic-ref", "-q", "HEAD"])?;
    if !head.status.success()
        || String::from_utf8(head.stdout)
            .map_err(|e| e.to_string())?
            .trim()
            != pin
        || detached.status.code() != Some(1)
    {
        return Err("checkout is not detached at the pin".into());
    }
    let mut marker = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(git_dir.join("phoenix-product-creation-owner"))
        .map_err(|e| e.to_string())?;
    marker
        .write_all(ownership.as_bytes())
        .map_err(|e| e.to_string())?;
    marker.sync_all().map_err(|e| e.to_string())?;
    std::fs::File::open(&git_dir)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| e.to_string())?;
    crate::project_root_observation::verify_checkout_identity(source, expected)?;
    verify_fixture_parents(parents)?;
    if crate::project_root_observation::checkout_identity(destination)? != identity
        || phoenix_core::git::observe_linked_worktree_fingerprint(destination).as_deref()
            != Some(&registration)
    {
        return Err("physical checkout identity changed".into());
    }
    Ok(FixturePhysicalEvidence {
        checkout: identity.checkout,
        registration: format!("{}:{registration}", identity.git_dir),
        common: identity.common_dir,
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

#[cfg(unix)]
#[derive(Default)]
struct CompletedQualifications(tokio::sync::Mutex<std::collections::HashSet<String>>);

#[cfg(unix)]
#[derive(Clone)]
struct QualificationParent(std::path::PathBuf);

#[cfg(unix)]
async fn publish_by_stable_id(
    State(state): State<AppState>,
    axum::Extension(completed): axum::Extension<std::sync::Arc<CompletedQualifications>>,
    axum::Extension(parent): axum::Extension<QualificationParent>,
    Path((project_id, request_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, FixtureError> {
    let mut completed = completed.0.lock().await;
    let belongs: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND project_id=?2)")
        .bind(&request_id).bind(&project_id).fetch_one(state.db.pool()).await
        .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?;
    if !belongs {
        return Err(fixture_error(
            StatusCode::NOT_FOUND,
            "accepted member not found",
        ));
    }
    let job = state
        .db
        .get_product_creation_job(&request_id)
        .await
        .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?
        .ok_or_else(|| fixture_error(StatusCode::NOT_FOUND, "accepted job not found"))?;
    if job.status == "published" {
        if !completed.contains(&request_id) {
            return Err(fixture_error(
                StatusCode::CONFLICT,
                "qualification completion not observed",
            ));
        }
        let before = job.clone();
        let now = phoenix_time::utc_now();
        let claim = state
            .db
            .claim_project_product_creation(
                &request_id,
                "retry-check",
                &uuid::Uuid::new_v4().to_string(),
                now,
                chrono::Duration::minutes(1),
            )
            .await
            .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?;
        let delivery = state
            .db
            .claim_project_delivery_for_qualification(
                &request_id,
                "retry-check",
                &uuid::Uuid::new_v4().to_string(),
                now,
                chrono::Duration::minutes(1),
            )
            .await
            .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?;
        if claim.is_some()
            || delivery.is_some()
            || state
                .db
                .get_product_creation_job(&request_id)
                .await
                .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error))?
                != Some(before)
        {
            return Err(fixture_error(
                StatusCode::CONFLICT,
                "published job accepted retry claim",
            ));
        }
        let runtime_id = job
            .published_conversation_id
            .ok_or_else(|| fixture_error(StatusCode::CONFLICT, "published runtime missing"))?;
        let mut receipt = member_receipt(&state, &request_id).await?;
        if receipt["status"] != "published" {
            return Err(fixture_error(
                StatusCode::CONFLICT,
                "published binding missing",
            ));
        }
        receipt["runtimeId"] = json!(runtime_id);
        return Ok(Json(receipt));
    }
    if job.status != "accepted" {
        return Err(fixture_error(
            StatusCode::CONFLICT,
            "member is not accepted",
        ));
    }
    let result = if job.intent.workspace
        == phoenix_core::domain::product_creation::ProductCreationWorkspace::UseThisCheckout
    {
        publish_exchange_member_with_parents(
            state,
            project_id,
            request_id.clone(),
            Some((&parent.0, &parent.0)),
        )
        .await?
    } else {
        let path = Path((project_id, request_id.clone()));
        Box::pin(publish_exchange_member(State(state), path)).await?
    };
    completed.insert(request_id);
    Ok(result)
}

#[cfg(unix)]
type CapturedRoots = Vec<(
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
)>;

#[cfg(unix)]
async fn assert_unclaimed_cut(db: &phoenix_db::Database, request_id: &str) {
    let job = db
        .get_product_creation_job(request_id)
        .await
        .unwrap()
        .expect("durable accepted B");
    assert_eq!(job.status, "accepted");
    assert_eq!(
        (
            job.attempt_count,
            job.delivery_attempt_count,
            job.claim_generation
        ),
        (1, 1, 0)
    );
    assert!(job.claim_worker_id.is_none());
    assert!(job.published_product_id.is_none());
    let roots: Vec<(i64, String)> = sqlx::query_as("SELECT ordinal, kind FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
        .bind(request_id).fetch_all(db.pool()).await.unwrap();
    assert_eq!(
        roots,
        vec![(0, "git_checkout".into()), (1, "directory".into())]
    );
    let starts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product_creation_project_root_starts WHERE request_id=?1",
    )
    .bind(request_id)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(starts, 0);
    let reservations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product_creation_resource_reservations WHERE request_id=?1",
    )
    .bind(request_id)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(reservations, 0);
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
async fn publish_exchange_member(
    State(state): State<AppState>,
    Path((project_id, request_id)): Path<(String, String)>,
) -> Result<Json<serde_json::Value>, FixtureError> {
    publish_exchange_member_with_parents(state, project_id, request_id, None).await
}

#[cfg(unix)]
async fn publish_exchange_member_with_parents(
    state: AppState,
    project_id: String,
    request_id: String,
    external: Option<(&std::path::Path, &std::path::Path)>,
) -> Result<Json<serde_json::Value>, FixtureError> {
    publish_exchange_member_claimed(state, project_id, request_id, external, None).await
}

#[cfg(unix)]
async fn publish_exchange_member_claimed(
    state: AppState,
    project_id: String,
    request_id: String,
    external: Option<(&std::path::Path, &std::path::Path)>,
    prepared: Option<phoenix_db::ClaimedProductCreationJob>,
) -> Result<Json<serde_json::Value>, FixtureError> {
    let claimed =
        prepare_exchange_member_claimed(&state, &project_id, &request_id, external, prepared)
            .await
            .map_err(|e| fixture_error(StatusCode::CONFLICT, &e))?;
    finish_exchange_member_claimed(state, request_id, claimed).await
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
async fn finish_exchange_member_claimed(
    state: AppState,
    request_id: String,
    claimed: phoenix_db::ClaimedProductCreationJob,
) -> Result<Json<serde_json::Value>, FixtureError> {
    let direct = phoenix_db::list_write::query("UPDATE product_creation_jobs SET status = 'published', claim_worker_id = NULL, claim_token = NULL, claim_lease_until_unix_micros = NULL, delivery_retry_at_unix_micros = NULL, provisioning_stage = 'finalize_publication', stage_updated_at_unix_micros = ?1 WHERE request_id = ?2")
        .bind(phoenix_time::utc_now().timestamp_micros()).bind(&request_id).execute(state.db.pool()).await;
    let expected = "project publication requires accepted delivery and live claim";
    if !matches!(&direct, Err(error) if error.to_string().contains(expected)) {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("publication without a receipt returned unexpected result: {direct:?}"),
        ));
    }
    let unchanged: (String, i64) = sqlx::query_as(
        "SELECT j.status, c.archived FROM product_creation_jobs j JOIN conversations c ON c.id = j.published_conversation_id WHERE j.request_id = ?1",
    )
    .bind(&request_id)
    .fetch_one(state.db.pool())
    .await
    .map_err(|error| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()))?;
    if unchanged != ("delivery_pending".to_owned(), 1) {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "rejected publication changed job or member",
        ));
    }
    let gate = std::sync::Arc::new(QualificationGate::default());
    let isolated = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        state.db.clone(),
        std::sync::Arc::new(ProjectQualificationLlm {
            allow_any_objective: false,
            gate: Some(gate.clone()),
        }),
    );
    let staged_id = claimed
        .job
        .published_conversation_id
        .as_deref()
        .ok_or_else(|| fixture_error(StatusCode::CONFLICT, "missing staged member"))?;
    if isolated.runtime.get_or_create(staged_id).await.is_ok() {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "staged member unexpectedly executable",
        ));
    }
    let finalized = crate::runtime::creation_worker::stage_project_qualification_objective(
        &isolated.runtime,
        &claimed,
    )
    .await
    .map_err(|e| fixture_error(StatusCode::CONFLICT, &e))?;
    let mut lifecycle = state
        .db
        .pool()
        .begin()
        .await
        .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let archived =
        phoenix_db::list_write::query("UPDATE conversations SET archived = 1 WHERE id = ?1")
            .bind(staged_id)
            .execute(&mut *lifecycle)
            .await
            .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    if archived.rows_affected() != 1 {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "published member could not be archived",
        ));
    }
    phoenix_db::list_write::query(
        "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
    )
    .bind(
        claimed
            .job
            .published_product_id
            .as_ref()
            .map(phoenix_core::domain::close::ProductConversationId::as_str),
    )
    .execute(&mut *lifecycle)
    .await
    .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    if phoenix_db::list_write::query("UPDATE conversations SET archived = 0 WHERE id = ?1")
        .bind(staged_id)
        .execute(&mut *lifecycle)
        .await
        .is_ok()
    {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "History member was directly unarchived",
        ));
    }
    lifecycle
        .rollback()
        .await
        .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
    let (outcome, private_runtime) = Box::pin(
        isolated
            .runtime
            .wake_published_project_qualification(finalized),
    )
    .await
    .map_err(|e| fixture_error(StatusCode::CONFLICT, &e))?;
    let check = async {
        if !matches!(
            outcome,
            crate::runtime::SteeringWakeOutcome::Applied
                | crate::runtime::SteeringWakeOutcome::NothingToDrain
        ) {
            return Err(fixture_error(
                StatusCode::CONFLICT,
                &format!("qualification wake failed: {outcome:?}"),
            ));
        }
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), gate.entered.notified())
            .await
            .map_err(|_| {
                fixture_error(
                    StatusCode::GATEWAY_TIMEOUT,
                    "qualification provider was not invoked",
                )
            })?;
        let ordinary_denial = isolated
            .runtime
            .get_or_create(staged_id)
            .await
            .err()
            .unwrap_or_default();
        let ordinary_handle = isolated.runtime.try_get_handle(staged_id).await;
        let ordinary_dispatch = isolated
            .runtime
            .send_event(staged_id, crate::state_machine::Event::SteeringQueueChanged)
            .await;
        if !ordinary_denial.contains("Project workspace requires private admission") {
            return Err(fixture_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("unexpected ordinary admission result: {ordinary_denial}"),
            ));
        }
        if ordinary_handle.is_some() {
            return Err(fixture_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "ordinary lookup exposed private qualification runtime",
            ));
        }
        if ordinary_dispatch.is_ok() {
            return Err(fixture_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "ordinary dispatch reached private qualification runtime",
            ));
        }
        gate.release.add_permits(1);
        let mut states = private_runtime.handle.state_rx.clone();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
            loop {
                let idle =
                    states.borrow_and_update().phase == crate::state_machine::ConvState::Idle;
                if idle {
                    let messages = state
                        .db
                        .get_messages(staged_id)
                        .await
                        .map_err(|e| e.to_string())?;
                    if let Some(objective) = messages.iter().find(|m| {
                        m.message_id == request_id
                            && m.message_type == phoenix_core::domain::db_schema::MessageType::User
                    }) {
                        if messages.iter().any(|m| {
                            m.sequence_id > objective.sequence_id
                                && m.message_type
                                    == phoenix_core::domain::db_schema::MessageType::Agent
                        }) {
                            return Ok::<(), String>(());
                        }
                    }
                }
                states
                    .changed()
                    .await
                    .map_err(|_| "qualification runtime stopped before settlement".to_string())?;
            }
        })
        .await
        .map_err(|_| {
            fixture_error(
                StatusCode::GATEWAY_TIMEOUT,
                "qualification exchange did not settle",
            )
        })?
        .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?;
        if isolated.runtime.get_or_create(staged_id).await.is_ok()
            || isolated.runtime.try_get_handle(staged_id).await.is_some()
        {
            return Err(fixture_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "qualification runtime escaped ordinary access",
            ));
        }
        Ok(())
    }
    .await;
    let private_runtime = finish_qualification_check(private_runtime, check).await?;
    private_runtime.retire().await.map_err(|e| {
        let status = if e == "qualification runtime did not retire" {
            StatusCode::GATEWAY_TIMEOUT
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        fixture_error(status, &e)
    })?;
    let job = state
        .db
        .get_product_creation_job(&request_id)
        .await
        .map_err(|e| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &e))?
        .ok_or_else(|| fixture_error(StatusCode::NOT_FOUND, "Member not found"))?;
    let runtime_id = job
        .published_conversation_id
        .ok_or_else(|| fixture_error(StatusCode::CONFLICT, "member was not published"))?;
    let mut receipt = member_receipt(&state, &request_id).await?;
    if receipt["status"] != "published" {
        return Err(fixture_error(
            StatusCode::CONFLICT,
            "member binding was not finalized",
        ));
    }
    receipt["runtimeId"] = json!(runtime_id);
    Ok(Json(receipt))
}

#[cfg(unix)]
struct RestoreQualificationLink {
    link: std::path::PathBuf,
    saved: std::path::PathBuf,
}

#[cfg(unix)]
impl RestoreQualificationLink {
    fn restore(self) -> std::io::Result<()> {
        std::fs::remove_file(&self.link)?;
        std::fs::rename(&self.saved, &self.link)
    }
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
async fn edit_published_member(
    State(state): State<AppState>,
    Path((project_id, request_id)): Path<(String, String)>,
    axum::Extension(tasks): axum::Extension<EditTasks>,
) -> Result<Json<serde_json::Value>, FixtureError> {
    run_fixture_edit(state, project_id, request_id, tasks, FixtureEdit::Managed).await
}

#[cfg(target_os = "linux")]
async fn edit_shared_published_member(
    State(state): State<AppState>,
    Path((project_id, request_id)): Path<(String, String)>,
    axum::Extension(tasks): axum::Extension<EditTasks>,
) -> Result<Json<serde_json::Value>, FixtureError> {
    run_fixture_edit(state, project_id, request_id, tasks, FixtureEdit::Shared).await
}

#[cfg(unix)]
async fn run_fixture_edit(
    state: AppState,
    project_id: String,
    request_id: String,
    tasks: EditTasks,
    edit: FixtureEdit,
) -> Result<Json<serde_json::Value>, FixtureError> {
    let edit_guard = tasks.edit_lock.clone().try_lock_owned().map_err(|_| {
        fixture_error(
            StatusCode::CONFLICT,
            "qualification edit already in progress",
        )
    })?;
    let uncertain = tasks.uncertain.clone();
    if uncertain.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return Err(fixture_error(
            StatusCode::CONFLICT,
            "qualification runtime quiescence is uncertain",
        ));
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let phase_marker = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
    let worker_stage = phase_marker.clone();
    let task = tokio::spawn(async move {
        let _edit_guard = edit_guard;
        let result =
            edit_published_member_owned(state, project_id, request_id, worker_stage, edit).await;
        if result.is_ok() {
            uncertain.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        let _ = tx.send(result);
    });
    tasks.handles.lock().unwrap().push(task);
    let result = rx
        .await
        .map_err(|_| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, "edit task stopped"))?;
    result.map_err(|(status, detail)| {
        let reason = match phase_marker.load(std::sync::atomic::Ordering::SeqCst) {
            0 => "member lookup",
            1 => "initial selection and snapshot",
            2 => "queue and mapping swap",
            3 => "mapping refusal wake",
            4 => "mapping refusal cleanup failure",
            5 => "mapping refusal unexpected admission",
            6 => "mapping refusal unexpected error",
            7 => "mapping restoration and state verification",
            8 => "edit selection and wake",
            9 => "edit settlement or retirement",
            10 => "persisted edit history verification",
            11 => "edit history append count",
            12 => "edit history user identity",
            13 => "edit history tool invocation",
            14 => "edit history tool result shape",
            15 => "edit history tool result error",
            16 => "edit history final agent",
            _ => "unknown stage",
        };
        fixture_error(
            status,
            &format!("qualification failed at {reason}: {}", detail.0),
        )
    })
}

#[cfg(unix)]
#[derive(Clone, Default)]
pub(super) struct EditTasks {
    pub(super) handles: std::sync::Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    pub(super) uncertain: std::sync::Arc<std::sync::atomic::AtomicBool>,
    drain_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) edit_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    pub(super) submit_gate: std::sync::Arc<std::sync::Mutex<Option<SubmitGate>>>,
}

#[cfg(unix)]
#[derive(Clone)]
pub(super) struct SubmitGate {
    pub(super) entered: std::sync::Arc<tokio::sync::Notify>,
    pub(super) release: std::sync::Arc<tokio::sync::Notify>,
}

#[cfg(unix)]
impl EditTasks {
    async fn join(&self) -> Result<(), &'static str> {
        let tasks = std::mem::take(&mut *self.handles.lock().unwrap());
        let mut failed = false;
        for task in tasks {
            failed |= task.await.is_err();
        }
        if failed
            || self.uncertain.load(std::sync::atomic::Ordering::SeqCst)
            || self.drain_failed.load(std::sync::atomic::Ordering::SeqCst)
        {
            Err("edit task failed or panicked; runtime quiescence uncertain")
        } else {
            Ok(())
        }
    }
}

#[cfg(unix)]
async fn finish_edit_fixture(
    mut server: tokio::task::JoinHandle<()>,
    tasks: &EditTasks,
    limit: std::time::Duration,
) -> Result<(), String> {
    let server_result = match phoenix_time::timer::timeout(limit, &mut server).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("fixture server failed: {error}")),
        Err(_) => {
            server.abort();
            Err("fixture server shutdown timed out".to_string())
        }
    };
    let tasks_result = if let Ok(result) = phoenix_time::timer::timeout(limit, tasks.join()).await {
        result.map_err(str::to_string)
    } else {
        tasks
            .drain_failed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Err("fixture edit task drain timed out".to_string())
    };
    match (server_result, tasks_result) {
        (Ok(()), Ok(())) => Ok(()),
        (server, tasks) => Err(format!("server: {server:?}; edits: {tasks:?}")),
    }
}

#[cfg(unix)]
struct QualificationTemp {
    dir: Option<tempfile::TempDir>,
    safe_to_remove: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(unix)]
impl QualificationTemp {
    fn path(&self) -> &std::path::Path {
        self.dir.as_ref().unwrap().path()
    }
}

#[cfg(unix)]
impl Drop for QualificationTemp {
    fn drop(&mut self) {
        if !self
            .safe_to_remove
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            if let Some(dir) = self.dir.take() {
                let path = dir.keep();
                eprintln!(
                    "qualification workspace preserved at {}: runtime quiescence uncertain",
                    path.display()
                );
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn qualification_cleanup_bounds_failure_and_preserves_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let fixture = QualificationTemp {
        dir: Some(dir),
        safe_to_remove: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let tasks = EditTasks::default();
    tasks
        .handles
        .lock()
        .unwrap()
        .push(tokio::spawn(std::future::pending()));
    let server = tokio::spawn(async {});
    let error = finish_edit_fixture(server, &tasks, std::time::Duration::from_millis(20))
        .await
        .expect_err("stalled edit must fail cleanup");
    assert!(error.contains("edit task drain timed out"));
    assert!(
        tasks.join().await.is_err(),
        "a timed-out drain cannot prove quiescence"
    );
    drop(fixture);
    assert!(path.exists());
    std::fs::remove_dir_all(path).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn qualification_cleanup_reports_server_and_task_failures() {
    let tasks = EditTasks::default();
    tasks
        .handles
        .lock()
        .unwrap()
        .push(tokio::spawn(async { panic!("edit failure") }));
    let server = tokio::spawn(async { panic!("server failure") });
    let error = finish_edit_fixture(server, &tasks, std::time::Duration::from_secs(1))
        .await
        .expect_err("both failures must be reported");
    assert!(error.contains("fixture server failed"));
    assert!(error.contains("edit task failed or panicked"));
}

#[cfg(unix)]
#[tokio::test]
async fn qualification_edit_rejects_contention_and_latches_failure() {
    let db = phoenix_db::Database::open_in_memory().await.unwrap();
    let state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db,
        std::sync::Arc::new(ProjectQualificationLlm::default()),
    );
    let tasks = EditTasks::default();
    let guard = tasks.edit_lock.lock().await;
    let result = run_fixture_edit(
        state.clone(),
        "missing-project".into(),
        "missing-request".into(),
        tasks.clone(),
        FixtureEdit::Managed,
    )
    .await;
    let (status, detail) = result.expect_err("concurrent edit must be refused");
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(detail.0["error"], "qualification edit already in progress");
    assert!(!tasks.uncertain.load(std::sync::atomic::Ordering::SeqCst));
    assert!(tasks.handles.lock().unwrap().is_empty());
    drop(guard);

    let result = run_fixture_edit(
        state.clone(),
        "missing-project".into(),
        "missing-request".into(),
        tasks.clone(),
        FixtureEdit::Managed,
    )
    .await;
    let (status, detail) = result.expect_err("missing member must fail");
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(detail.0["error"]
        .as_str()
        .unwrap()
        .contains("qualification failed at member lookup"));
    assert!(tasks.uncertain.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(tasks.handles.lock().unwrap().len(), 1);
    assert!(tasks.join().await.is_err());
    let result = run_fixture_edit(
        state,
        "missing-project".into(),
        "missing-request".into(),
        tasks.clone(),
        FixtureEdit::Managed,
    )
    .await;
    let (status, detail) = result.expect_err("uncertain fixture must refuse another edit");
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        detail.0["error"],
        "qualification runtime quiescence is uncertain"
    );
    assert!(tasks.handles.lock().unwrap().is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn private_member_rejection_does_not_latch_quiescence() {
    let db = phoenix_db::Database::open_in_memory().await.unwrap();
    let state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db,
        std::sync::Arc::new(ProjectQualificationLlm::default()),
    );
    let tasks = EditTasks::default();
    for _ in 0..2 {
        let result = accept_member_http(
            State(state.clone()),
            Path("missing-project".to_owned()),
            axum::Extension(tasks.clone()),
            Json(MemberInput {
                request_id: "invalid-id".to_owned(),
                workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::UseThisCheckout,
                objective: Some("First objective".to_owned()),
            }),
        )
        .await;
        assert_eq!(
            result.expect_err("invalid id must be rejected").0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(!tasks.uncertain.load(std::sync::atomic::Ordering::SeqCst));
    }
    tasks
        .join()
        .await
        .expect("pre-admission rejection is quiescent");
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
async fn edit_published_member_owned(
    state: AppState,
    project_id: String,
    request_id: String,
    phase_marker: std::sync::Arc<std::sync::atomic::AtomicU8>,
    edit: FixtureEdit,
) -> Result<Json<serde_json::Value>, FixtureError> {
    use phoenix_core::domain::db_schema::{InputOrigin, MessageContent, MessageType};
    use phoenix_core::domain::llm_types::ContentBlock;
    let internal = |e: &dyn std::fmt::Display| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, e);
    let belongs: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND project_id=?2)")
        .bind(&request_id).bind(&project_id).fetch_one(state.db.pool()).await.map_err(|e| internal(&e))?;
    if !belongs {
        return Err(fixture_error(StatusCode::NOT_FOUND, "member not found"));
    }
    let job = state
        .db
        .get_product_creation_job(&request_id)
        .await
        .map_err(|e| internal(&e))?
        .ok_or_else(|| fixture_error(StatusCode::NOT_FOUND, "member not found"))?;
    let runtime_id = job
        .published_conversation_id
        .ok_or_else(|| fixture_error(StatusCode::CONFLICT, "member not published"))?;
    phase_marker.store(1, std::sync::atomic::Ordering::SeqCst);
    let provider = std::sync::Arc::new(ProjectEditLlm(
        std::sync::atomic::AtomicUsize::new(0),
        edit,
        std::sync::OnceLock::new(),
        None,
    ));
    let isolated = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        state.db.clone(),
        provider.clone(),
    );
    let selected = crate::runtime::creation_worker::select_published_project_qualification(
        &isolated.runtime,
        &request_id,
    )
    .await
    .map_err(|e| fixture_error(StatusCode::CONFLICT, &e))?;
    let before = state
        .db
        .get_messages(&runtime_id)
        .await
        .map_err(|e| internal(&e))?;
    let cwd = state
        .db
        .get_conversation(&runtime_id)
        .await
        .map_err(|e| internal(&e))?
        .cwd;
    let cwd = std::path::Path::new(&cwd);
    let (link_name, other_name) = match edit {
        FixtureEdit::Managed => ("0-managed", "1-shared"),
        FixtureEdit::Shared => ("1-shared", "0-managed"),
    };
    let link = cwd.join(link_name);
    let saved = cwd.join(format!("{link_name}-qualification-saved"));
    let shared_before = std::fs::read(cwd.join("1-shared/keep")).map_err(|e| internal(&e))?;
    let managed_before = std::fs::read(cwd.join("0-managed/keep")).map_err(|e| internal(&e))?;
    let target_before = std::fs::read(cwd.join(edit.path())).map_err(|e| internal(&e))?;
    let original_link = std::fs::read_link(&link).map_err(|e| internal(&e))?;
    phase_marker.store(2, std::sync::atomic::Ordering::SeqCst);
    let message_id = uuid::Uuid::new_v4().to_string();
    let entry = crate::state_machine::event::SteerEntry {
        origin: InputOrigin::UserApi,
        text: edit.text().into(),
        llm_text: None,
        images: Vec::new(),
        files: Vec::new(),
        message_id: message_id.clone(),
        user_agent: None,
        skill_invocation: None,
    };
    let ordinary_append = state
        .db
        .append_steering_entry(
            &runtime_id,
            &entry,
            &format!("qualification-edit:{message_id}"),
        )
        .await;
    if !matches!(
        ordinary_append,
        Err(phoenix_db::DbError::ProductCreationClaimLost)
    ) {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "ordinary Project steering was not refused",
        ));
    }
    // Synthetic preaccepted input, inserted without replacing concurrent work.
    let mut tx = state
        .db
        .pool()
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| internal(&e))?;
    let inserted = sqlx::query(
        "INSERT INTO steering_messages (message_id, conversation_id, ordinal, text, origin_kind)
         SELECT ?1, ?2, 0, ?3, 'user_api'
         WHERE NOT EXISTS (SELECT 1 FROM steering_messages WHERE conversation_id = ?2)",
    )
    .bind(&message_id)
    .bind(&runtime_id)
    .bind(&entry.text)
    .execute(&mut *tx)
    .await
    .map_err(|e| internal(&e))?;
    if inserted.rows_affected() != 1 {
        return Err(fixture_error(
            StatusCode::CONFLICT,
            "qualification requires an empty steering queue",
        ));
    }
    sqlx::query(
        "INSERT INTO steering_acceptance_receipts (conversation_id, message_id, request_fingerprint)
         VALUES (?1, ?2, NULL)",
    )
    .bind(&runtime_id)
    .bind(&message_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| internal(&e))?;
    tx.commit().await.map_err(|e| internal(&e))?;
    let before_refusal =
        exchange_member_runtime_state(State(isolated.clone()), Path(runtime_id.clone()))
            .await?
            .0;
    if isolated.runtime.try_get_handle(&runtime_id).await.is_some() {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected runtime before refusal",
        ));
    }
    let queue_before_refusal = serde_json::to_value(
        state
            .db
            .get_steering_queue(&runtime_id)
            .await
            .map_err(|e| internal(&e))?,
    )
    .map_err(|e| internal(&e))?;
    std::fs::rename(&link, &saved).map_err(|e| internal(&e))?;
    let restore = RestoreQualificationLink {
        link: link.clone(),
        saved: saved.clone(),
    };
    if let Err(error) = std::os::unix::fs::symlink(other_name, &link) {
        std::fs::rename(&saved, &link).map_err(|e| internal(&e))?;
        return Err(internal(&error));
    }
    phase_marker.store(3, std::sync::atomic::Ordering::SeqCst);
    let refused = Box::pin(
        isolated
            .runtime
            .wake_published_project_qualification(selected),
    )
    .await;
    match refused {
        Err(error) if error.contains("cleanup failed:") => {
            phase_marker.store(4, std::sync::atomic::Ordering::SeqCst);
            return Err(fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error));
        }
        Err(error)
            if error.contains("workspace mapping changed")
                || error == "Serialization error: shared link changed" => {}
        Ok((_, private)) => {
            phase_marker.store(5, std::sync::atomic::Ordering::SeqCst);
            if let Err(error) = private.cancel_bounded().await {
                return Err(fixture_error(StatusCode::INTERNAL_SERVER_ERROR, &error));
            }
            restore.restore().map_err(|e| internal(&e))?;
            return Err(fixture_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "replaced root admitted",
            ));
        }
        Err(error) => {
            phase_marker.store(6, std::sync::atomic::Ordering::SeqCst);
            restore.restore().map_err(|e| internal(&e))?;
            return Err(fixture_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("unexpected identity rejection: {error}"),
            ));
        }
    }
    phase_marker.store(7, std::sync::atomic::Ordering::SeqCst);
    restore.restore().map_err(|e| internal(&e))?;
    if exchange_member_runtime_state(State(isolated.clone()), Path(runtime_id.clone()))
        .await?
        .0
        != before_refusal
        || isolated.runtime.try_get_handle(&runtime_id).await.is_some()
        || serde_json::to_value(
            state
                .db
                .get_steering_queue(&runtime_id)
                .await
                .map_err(|e| internal(&e))?,
        )
        .map_err(|e| internal(&e))?
            != queue_before_refusal
        || provider.0.load(std::sync::atomic::Ordering::SeqCst) != 0
        || serde_json::to_value(
            state
                .db
                .get_messages(&runtime_id)
                .await
                .map_err(|e| internal(&e))?,
        )
        .map_err(|e| internal(&e))?
            != serde_json::to_value(&before).map_err(|e| internal(&e))?
        || std::fs::read(cwd.join("1-shared/keep")).map_err(|e| internal(&e))? != shared_before
        || std::fs::read(cwd.join("0-managed/keep")).map_err(|e| internal(&e))? != managed_before
        || std::fs::read(cwd.join(edit.path())).map_err(|e| internal(&e))? != target_before
        || std::fs::read_link(&link).map_err(|e| internal(&e))? != original_link
        || state
            .db
            .get_steering_queue(&runtime_id)
            .await
            .map_err(|e| internal(&e))?
            .iter()
            .map(|entry| &entry.message_id)
            .collect::<Vec<_>>()
            != vec![&message_id]
    {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "rejected identity changed state",
        ));
    }
    phase_marker.store(8, std::sync::atomic::Ordering::SeqCst);
    if state
        .db
        .get_conversation(&runtime_id)
        .await
        .map_err(|e| internal(&e))?
        .state
        != crate::state_machine::ConvState::Idle
    {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "edit wake was not idle",
        ));
    }
    let selected = crate::runtime::creation_worker::select_published_project_qualification(
        &isolated.runtime,
        &request_id,
    )
    .await
    .map_err(|e| fixture_error(StatusCode::CONFLICT, &e))?;
    let (outcome, private) = Box::pin(
        isolated
            .runtime
            .wake_published_project_qualification(selected),
    )
    .await
    .map_err(|e| fixture_error(StatusCode::CONFLICT, &e))?;
    phase_marker.store(9, std::sync::atomic::Ordering::SeqCst);
    let check = async {
        if !matches!(
            outcome,
            crate::runtime::SteeringWakeOutcome::Applied
                | crate::runtime::SteeringWakeOutcome::NothingToDrain
        ) {
            return Err(fixture_error(
                StatusCode::CONFLICT,
                &format!("edit wake failed: {outcome:?}"),
            ));
        }
        let mut states = private.handle.state_rx.clone();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
            loop {
                let idle =
                    states.borrow_and_update().phase == crate::state_machine::ConvState::Idle;
                if idle {
                    let messages = state
                        .db
                        .get_messages(&runtime_id)
                        .await
                        .map_err(|e| e.to_string())?;
                    if messages.len() >= before.len() + 4 {
                        return Ok::<(), String>(());
                    }
                }
                states
                    .changed()
                    .await
                    .map_err(|_| "edit runtime stopped before settlement".to_string())?;
            }
        })
        .await
        .map_err(|_| fixture_error(StatusCode::GATEWAY_TIMEOUT, "edit did not settle"))?
        .map_err(|e| internal(&e))?;
        if isolated.runtime.get_or_create(&runtime_id).await.is_ok()
            || isolated.runtime.try_get_handle(&runtime_id).await.is_some()
        {
            return Err(fixture_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "private edit escaped ordinary admission",
            ));
        }
        Ok(())
    }
    .await;
    let private = finish_qualification_check(private, check).await?;
    private.retire().await.map_err(|e| internal(&e))?;
    phase_marker.store(10, std::sync::atomic::Ordering::SeqCst);
    let messages = state
        .db
        .get_messages(&runtime_id)
        .await
        .map_err(|e| internal(&e))?;
    let appended = messages
        .get(before.len()..)
        .ok_or_else(|| fixture_error(StatusCode::INTERNAL_SERVER_ERROR, "missing edit history"))?;
    phase_marker.store(11, std::sync::atomic::Ordering::SeqCst);
    if appended.len() != 4 {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected history count",
        ));
    }
    phase_marker.store(12, std::sync::atomic::Ordering::SeqCst);
    if appended[0].message_id != message_id || appended[0].message_type != MessageType::User {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected user",
        ));
    }
    phase_marker.store(13, std::sync::atomic::Ordering::SeqCst);
    if !matches!(&appended[1].content, MessageContent::Agent(blocks) if blocks.iter().any(|b| matches!(b, ContentBlock::ToolUse { id, name, input } if id == edit.tool_id() && name == "patch" && input["path"] == edit.path())))
    {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected invocation",
        ));
    }
    phase_marker.store(14, std::sync::atomic::Ordering::SeqCst);
    let MessageContent::Tool(result) = &appended[2].content else {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected result",
        ));
    };
    if result.tool_use_id != edit.tool_id() {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected result identity",
        ));
    }
    phase_marker.store(15, std::sync::atomic::Ordering::SeqCst);
    if result.is_error {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "tool failed",
        ));
    }
    phase_marker.store(16, std::sync::atomic::Ordering::SeqCst);
    if appended[3].message_type != MessageType::Agent {
        return Err(fixture_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unexpected final agent",
        ));
    }
    Ok(Json(
        json!({"runtimeId":runtime_id,"messageId":message_id,"toolUseId":edit.tool_id(),
        "toolMessageId":appended[2].message_id,"assistantMessageId":appended[3].message_id}),
    ))
}

#[allow(clippy::too_many_lines)]
async fn exchange_member_runtime_state(
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    type MessageObservation = (
        String,
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
    );
    type TurnObservation = (
        i64,
        i64,
        String,
        String,
        i64,
        Option<String>,
        Option<String>,
        String,
        i64,
    );
    let failure = |error: String| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": error})),
        )
    };
    let messages: Vec<MessageObservation> = sqlx::query_as(
        "SELECT message_id, sequence_id, message_type, content, display_data, usage_data, origin_kind FROM messages WHERE conversation_id=?1 ORDER BY sequence_id, message_id",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(|error| failure(error.to_string()))?;
    let turns: Vec<TurnObservation> = sqlx::query_as(
            "SELECT d.turn_id, d.workflow_id, d.client_turn_key, d.disposition, d.generation, d.terminal_kind, d.canonical_message_id, w.status, (SELECT COUNT(*) FROM workflow_transitions t WHERE t.workflow_id=d.workflow_id) FROM durable_turns d JOIN workflows w ON w.workflow_id=d.workflow_id WHERE d.conversation_id=?1 ORDER BY d.turn_id",
        )
        .bind(&conversation_id)
        .fetch_all(state.db.pool())
        .await
        .map_err(|error| failure(error.to_string()))?;
    let effects: Vec<(i64, i64, String, String, String)> = sqlx::query_as(
        "SELECT e.workflow_id, e.effect_id, e.family, e.kind, e.status FROM workflow_effects e JOIN durable_turns d ON d.workflow_id=e.workflow_id WHERE d.conversation_id=?1 ORDER BY e.workflow_id, e.effect_id",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(|error| failure(error.to_string()))?;
    let steering: Vec<(String, i64)> = sqlx::query_as(
        "SELECT message_id, ordinal FROM steering_messages WHERE conversation_id=?1 ORDER BY ordinal",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(|error| failure(error.to_string()))?;
    let receipts: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT message_id, request_fingerprint FROM steering_acceptance_receipts WHERE conversation_id=?1 ORDER BY message_id",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(|error| failure(error.to_string()))?;
    let steering_executions: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT conversation_id, message_id, source_kind FROM steering_execution_occurrences WHERE conversation_id=?1 ORDER BY message_id",
    )
    .bind(&conversation_id)
    .fetch_all(state.db.pool())
    .await
    .map_err(|error| failure(error.to_string()))?;
    let active_runtime_handle = state
        .runtime
        .try_get_handle(&conversation_id)
        .await
        .is_some();
    #[cfg(unix)]
    let private_handle = state
        .runtime
        .private_project_test_handle(&conversation_id)
        .await;
    #[cfg(unix)]
    let private_manager_idle = private_handle.as_ref().is_some_and(|handle| {
        handle.state_rx.borrow().phase == crate::state_machine::ConvState::Idle
    });
    #[cfg(unix)]
    let private_manager_handle = private_handle.is_some();
    #[cfg(not(unix))]
    let private_manager_handle = false;
    #[cfg(not(unix))]
    let private_manager_idle = false;
    Ok(Json(json!({
        "messages": messages,
        "durableTurns": turns,
        "workflowEffects": effects,
        "steeringQueue": steering,
        "steeringReceipts": receipts,
        "steeringExecutions": steering_executions,
        "activeRuntimeHandle": active_runtime_handle,
        "privateManagerHandle": private_manager_handle,
        "privateManagerIdle": private_manager_idle,
    })))
}

#[cfg(unix)]
async fn prepare_exchange_member_with_parents(
    state: &AppState,
    project_id: &str,
    request_id: &str,
    external: Option<(&std::path::Path, &std::path::Path)>,
) -> Result<phoenix_db::ClaimedProductCreationJob, String> {
    prepare_exchange_member_claimed(state, project_id, request_id, external, None).await
}

#[cfg(unix)]
#[allow(clippy::too_many_lines)]
async fn prepare_exchange_member_claimed(
    state: &AppState,
    project_id: &str,
    request_id: &str,
    external: Option<(&std::path::Path, &std::path::Path)>,
    prepared: Option<phoenix_db::ClaimedProductCreationJob>,
) -> Result<phoenix_db::ClaimedProductCreationJob, String> {
    use phoenix_core::domain::llm_types::ServiceTier;
    use phoenix_core::domain::product_creation::ProductCreationProvisioningStage as Stage;
    use phoenix_core::work_scope::{AuthorityKind, EnvironmentContext, RuntimeRole, WorkScopeId};
    use phoenix_db::{ConvMode, ConvState, Conversation, ProductCreationPublishInput};
    use std::os::unix::fs::DirBuilderExt;

    let db = &state.db;
    let belongs: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND project_id=?2)")
        .bind(request_id).bind(project_id).fetch_one(db.pool()).await.map_err(|e| e.to_string())?;
    if !belongs {
        return Err("request does not belong to Project".into());
    }
    let token = uuid::Uuid::new_v4().to_string();
    let was_prepared = prepared.is_some();
    let claimed = if let Some(prepared) = prepared {
        prepared
    } else {
        db.claim_project_product_creation(
            request_id,
            "qualification",
            &token,
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .map_err(|e| e.to_string())?
        .ok_or("Project request is not claimable")?
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let direct: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM product_creation_projects WHERE request_id=?1 AND git_policy='direct')")
        .bind(request_id).fetch_one(db.pool()).await.map_err(|e| e.to_string())?;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let direct = false;
    if direct {
        crate::runtime::creation_worker::stage_direct_project_member(db, &claimed).await?;
    } else {
        let destination = if was_prepared {
            db.read_prepared_project_workspace(request_id, &claimed.claim)
                .await
                .map_err(|e| e.to_string())?
        } else {
            let start =
                crate::runtime::creation_worker::prepare_project_root_start(db, &claimed, 0)
                    .await?;
            let (source, checkout, git_dir, common_dir): (String, String, String, String) = sqlx::query_as(
        "SELECT resolved_path, checkout_identity, git_dir_identity, common_dir_identity FROM product_creation_project_roots WHERE request_id=?1 AND ordinal=0 AND kind='git_checkout'",
    ).bind(request_id).fetch_one(db.pool()).await.map_err(|e| e.to_string())?;
            let source = std::path::PathBuf::from(source);
            let source_identity = crate::project_root_observation::CheckoutIdentity {
                checkout,
                git_dir,
                common_dir,
            };
            let private_path = external
                .map(|(private, _)| private.to_path_buf())
                .unwrap_or_else(|| source.join(".phoenix"));
            let parents = FixtureParents {
                private: fixture_dir_identity(&private_path)?,
                worktrees: fixture_dir_identity(&private_path.join("worktrees"))?,
                private_path,
            };
            let effect = uuid::Uuid::new_v4().to_string();
            let owner = uuid::Uuid::new_v4().to_string();
            if !db
                .admit_project_creation_effect(request_id, 0, &claimed.claim, &effect)
                .await
                .map_err(|e| e.to_string())?
            {
                return Err("Project checkout effect was not admitted".into());
            }
            let evidence = fixture_materialize(
                &source,
                std::path::Path::new(&start.2),
                &start.0,
                &owner,
                &source_identity,
                &parents,
            )?;
            let physical = phoenix_db::ProjectCreationPhysicalEvidence {
                ownership_token: &owner,
                exact_checkout_oid: &start.0,
                checkout_identity: &evidence.checkout,
                registration_identity: &evidence.registration,
                common_identity: &evidence.common,
            };
            if !db
                .settle_project_creation_effect(request_id, 0, &claimed.claim, &effect, &physical)
                .await
                .map_err(|e| e.to_string())?
            {
                return Err("Project checkout effect was not settled".into());
            }
            let parent = external
                .map(|(_, composition)| composition.to_path_buf())
                .unwrap_or_else(|| source.join(".phoenix/compositions"));
            match std::fs::DirBuilder::new().mode(0o700).create(&parent) {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error.to_string()),
            }
            let destination = parent.join(claimed.job.product_conversation_id.as_str());
            db.prepare_project_workspace(request_id, &claimed.claim, &destination)
                .await
                .map_err(|e| e.to_string())?;
            let destination = db
                .read_prepared_project_workspace(request_id, &claimed.claim)
                .await
                .map_err(|e| e.to_string())?;
            for stage in [
                Stage::ResolveRepository,
                Stage::ResolveStartingPin,
                Stage::MaterializeWorktree,
                Stage::FinalizeAttachments,
                Stage::CommitMetadata,
            ] {
                if !db
                    .advance_product_creation_provisioning_stage(request_id, &claimed.claim, stage)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    return Err("Project preparation claim lost".into());
                }
            }
            destination
        };
        let runtime_id = uuid::Uuid::new_v4().to_string();
        let now = phoenix_time::utc_now();
        let conversation = Conversation {
            id: runtime_id.clone(),
            product_conversation_id: claimed.job.product_conversation_id.clone(),
            slug: Some(runtime_id),
            title: Some("Mixed Project member".into()),
            cwd: destination.clone(),
            parent_conversation_id: None,
            user_initiated: true,
            state: ConvState::Idle,
            state_updated_at: now,
            created_at: now,
            updated_at: now,
            archived: true,
            model: Some("claude-sonnet-5-5".into()),
            effort: None,
            service_tier: ServiceTier::Standard,
            project_id: None,
            conv_mode: ConvMode::Direct,
            runtime_role: RuntimeRole::User,
            attached_work_scope_id: Some(WorkScopeId::new()),
            desired_base_branch: None,
            message_count: 0,
            transcript_generation: 1,
            seed_parent_id: None,
            seed_label: None,
            continued_in_conv_id: None,
            llm_language: phoenix_core::llm_language::LlmLanguage::default(),
            spawned_from_conversation_id: None,
        };
        let input = ProductCreationPublishInput {
            request_id: request_id.into(),
            claim: claimed.claim,
            conversation,
            authority_kind: AuthorityKind::Work,
            environment: EnvironmentContext::UnownedCwd { cwd: destination },
            git_publication: None,
        };
        if !db
            .publish_prepared_project_for_qualification(&input)
            .await
            .map_err(|e| e.to_string())?
        {
            return Err("Project staging claim lost".into());
        }
    }
    let job = db
        .get_product_creation_job(request_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("staged Project job missing")?;
    if let Some(retry_at) = job.delivery_retry_at {
        if let Ok(delay) = (retry_at - phoenix_time::utc_now()).to_std() {
            phoenix_time::timer::sleep(delay).await;
        }
    }
    db.claim_project_delivery_for_qualification(
        request_id,
        "qualification-delivery",
        &uuid::Uuid::new_v4().to_string(),
        phoenix_time::utc_now(),
        chrono::Duration::minutes(10),
    )
    .await
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Project delivery not claimable".into())
}

#[cfg(unix)]
fn project_fixture_router(
    state: &AppState,
    workspace: &std::path::Path,
    edit_tasks: EditTasks,
    parent: std::path::PathBuf,
) -> axum::Router {
    let production = super::create_router(state.clone());
    let test_routes = axum::Router::new();
    #[cfg(unix)]
    let test_routes = test_routes.merge(super::private_project_member::router());
    #[cfg(target_os = "linux")]
    let test_routes = test_routes.route(
        "/api/test/projects/blueprints/{id}/members/{request_id}/edit-shared",
        post(edit_shared_published_member),
    );
    let test_routes = test_routes
        .route(
            "/api/test/projects/capability",
            get(|| async { Json(json!({"enabled": true, "direct": cfg!(target_os = "linux")})) }),
        )
        .route("/api/test/projects/blueprints", post(save).get(list))
        .route("/api/test/projects/blueprints/{id}", get(read).put(edit))
        .route("/api/test/projects/blueprints/{id}/archive", post(archive))
        .route(
            "/api/test/projects/blueprints/{id}/members",
            get(list_members).post(accept_member_http),
        )
        .route(
            "/api/test/projects/blueprints/{id}/members/{request_id}/publish",
            post(publish_by_stable_id),
        )
        .route(
            "/api/test/projects/blueprints/{id}/members/{request_id}/edit",
            post(edit_published_member),
        )
        .route(
            "/api/test/projects/blueprints/runtime-state/{conversation_id}",
            get(exchange_member_runtime_state),
        )
        .layer(axum::Extension(std::sync::Arc::new(
            CompletedQualifications::default(),
        )))
        .layer(axum::Extension(edit_tasks))
        .layer(axum::Extension(QualificationParent(parent)))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::api::auth::auth_middleware,
        ))
        .with_state(state.clone());
    let index = workspace.join("ui/dist/index.html");
    test_routes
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
        .fallback_service(production)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn unowned_project_member_publishes_exchange_and_reopens() {
    use phoenix_core::domain::product_creation::ProductCreationWorkspace;
    use phoenix_db::{ProductCreationIntent, ProductCreationOrigin};
    use std::os::unix::fs::MetadataExt as _;
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let (checkout, shared, parent) = (
        root.join("checkout"),
        root.join("shared"),
        root.join("composition"),
    );
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::create_dir(&checkout).unwrap();
        std::fs::create_dir(&shared).unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&parent)
            .unwrap();
    }
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q"])
        .arg(&checkout)
        .status()
        .unwrap()
        .success());
    std::fs::write(checkout.join("keep"), b"checkout").unwrap();
    std::fs::write(shared.join("keep"), b"shared").unwrap();
    let dbpath = root.join("fixture.db");
    let git_inventory = || {
        [
            vec!["worktree", "list", "--porcelain"],
            vec!["branch", "--list", "--format=%(refname):%(objectname)"],
        ]
        .into_iter()
        .map(|args| {
            let output = phoenix_core::git::test_command(&[])
                .args(args)
                .current_dir(&checkout)
                .output()
                .unwrap();
            assert!(output.status.success());
            output.stdout
        })
        .collect::<Vec<_>>()
    };
    let inventory_before = git_inventory();
    let mut db = phoenix_db::Database::open_migrated_for_test(dbpath.to_str().unwrap())
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    {
        db = db.with_qualification_composition_parent(&parent).unwrap();
    }
    #[cfg(target_os = "macos")]
    {
        db = db
            .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
            .unwrap();
    }
    let project = uuid::Uuid::new_v4().to_string();
    let request = uuid::Uuid::new_v4().to_string();
    db.insert_project_blueprint(
        &project,
        "unowned",
        &[
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: checkout.to_str().unwrap().into(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: shared.to_str().unwrap().into(),
            },
        ],
    )
    .await
    .unwrap();
    let blueprint = db.get_project_blueprint(&project).await.unwrap().unwrap();
    let capture = crate::project_root_observation::validate_project_capture(&blueprint).unwrap();
    let intent = ProductCreationIntent {
        access_plan: None,
        origin: ProductCreationOrigin::UserApi,
        cwd: project.clone(),
        objective: "[[scenario:plain_text]] [[ttft:0]] Project member".into(),
        model: Some("claude-sonnet-5-5".into()),
        effort: None,
        images: Vec::new(),
        llm_language: phoenix_core::llm_language::LlmLanguage::default(),
        workspace: ProductCreationWorkspace::UseThisCheckout,
    };
    db.accept_unowned_project_for_qualification(&request, &project, &intent, Some(&capture))
        .await
        .unwrap();
    let now = phoenix_time::utc_now();
    let claimed = db
        .claim_project_product_creation(
            &request,
            "unowned-test",
            "unowned-token",
            now,
            chrono::Duration::minutes(5),
        )
        .await
        .unwrap()
        .unwrap();
    let prepared_destination = parent.join(claimed.job.product_conversation_id.as_str());
    let selected = db.prepare_direct_project_workspace(&claimed).await.unwrap();
    assert_eq!(selected, prepared_destination.to_str().unwrap());
    db.pool().close().await;
    drop(db);
    let db = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    assert!(db
        .read_prepared_project_workspace(&request, &claimed.claim)
        .await
        .is_err());
    #[cfg(target_os = "linux")]
    let db = db.with_qualification_composition_parent(&parent).unwrap();
    #[cfg(target_os = "macos")]
    let db = db
        .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
        .unwrap();
    assert_eq!(
        db.read_prepared_project_workspace(&request, &claimed.claim)
            .await
            .unwrap(),
        prepared_destination.to_str().unwrap()
    );
    let state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        std::sync::Arc::new(ProjectQualificationLlm::default()),
    );
    #[cfg(target_os = "linux")]
    {
        let tasks = EditTasks::default();
        let result = accept_member_http(
            State(state.clone()),
            Path(project.clone()),
            axum::Extension(tasks.clone()),
            Json(MemberInput {
                request_id: request.clone(),
                workspace: ProductCreationWorkspace::UseThisCheckout,
                objective: Some(intent.objective.clone()),
            }),
        )
        .await;
        let (status, detail) = result.expect_err("an existing claim must refuse a second starter");
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(detail.0["error"]
            .as_str()
            .unwrap()
            .contains("not claimable"));
        assert!(!tasks.uncertain.load(std::sync::atomic::Ordering::SeqCst));
        tasks
            .join()
            .await
            .expect("pre-wake refusal must be quiescent");
        let edit_guard = tasks
            .edit_lock
            .try_lock()
            .expect("later fixture operations are not blocked");
        drop(edit_guard);
    }
    let fresh_request = uuid::Uuid::new_v4().to_string();
    db.accept_unowned_project_for_qualification(&fresh_request, &project, &intent, Some(&capture))
        .await
        .unwrap();
    let creator_db = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let creator_db = creator_db
        .with_qualification_composition_parent(&parent)
        .unwrap();
    #[cfg(target_os = "macos")]
    let creator_db = creator_db
        .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
        .unwrap();
    let creator = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        creator_db.clone(),
        std::sync::Arc::new(ProjectQualificationLlm::default()),
    );
    let fresh_id = crate::runtime::creation_worker::create_direct_project_member(
        &creator.runtime,
        &project,
        &fresh_request,
    )
    .await
    .unwrap();
    let fresh_job = db
        .get_product_creation_job(&fresh_request)
        .await
        .unwrap()
        .unwrap();
    let fresh_destination = parent.join(fresh_job.product_conversation_id.as_str());
    let before = std::fs::metadata(&fresh_destination).unwrap();
    drop(creator);
    creator_db.pool().close().await;
    drop(creator_db);
    let reopened_before_wake = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let reopened_before_wake = reopened_before_wake
        .with_qualification_composition_parent(&parent)
        .unwrap();
    #[cfg(target_os = "macos")]
    let reopened_before_wake = reopened_before_wake
        .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
        .unwrap();
    let gate = std::sync::Arc::new(QualificationGate::default());
    gate.expect_no_tools
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let resumed = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        reopened_before_wake.clone(),
        std::sync::Arc::new(ProjectQualificationLlm {
            allow_any_objective: false,
            gate: Some(gate.clone()),
        }),
    );
    let retired_request = uuid::Uuid::new_v4().to_string();
    let mut retired_intent = intent.clone();
    retired_intent.model = Some("claude-sonnet-4-6".into());
    db.accept_unowned_project_for_qualification(
        &retired_request,
        &project,
        &retired_intent,
        Some(&capture),
    )
    .await
    .unwrap();
    let retired_id = crate::runtime::creation_worker::create_direct_project_member(
        &resumed.runtime,
        &project,
        &retired_request,
    )
    .await
    .unwrap();
    let retired_queue = db.get_steering_queue(&retired_id).await.unwrap();
    assert_eq!(retired_queue.len(), 1);
    let (_, wake) = crate::runtime::creation_worker::start_direct_project_member(
        &resumed.runtime,
        &project,
        &retired_request,
    )
    .await
    .unwrap();
    assert!(wake
        .unwrap_err()
        .contains("model selection cannot be replaced"));
    assert_eq!(db.get_steering_queue(&retired_id).await.unwrap().len(), 1);
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        crate::runtime::creation_worker::create_direct_project_member(
            &resumed.runtime,
            &project,
            &fresh_request,
        )
        .await
        .unwrap(),
        fresh_id
    );
    let after = std::fs::metadata(&fresh_destination).unwrap();
    assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
    let original_destination = fresh_destination.with_extension("original-project-workspace");
    std::fs::rename(&fresh_destination, &original_destination).unwrap();
    std::fs::create_dir(&fresh_destination).unwrap();
    let substituted = crate::runtime::creation_worker::start_direct_project_member(
        &resumed.runtime,
        &project,
        &fresh_request,
    )
    .await;
    assert!(match substituted {
        Err(_) => true,
        Ok((id, wake)) => id == fresh_id && wake.is_err(),
    });
    assert!(resumed
        .runtime
        .wake_private_direct_project(&fresh_id, &fresh_request)
        .await
        .is_err());
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    std::fs::remove_dir(&fresh_destination).unwrap();
    std::fs::rename(&original_destination, &fresh_destination).unwrap();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    resumed
        .runtime
        .private_project_test_materialization_barrier(&fresh_id, barrier.clone())
        .await;
    let subscribed_broadcaster = resumed.runtime.conversation_broadcaster(&fresh_id).await;
    let _subscriber = subscribed_broadcaster.subscribe();
    let mut cancelled_start = {
        let runtime = resumed.runtime.clone();
        let project = project.clone();
        let request = fresh_request.clone();
        tokio::spawn(async move {
            crate::runtime::creation_worker::start_direct_project_member(
                &runtime, &project, &request,
            )
            .await
        })
    };
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
        tokio::select! {
            _ = barrier.wait() => {},
            result = &mut cancelled_start => match result {
                Ok(Ok((_id, wake))) => panic!("admission ended before barrier: wake failed={}", wake.is_err()),
                Ok(Err(error)) => panic!("admission failed before barrier: {error}"),
                Err(error) => panic!("admission task failed before barrier: {error}"),
            },
        }
    })
    .await
    .expect("admission did not reach materialization barrier");
    let mut materialization = resumed
        .runtime
        .private_project_test_materialization_result(&fresh_id)
        .await;
    cancelled_start.abort();
    assert!(cancelled_start.await.unwrap_err().is_cancelled());
    let overlapping_retry = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(60),
        resumed
            .runtime
            .wake_private_direct_project(&fresh_id, &fresh_request),
    )
    .await
    .expect("overlapping admission must return without joining the cancelled owner");
    assert!(overlapping_retry
        .unwrap_err()
        .contains("in progress; retry"));
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), barrier.wait())
        .await
        .expect("cancelled materialization did not reach release barrier");
    let cancelled_handle =
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
            loop {
                if let Some(result) = materialization.borrow_and_update().clone() {
                    break result.unwrap();
                }
                materialization.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(60),
        cancelled_handle.event_tx.closed(),
    )
    .await
    .unwrap();
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    let (first, second) = Box::pin(phoenix_time::timer::timeout(
        std::time::Duration::from_secs(60),
        async {
            tokio::join!(
                crate::runtime::creation_worker::start_direct_project_member(
                    &resumed.runtime,
                    &project,
                    &fresh_request
                ),
                crate::runtime::creation_worker::start_direct_project_member(
                    &resumed.runtime,
                    &project,
                    &fresh_request
                ),
            )
        },
    ))
    .await
    .unwrap();
    let retry_broadcaster = resumed.runtime.conversation_broadcaster(&fresh_id).await;
    assert_eq!(
        subscribed_broadcaster.stream_incarnation(),
        retry_broadcaster.stream_incarnation()
    );
    assert_eq!(retry_broadcaster.receiver_count(), 1);
    for result in [first, second] {
        let (id, wake) = result.unwrap();
        assert_eq!(id, fresh_id);
        assert!(matches!(
            wake.unwrap(),
            crate::runtime::SteeringWakeOutcome::Applied
                | crate::runtime::SteeringWakeOutcome::NothingToDrain
        ));
    }
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), gate.entered.notified())
        .await
        .unwrap();
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(resumed.runtime.get_or_create(&fresh_id).await.is_err());
    assert!(resumed.runtime.try_get_handle(&fresh_id).await.is_none());
    let handle = resumed
        .runtime
        .private_project_test_handle(&fresh_id)
        .await
        .unwrap();
    let mut states = handle.state_rx.clone();
    gate.release.add_permits(1);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
        loop {
            if states.borrow_and_update().phase == crate::state_machine::ConvState::Idle {
                let messages = reopened_before_wake.get_messages(&fresh_id).await.unwrap();
                if messages.iter().any(|m| {
                    m.message_id == fresh_request
                        && m.message_type == phoenix_core::domain::db_schema::MessageType::User
                }) && messages
                    .iter()
                    .any(|m| m.message_type == phoenix_core::domain::db_schema::MessageType::Agent)
                {
                    break;
                }
            }
            states.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let (replayed_id, replayed_wake) =
        crate::runtime::creation_worker::start_direct_project_member(
            &resumed.runtime,
            &project,
            &fresh_request,
        )
        .await
        .unwrap();
    assert_eq!(replayed_id, fresh_id);
    assert_eq!(
        replayed_wake.unwrap(),
        crate::runtime::SteeringWakeOutcome::NothingToDrain
    );
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let queue_before = reopened_before_wake
        .get_steering_queue(&fresh_id)
        .await
        .unwrap();
    let rejected_entry = crate::state_machine::event::SteerEntry {
        origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
        text: "transactional rejection".into(),
        llm_text: None,
        images: Vec::new(),
        files: Vec::new(),
        message_id: "forbidden-project-steering".into(),
        user_agent: None,
        skill_invocation: None,
    };
    assert!(reopened_before_wake
        .append_steering_entry(&fresh_id, &rejected_entry, "forbidden-project-steering")
        .await
        .is_err());
    let queue_after = reopened_before_wake
        .get_steering_queue(&fresh_id)
        .await
        .unwrap();
    assert_eq!(queue_before.len(), queue_after.len());
    assert!(!queue_after
        .iter()
        .any(|entry| entry.message_id == rejected_entry.message_id));

    let submitted = phoenix_core::domain::sm_event::SubmittedDirectTurnIdentity {
        origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
        text: "transactional turn rejection".into(),
        images: Vec::new(),
        files: Vec::new(),
        message_id: "forbidden-project-turn".into(),
        user_agent: None,
        skill_invocation: None,
        expansion_policy:
            phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy::ExpandReferences,
    };
    let payload = phoenix_core::domain::sm_event::PreparedDirectTurnPayload::from_parts(
        submitted.clone(),
        phoenix_core::domain::sm_event::PreparedDirectTurnDelivery {
            text: submitted.text.clone(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            user_agent: None,
            skill_invocation: None,
        },
    );
    let authority = phoenix_workflow::ConversationAuthority(fresh_id.clone());
    let client_key = phoenix_workflow::ClientTurnKey::new(submitted.message_id.clone()).unwrap();
    let repo = reopened_before_wake.workflow_repository();
    let acceptance = repo
        .accept_authoritative_turn(&phoenix_db::workflow::AcceptAuthoritativeTurn {
            client_key: client_key.clone(),
            prepared: phoenix_workflow::PreparedTurn::from_exact_payload(
                &authority,
                payload.to_exact_bytes().unwrap(),
            ),
            disposition: phoenix_workflow::AcceptedDisposition::Runtime,
            accepted_at: phoenix_workflow::Timestamp(1),
        })
        .await
        .established()
        .expect("turn rejection must be classified");
    assert!(matches!(
        acceptance,
        Err(phoenix_db::DbError::ProductCreationClaimLost)
    ));
    assert!(matches!(
        repo.lookup_scoped_direct_turn_replay(&authority, &client_key, &submitted)
            .await
            .unwrap(),
        phoenix_db::workflow::ScopedDirectTurnReplayLookup::Missing
    ));

    let ordinary_chat = crate::send_chat_service::SendChatApplicationService::new(
        resumed.db.clone(),
        resumed.runtime.clone(),
    );
    let rejected = ordinary_chat
        .send(crate::send_chat_service::SendChatRequest {
            conversation_id: fresh_id.clone(),
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: "ordinary input must not be accepted".into(),
            message_id: "forbidden-ordinary-input".into(),
            images: vec![],
            files: vec![],
            user_agent: None,
            expansion_policy: crate::send_chat_service::MessageExpansionPolicy::ExpandReferences,
        })
        .await
        .unwrap();
    assert!(matches!(
        rejected,
        crate::send_chat_service::SendChatOutcome::Rejected {
            code: "project_private_admission",
            ..
        }
    ));
    assert!(!reopened_before_wake
        .get_messages(&fresh_id)
        .await
        .unwrap()
        .iter()
        .any(|m| m.message_id == "forbidden-ordinary-input"));

    std::fs::rename(&fresh_destination, &original_destination).unwrap();
    std::fs::create_dir(&fresh_destination).unwrap();
    assert!(resumed.runtime.get_or_create(&fresh_id).await.is_err());
    assert!(resumed.runtime.try_get_handle(&fresh_id).await.is_none());
    assert!(resumed
        .runtime
        .wake_private_direct_project(&fresh_id, &fresh_request)
        .await
        .is_err());
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    std::fs::remove_dir(&fresh_destination).unwrap();
    std::fs::rename(&original_destination, &fresh_destination).unwrap();
    resumed
        .runtime
        .evict_runtime(
            &fresh_id,
            crate::runtime::EvictionReason::SteeringReconciliation,
        )
        .await;
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), handle.event_tx.closed())
        .await
        .unwrap();
    let (replayed_id, replayed_wake) =
        crate::runtime::creation_worker::start_direct_project_member(
            &resumed.runtime,
            &project,
            &fresh_request,
        )
        .await
        .unwrap();
    assert_eq!(replayed_id, fresh_id);
    assert!(replayed_wake.is_ok());
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let messages = reopened_before_wake.get_messages(&fresh_id).await.unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.message_id == fresh_request
                && m.message_type == phoenix_core::domain::db_schema::MessageType::User)
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.message_type == phoenix_core::domain::db_schema::MessageType::Agent)
            .count(),
        1
    );
    let fresh_counts: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM conversations WHERE product_conversation_id=?1), (SELECT count(*) FROM steering_acceptance_receipts WHERE message_id=?2)")
        .bind(fresh_job.product_conversation_id.as_str()).bind(&fresh_request).fetch_one(reopened_before_wake.pool()).await.unwrap();
    assert_eq!(fresh_counts, (1, 1));
    let expired_request = uuid::Uuid::new_v4().to_string();
    db.accept_unowned_project_for_qualification(
        &expired_request,
        &project,
        &intent,
        Some(&capture),
    )
    .await
    .unwrap();
    let now = phoenix_time::utc_now();
    let expired = db
        .claim_project_product_creation(
            &expired_request,
            "old",
            "old-token",
            now,
            chrono::Duration::minutes(5),
        )
        .await
        .unwrap()
        .unwrap();
    let expired_destination = parent.join(expired.job.product_conversation_id.as_str());
    db.prepare_unowned_project_for_qualification(
        &expired_request,
        &expired.claim,
        expired_destination.to_str().unwrap(),
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE product_creation_jobs SET claim_lease_until_unix_micros=?1 WHERE request_id=?2",
    )
    .bind(now.timestamp_micros() - 1)
    .bind(&expired_request)
    .execute(db.pool())
    .await
    .unwrap();
    assert!(db
        .verify_unowned_project_for_qualification(&expired_request)
        .await
        .is_ok());
    assert!(prepare_exchange_member_claimed(
        &state,
        &project,
        &expired_request,
        Some((&checkout, &parent)),
        Some(expired.clone())
    )
    .await
    .is_err());
    let job = db
        .get_product_creation_job(&expired_request)
        .await
        .unwrap()
        .unwrap();
    assert!(job.published_conversation_id.is_none());
    assert!(expired_destination.exists());
    let replacement = db
        .claim_project_product_creation(
            &expired_request,
            "new",
            "new-token",
            now,
            chrono::Duration::minutes(5),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(prepare_exchange_member_claimed(
        &state,
        &project,
        &expired_request,
        Some((&checkout, &parent)),
        Some(expired),
    )
    .await
    .is_err());
    assert!(db
        .prepare_unowned_project_for_qualification(
            &expired_request,
            &replacement.claim,
            expired_destination.to_str().unwrap()
        )
        .await
        .is_err());
    assert!(prepare_exchange_member_claimed(
        &state,
        &project,
        &expired_request,
        Some((&checkout, &parent)),
        Some(replacement)
    )
    .await
    .is_err());
    assert!(expired_destination.exists());
    let scope_count_before: i64 = sqlx::query_scalar("SELECT count(*) FROM work_scopes")
        .fetch_one(db.pool())
        .await
        .unwrap();
    sqlx::query("CREATE TRIGGER qualification_reject_project_binding BEFORE UPDATE OF project_mapping_request_id ON work_scopes WHEN NEW.project_mapping_request_id IS NOT NULL BEGIN SELECT RAISE(ABORT, 'injected binding interruption'); END")
        .execute(db.pool()).await.unwrap();
    let interruption = prepare_exchange_member_claimed(
        &state,
        &project,
        &request,
        Some((&checkout, &parent)),
        Some(claimed.clone()),
    )
    .await
    .unwrap_err();
    assert!(
        interruption.contains("injected binding interruption"),
        "{interruption}"
    );
    let partial: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM work_scopes WHERE project_mapping_request_id=?1), (SELECT count(*) FROM conversations WHERE product_conversation_id=?2), (SELECT count(*) FROM steering_acceptance_receipts WHERE message_id=?1)")
        .bind(&request).bind(claimed.job.product_conversation_id.as_str()).fetch_one(db.pool()).await.unwrap();
    assert_eq!(partial, (0, 0, 0));
    let scope_count_after: i64 = sqlx::query_scalar("SELECT count(*) FROM work_scopes")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(scope_count_after, scope_count_before);
    let job = db
        .get_product_creation_job(&request)
        .await
        .unwrap()
        .unwrap();
    assert!(job.published_conversation_id.is_none());
    assert!(prepared_destination.exists());
    sqlx::query("DROP TRIGGER qualification_reject_project_binding")
        .execute(db.pool())
        .await
        .unwrap();
    let delivery = prepare_exchange_member_claimed(
        &state,
        &project,
        &request,
        Some((&checkout, &parent)),
        Some(claimed.clone()),
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE product_creation_jobs SET claim_lease_until_unix_micros=?1 WHERE request_id=?2",
    )
    .bind(phoenix_time::utc_now().timestamp_micros() - 1)
    .bind(&request)
    .execute(db.pool())
    .await
    .unwrap();
    let recovered = db
        .claim_project_delivery_for_qualification(
            &request,
            "recovered-delivery",
            "recovered-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(5),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(db
        .verify_project_workspace_for_delivery(&request, &delivery.claim)
        .await
        .is_err());
    assert_eq!(
        db.verify_project_workspace_for_delivery(&request, &recovered.claim)
            .await
            .unwrap(),
        prepared_destination.to_str().unwrap()
    );
    let stale_runtime = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        state.db.clone(),
        std::sync::Arc::new(ProjectQualificationLlm {
            allow_any_objective: false,
            gate: None,
        }),
    );
    assert!(
        crate::runtime::creation_worker::stage_project_qualification_objective(
            &stale_runtime.runtime,
            &delivery,
        )
        .await
        .is_err()
    );
    let receipts_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM steering_acceptance_receipts WHERE message_id=?1")
            .bind(&request)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(receipts_before, 0);
    let Json(receipt) = finish_exchange_member_claimed(state.clone(), request.clone(), recovered)
        .await
        .unwrap();
    assert_eq!(receipt["status"], "published");
    assert!(prepare_exchange_member_claimed(
        &state,
        &project,
        &request,
        Some((&checkout, &parent)),
        Some(claimed.clone())
    )
    .await
    .is_err());
    let delivered: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM conversations WHERE product_conversation_id=?1), (SELECT count(*) FROM steering_acceptance_receipts WHERE message_id=?2)")
        .bind(claimed.job.product_conversation_id.as_str()).bind(&request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(delivered, (1, 1));
    let destination = db
        .verify_published_project_workspace_for_qualification(&request)
        .await
        .unwrap();
    std::fs::write(
        std::path::Path::new(&destination).join("0-direct/written"),
        b"written",
    )
    .unwrap();
    assert_eq!(std::fs::read(checkout.join("written")).unwrap(), b"written");
    assert_eq!(
        std::fs::read(std::path::Path::new(&destination).join("1-shared/keep")).unwrap(),
        b"shared"
    );
    for update in [
        "UPDATE product_creation_jobs SET staging_path = 'changed' WHERE request_id = ?1",
        "UPDATE product_creation_jobs SET staging_repo_root = 'changed' WHERE request_id = ?1",
        "UPDATE product_creation_jobs SET staging_exact_oid = 'changed' WHERE request_id = ?1",
        "UPDATE product_creation_jobs SET pin_exact_checkout_oid = 'changed' WHERE request_id = ?1",
        "UPDATE product_creation_jobs SET pin_logical_base = 'changed' WHERE request_id = ?1",
        "UPDATE product_creation_jobs SET pin_freshness = 'changed' WHERE request_id = ?1",
    ] {
        let error = sqlx::query(update)
            .bind(&request)
            .execute(db.pool())
            .await
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("unowned project member staging is immutable"));
    }
    assert_eq!(
        db.verify_published_project_workspace_for_qualification(&request)
            .await
            .unwrap(),
        destination
    );
    let managed: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM project_workspace_preparations WHERE request_id=?1) + (SELECT count(*) FROM product_creation_project_root_starts WHERE request_id=?1) + (SELECT count(*) FROM product_creation_resource_reservations WHERE request_id=?1)")
        .bind(&request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(managed, 0);
    drop(state);
    assert_eq!(git_inventory(), inventory_before);
    assert_eq!(std::fs::read(checkout.join("keep")).unwrap(), b"checkout");
    assert_eq!(std::fs::read(shared.join("keep")).unwrap(), b"shared");
    assert!(expired_destination.exists());
    db.pool().close().await;
    drop(db);
    let reopened = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    assert!(reopened
        .verify_published_project_workspace_for_qualification(&request)
        .await
        .is_err());
    #[cfg(target_os = "linux")]
    let reopened = reopened
        .with_qualification_composition_parent(&parent)
        .unwrap();
    #[cfg(target_os = "macos")]
    {
        let saved_parent = root.join("composition-before-reattach");
        std::fs::rename(&parent, &saved_parent).unwrap();
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(
            &parent,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        let workspace = std::path::Path::new(&destination);
        let saved_workspace = saved_parent.join(workspace.file_name().unwrap());
        std::fs::rename(&saved_workspace, workspace).unwrap();
        let replaced = reopened
            .clone()
            .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
            .unwrap();
        let error = replaced
            .verify_published_project_workspace_for_qualification(&request)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("workspace directory changed"),
            "{error}"
        );
        drop(replaced);
        std::fs::rename(workspace, &saved_workspace).unwrap();
        std::fs::remove_dir(&parent).unwrap();
        std::fs::rename(&saved_parent, &parent).unwrap();
    }
    #[cfg(target_os = "macos")]
    let reopened = reopened
        .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
        .unwrap();
    assert_eq!(
        reopened
            .verify_published_project_workspace_for_qualification(&request)
            .await
            .unwrap(),
        destination
    );
    #[cfg(target_os = "macos")]
    {
        let saved_shared = root.join("shared-saved");
        std::fs::rename(&shared, &saved_shared).unwrap();
        std::fs::create_dir(&shared).unwrap();
        let error = reopened
            .verify_published_project_workspace_for_qualification(&request)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("workspace mapping changed"),
            "{error}"
        );
        std::fs::remove_dir(&shared).unwrap();
        std::fs::rename(&saved_shared, &shared).unwrap();
        let saved_parent = root.join("composition-saved");
        std::fs::rename(&parent, &saved_parent).unwrap();
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(
            &parent,
            <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o700),
        )
        .unwrap();
        let workspace = std::path::Path::new(&destination);
        let saved_workspace = saved_parent.join(workspace.file_name().unwrap());
        std::fs::rename(&saved_workspace, workspace).unwrap();
        let error = reopened
            .verify_published_project_workspace_for_qualification(&request)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("external parent changed"),
            "{error}"
        );
        std::fs::rename(workspace, &saved_workspace).unwrap();
        std::fs::remove_dir(&parent).unwrap();
        std::fs::rename(&saved_parent, &parent).unwrap();
        assert_eq!(
            reopened
                .verify_published_project_workspace_for_qualification(&request)
                .await
                .unwrap(),
            destination
        );
    }
    let job = reopened
        .get_product_creation_job(&request)
        .await
        .unwrap()
        .unwrap();
    let runtime_id = job.published_conversation_id.as_deref().unwrap();
    let messages = reopened.get_messages(runtime_id).await.unwrap();
    assert!(reopened
        .get_conversation_work_scope_context(runtime_id)
        .await
        .is_err());
    let read_state =
        super::hard_delete_cascade_tests::make_federated_test_state_with_db(reopened.clone());
    let stream = super::stream_conversation(
        axum::extract::State(read_state),
        Path(runtime_id.to_string()),
        axum::extract::Query(super::StreamConversationQuery::default()),
    )
    .await
    .expect("mapped Project stream")
    .into_response();
    assert_eq!(stream.status(), StatusCode::OK);
    let frames = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        super::conversation_cwd_validation_tests::sse_frames(stream, 1),
    )
    .await
    .expect("mapped Project init timed out");
    assert_eq!(frames[0].0, "init");
    assert_eq!(frames[0].1["conversation"]["id"], runtime_id);
    assert_eq!(frames[0].1["conversation"]["browser_session_active"], false);
    assert_eq!(frames[0].1["messages"].as_array().unwrap().len(), 2);

    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].message_id, request);
    assert!(
        matches!(&messages[0].content, phoenix_core::domain::db_schema::MessageContent::User(user)
        if user.text == "[[scenario:plain_text]] [[ttft:0]] Project member")
    );
    assert!(
        matches!(&messages[1].content, phoenix_core::domain::db_schema::MessageContent::Agent(blocks)
        if matches!(blocks.as_slice(), [phoenix_core::domain::llm_types::ContentBlock::Text { text }] if text == "I've analyzed the situation and here's what I found."))
    );
    let delivered_after: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM conversations WHERE product_conversation_id=?1), (SELECT count(*) FROM steering_acceptance_receipts WHERE message_id=?2)")
        .bind(claimed.job.product_conversation_id.as_str()).bind(&request).fetch_one(reopened.pool()).await.unwrap();
    assert_eq!(delivered_after, (1, 1));
    assert_eq!(
        std::fs::read(std::path::Path::new(&destination).join("0-direct/keep")).unwrap(),
        b"checkout"
    );
    assert_eq!(
        std::fs::read(std::path::Path::new(&destination).join("1-shared/keep")).unwrap(),
        b"shared"
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn private_direct_handler_mac_exchange_and_reopen() {
    use std::os::unix::fs::DirBuilderExt;
    use tower::ServiceExt;

    let temp = QualificationTemp {
        dir: Some(tempfile::tempdir().unwrap()),
        safe_to_remove: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let checkout = root.join("checkout");
    let shared = root.join("shared");
    let parent = root.join("composition");
    std::fs::create_dir(&checkout).unwrap();
    std::fs::create_dir(&shared).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q"])
        .arg(&checkout)
        .status()
        .unwrap()
        .success());
    std::fs::write(checkout.join("keep"), b"checkout").unwrap();
    std::fs::write(shared.join("keep"), b"shared").unwrap();
    let dbpath = root.join("private.db");
    let db = phoenix_db::Database::open_migrated_for_test(dbpath.to_str().unwrap())
        .await
        .unwrap()
        .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
        .unwrap();
    let project = uuid::Uuid::new_v4().to_string();
    let request = uuid::Uuid::new_v4().to_string();
    db.insert_project_blueprint(
        &project,
        "private",
        &[
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: checkout.to_str().unwrap().into(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: shared.to_str().unwrap().into(),
            },
        ],
    )
    .await
    .unwrap();
    let provider = std::sync::Arc::new(PrivateBrowserLlm::default());
    let state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        provider.clone(),
    );
    let reversed_project = uuid::Uuid::new_v4().to_string();
    let reversed_request = uuid::Uuid::new_v4().to_string();
    db.insert_project_blueprint(
        &reversed_project,
        "reversed",
        &[
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: shared.to_str().unwrap().into(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: checkout.to_str().unwrap().into(),
            },
        ],
    )
    .await
    .unwrap();
    let tasks = EditTasks::default();
    let reversed_app = super::private_project_member::router()
        .layer(axum::Extension(tasks.clone()))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::api::auth::auth_middleware,
        ))
        .with_state(state.clone());
    let reversed_body = json!({"requestId": reversed_request, "workspace": "use_this_checkout", "objective": "test"}).to_string();
    let reversed_post = || {
        axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/private/projects/{reversed_project}/members"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(reversed_body.clone()))
            .unwrap()
    };
    for _ in 0..2 {
        let response = reversed_app.clone().oneshot(reversed_post()).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body["error"]
            .as_str()
            .unwrap()
            .contains("private direct roots must be checkout then directory"));
        assert!(db
            .get_product_creation_job(&reversed_request)
            .await
            .unwrap()
            .is_none());
    }
    drop(reversed_app);
    tasks.join().await.unwrap();
    let gate = SubmitGate {
        entered: std::sync::Arc::new(tokio::sync::Notify::new()),
        release: std::sync::Arc::new(tokio::sync::Notify::new()),
    };
    *tasks.submit_gate.lock().unwrap() = Some(gate.clone());
    let app = super::private_project_member::router()
        .layer(axum::Extension(tasks.clone()))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::api::auth::auth_middleware,
        ))
        .with_state(state.clone());
    let path = format!("/api/private/projects/{project}/members");
    let objective = "Project member: explain this saved workspace.";
    let body =
        json!({"requestId": request, "workspace": "use_this_checkout", "objective": objective})
            .to_string();
    let send = || {
        axum::http::Request::builder()
            .method("POST")
            .uri(&path)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.clone()))
            .unwrap()
    };
    let request_task = tokio::spawn(app.clone().oneshot(send()));
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), gate.entered.notified())
        .await
        .expect("owned submission did not start");
    request_task.abort();
    assert!(request_task.await.unwrap_err().is_cancelled());
    assert!(tasks.uncertain.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(tasks.handles.lock().unwrap().len(), 1);
    gate.release.notify_one();
    phoenix_time::timer::timeout(std::time::Duration::from_secs(180), tasks.join())
        .await
        .expect("owned submission did not drain")
        .expect("owned submission must settle after disconnect");
    let job = db
        .get_product_creation_job(&request)
        .await
        .unwrap()
        .unwrap();
    let runtime_id = job.published_conversation_id.unwrap();
    let handle = state
        .runtime
        .private_project_test_handle(&runtime_id)
        .await
        .unwrap();
    phoenix_time::timer::timeout(std::time::Duration::from_secs(180), async {
        loop {
            let messages = db.get_messages(&runtime_id).await.unwrap();
            if handle.state_rx.borrow().phase == crate::state_machine::ConvState::Idle
                && messages.len() == 2
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("private exchange did not settle");
    let messages = db.get_messages(&runtime_id).await.unwrap();
    assert_eq!(messages[0].message_id, request);
    assert!(
        matches!(&messages[0].content, phoenix_core::domain::db_schema::MessageContent::User(user) if user.text == objective)
    );
    assert!(matches!(&messages[1].content,
        phoenix_core::domain::db_schema::MessageContent::Agent(blocks)
        if blocks.iter().any(|block| matches!(block, phoenix_core::domain::llm_types::ContentBlock::Text { text } if text == "I've analyzed the situation and here's what I found."))));
    let exchange: Vec<_> = messages
        .iter()
        .map(|message| (message.message_id.clone(), message.content.clone()))
        .collect();
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        *provider.objectives.lock().unwrap(),
        vec![objective.to_string()]
    );
    let conflict_body = json!({"requestId": request, "workspace": "use_this_checkout", "objective": "different objective"}).to_string();
    let conflict = axum::http::Request::builder()
        .method("POST")
        .uri(&path)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(conflict_body))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(conflict).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    tasks
        .join()
        .await
        .expect("classified conflict must not retain custody");
    assert_eq!(
        app.clone().oneshot(send()).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    tasks.join().await.unwrap();
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let destination = db
        .verify_published_project_workspace_for_qualification(&request)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(std::path::Path::new(&destination).join("0-direct/keep")).unwrap(),
        b"checkout"
    );
    assert_eq!(
        std::fs::read(std::path::Path::new(&destination).join("1-shared/keep")).unwrap(),
        b"shared"
    );
    state
        .runtime
        .evict_runtime(
            &runtime_id,
            crate::runtime::EvictionReason::SteeringReconciliation,
        )
        .await;
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), handle.event_tx.closed())
        .await
        .unwrap();
    drop(handle);
    tasks.join().await.unwrap();
    drop(app);
    let weak = std::sync::Arc::downgrade(&state.runtime);
    drop(state);
    db.pool().close().await;
    drop(db);
    assert!(weak.upgrade().is_none());
    let db = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap()
        .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
        .unwrap();
    assert_eq!(
        db.verify_published_project_workspace_for_qualification(&request)
            .await
            .unwrap(),
        destination
    );
    let reopened_messages = db.get_messages(&runtime_id).await.unwrap();
    let reopened_exchange: Vec<_> = reopened_messages
        .iter()
        .map(|message| (message.message_id.clone(), message.content.clone()))
        .collect();
    assert_eq!(reopened_exchange, exchange);
    let reopened = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        provider.clone(),
    );
    let app = super::private_project_member::router()
        .layer(axum::middleware::from_fn_with_state(
            reopened.clone(),
            crate::api::auth::auth_middleware,
        ))
        .with_state(reopened.clone());
    assert_eq!(
        app.oneshot(send()).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(db.get_messages(&runtime_id).await.unwrap().len(), 2);
    if let Some(handle) = reopened
        .runtime
        .private_project_test_handle(&runtime_id)
        .await
    {
        reopened
            .runtime
            .evict_runtime(
                &runtime_id,
                crate::runtime::EvictionReason::SteeringReconciliation,
            )
            .await;
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), handle.event_tx.closed())
            .await
            .unwrap();
    }
    let weak = std::sync::Arc::downgrade(&reopened.runtime);
    drop(reopened);
    db.pool().close().await;
    drop(db);
    assert!(weak.upgrade().is_none());
    temp.safe_to_remove
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn external_parent_linked_checkout_full_lifecycle() {
    use std::os::unix::fs::DirBuilderExt;

    let temp = QualificationTemp {
        dir: Some(tempfile::tempdir().unwrap()),
        safe_to_remove: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let owner = root.join("owner");
    let supplied = root.join("supplied-git");
    let shared = root.join("supplied-shared");
    let composition = root.join("composition");
    std::fs::create_dir(&owner).unwrap();
    std::fs::create_dir(&shared).unwrap();
    std::fs::write(shared.join("keep"), "shared-content").unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q", "-b", "main"])
        .arg(&owner)
        .status()
        .unwrap()
        .success());
    std::fs::write(owner.join("keep"), "git-content").unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["add", "keep"])
        .current_dir(&owner)
        .status()
        .unwrap()
        .success());
    assert!(phoenix_core::git::test_command(&[])
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "initial"
        ])
        .current_dir(&owner)
        .status()
        .unwrap()
        .success());
    assert!(phoenix_core::git::test_command(&[])
        .args(["worktree", "add", "--detach"])
        .arg(&supplied)
        .arg("HEAD")
        .current_dir(&owner)
        .status()
        .unwrap()
        .success());
    let supplied_identity = crate::project_root_observation::checkout_identity(&supplied).unwrap();
    for path in [
        owner.join(".phoenix"),
        owner.join(".phoenix/worktrees"),
        composition.clone(),
    ] {
        std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    let dbpath = root.join("fixture.db");
    let db = phoenix_db::Database::open_migrated_for_test(dbpath.to_str().unwrap())
        .await
        .unwrap()
        .with_qualification_composition_parent(&composition)
        .unwrap();
    let state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        std::sync::Arc::new(ProjectQualificationLlm::default()),
    );
    let project = uuid::Uuid::new_v4().to_string();
    let request = uuid::Uuid::new_v4().to_string();
    db.insert_project_blueprint(
        &project,
        "external parent",
        &[
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: supplied.to_str().unwrap().into(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: shared.to_str().unwrap().into(),
            },
        ],
    )
    .await
    .unwrap();
    let (status, Json(_receipt)) = accept_member(
        State(state.clone()),
        Path(project.clone()),
        Json(MemberInput {
            request_id: request.clone(),
            workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
            objective: None,
        }),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(!supplied.join(".phoenix").exists());
    assert!(!shared.join(".phoenix").exists());
    let Json(receipt) = publish_exchange_member_with_parents(
        state.clone(),
        project,
        request.clone(),
        Some((&owner.join(".phoenix"), &composition)),
    )
    .await
    .unwrap();
    assert_eq!(receipt["status"], "published");
    let (reservation, status, destination, kind): (String, String, String, String) = sqlx::query_as(
        "SELECT r.resource_identity, r.status, p.destination, p.parent_kind FROM project_workspace_preparations p JOIN product_creation_resource_reservations r ON r.id=p.reservation_id WHERE p.request_id=?1"
    ).bind(&request).fetch_one(db.pool()).await.unwrap();
    let product: String = sqlx::query_scalar(
        "SELECT product_conversation_id FROM product_creation_jobs WHERE request_id=?1",
    )
    .bind(&request)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(
        std::path::Path::new(&reservation),
        owner
            .join(".phoenix/worktrees")
            .join(format!("{product}-project-root-0"))
    );
    assert_eq!(status, "present");
    assert_eq!(kind, "external");
    assert_eq!(
        std::path::Path::new(&destination),
        composition.join(&product)
    );
    assert_eq!(
        db.verify_published_project_workspace_for_qualification(&request)
            .await
            .unwrap(),
        destination
    );
    assert_eq!(
        crate::project_root_observation::checkout_identity(&supplied).unwrap(),
        supplied_identity
    );
    assert_eq!(
        std::fs::read_to_string(supplied.join("keep")).unwrap(),
        "git-content"
    );
    assert_eq!(
        std::fs::read_to_string(shared.join("keep")).unwrap(),
        "shared-content"
    );
    assert!(!supplied.join(".phoenix").exists());
    assert!(!shared.join(".phoenix").exists());
    drop(state);
    db.pool().close().await;
    drop(db);
    let reopened = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    assert!(reopened
        .verify_published_project_workspace_for_qualification(&request)
        .await
        .is_err());
    let reopened = reopened
        .with_qualification_composition_parent(&composition)
        .unwrap();
    assert_eq!(
        reopened
            .verify_published_project_workspace_for_qualification(&request)
            .await
            .unwrap(),
        destination
    );
    reopened.pool().close().await;
    drop(reopened);
    temp.safe_to_remove
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_lines)]
async fn assert_retained_direct(
    db: &phoenix_db::Database,
    receipt: &serde_json::Value,
    project: &str,
    git: &std::path::Path,
    shared: &std::path::Path,
) {
    let request = receipt["directRequestId"].as_str().unwrap();
    let member = receipt["directMemberId"].as_str().unwrap();
    let runtime = receipt["directRuntimeId"].as_str().unwrap();
    let mapping: (String, String, String, String) = sqlx::query_as("SELECT p.project_id, p.git_policy, j.published_product_id, j.published_conversation_id FROM product_creation_projects p JOIN product_creation_jobs j ON j.request_id=p.request_id WHERE p.request_id=?1 AND j.status='published'")
        .bind(request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(
        mapping,
        (
            project.into(),
            "direct".into(),
            member.into(),
            runtime.into()
        )
    );
    let binding: i64 = sqlx::query_scalar("SELECT count(*) FROM valid_project_workspace_bindings b JOIN conversations c ON c.work_scope_id=b.work_scope_id WHERE b.request_id=?1 AND c.id=?2 AND c.archived=0")
        .bind(request).bind(runtime).fetch_one(db.pool()).await.unwrap();
    assert_eq!(binding, 1);
    let starts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product_creation_project_root_starts WHERE request_id=?1",
    )
    .bind(request)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(starts, 0);
    assert!(db
        .get_product_creation_resource_reservations(request)
        .await
        .unwrap()
        .is_empty());
    assert!(db
        .claim_project_product_creation(
            request,
            "stale-browser",
            "stale-browser-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(1)
        )
        .await
        .unwrap()
        .is_none());
    let destination = std::path::PathBuf::from(
        db.verify_published_project_workspace_for_qualification(request)
            .await
            .unwrap(),
    );
    assert_eq!(
        std::fs::read(shared.join("qualification-runtime-patch")).unwrap(),
        b"shared-runtime-patch-after"
    );
    assert_eq!(
        std::fs::read(destination.join("1-shared/qualification-runtime-patch")).unwrap(),
        b"shared-runtime-patch-after"
    );
    std::fs::write(destination.join("0-direct/from-view"), "direct-view").unwrap();
    assert_eq!(
        std::fs::read_to_string(git.join("from-view")).unwrap(),
        "direct-view"
    );
    std::fs::write(git.join("from-origin"), "direct-origin").unwrap();
    assert_eq!(
        std::fs::read_to_string(destination.join("0-direct/from-origin")).unwrap(),
        "direct-origin"
    );
    std::fs::write(destination.join("1-shared/direct-from-view"), "shared-view").unwrap();
    assert_eq!(
        std::fs::read_to_string(shared.join("direct-from-view")).unwrap(),
        "shared-view"
    );
    std::fs::write(shared.join("direct-from-origin"), "shared-origin").unwrap();
    assert_eq!(
        std::fs::read_to_string(destination.join("1-shared/direct-from-origin")).unwrap(),
        "shared-origin"
    );
    let direct = destination.join("0-direct");
    let shared_link = destination.join("1-shared");
    let held = destination.join("held");
    std::fs::rename(&direct, &held).unwrap();
    std::fs::rename(&shared_link, &direct).unwrap();
    std::fs::rename(&held, &shared_link).unwrap();
    assert!(db
        .verify_published_project_workspace_for_qualification(request)
        .await
        .is_err());
    std::fs::rename(&direct, &held).unwrap();
    std::fs::rename(&shared_link, &direct).unwrap();
    std::fs::rename(&held, &shared_link).unwrap();
    assert_eq!(
        db.verify_published_project_workspace_for_qualification(request)
            .await
            .unwrap(),
        destination.to_str().unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn project_blueprint_real_browser() {
    use phoenix_core::domain::llm_types::ServiceTier;
    use phoenix_core::domain::product_conversation::ProductConversationId;
    use phoenix_core::domain::product_creation::ProductCreationProvisioningStage as Stage;
    use phoenix_core::work_scope::{AuthorityKind, EnvironmentContext, RuntimeRole, WorkScopeId};
    use phoenix_db::{ConvMode, ConvState, Conversation, ProductCreationPublishInput};
    use phoenix_db::{ProductCreationIntent, ProductCreationOrigin};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
    if std::env::var_os("PHOENIX_PROJECT_BROWSER_QUALIFY").is_none() {
        return;
    }
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let temp = QualificationTemp {
        dir: Some(tempfile::tempdir().unwrap()),
        safe_to_remove: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let git = temp.path().join("git");
    let shared = temp.path().join("shared");
    let replacement = temp.path().join("replacement");
    let direct_parent = temp.path().join("direct-compositions");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&direct_parent)
        .unwrap();
    std::fs::create_dir(&git).unwrap();
    std::fs::create_dir(&shared).unwrap();
    std::fs::create_dir(&replacement).unwrap();
    let git = std::fs::canonicalize(git).unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q", "-b", "main"])
        .arg(&git)
        .status()
        .unwrap()
        .success());
    std::fs::write(git.join("keep"), "git-content").unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["add", "keep"])
        .current_dir(&git)
        .status()
        .unwrap()
        .success());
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
    #[cfg(target_os = "linux")]
    std::fs::write(
        shared.join("qualification-runtime-patch"),
        "shared-runtime-patch-before",
    )
    .unwrap();
    std::fs::write(replacement.join("keep"), "replacement-content").unwrap();
    let source_identity_before = crate::project_root_observation::checkout_identity(&git).unwrap();
    let source_head = phoenix_core::git::test_command(&[])
        .args(["rev-parse", "HEAD"])
        .current_dir(&git)
        .output()
        .unwrap();
    assert!(source_head.status.success());
    let source_pin = String::from_utf8(source_head.stdout).unwrap();
    let shared_metadata_before = std::fs::metadata(&shared).unwrap();
    let shared_identity_before = (shared_metadata_before.dev(), shared_metadata_before.ino());
    let worktrees_before = phoenix_core::git::test_command(&[])
        .args(["worktree", "list", "--porcelain", "-z"])
        .current_dir(&git)
        .output()
        .unwrap();
    assert!(worktrees_before.status.success());
    let initial_worktrees: Vec<_> = worktrees_before
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|field| field.strip_prefix(b"worktree "))
        .map(|path| std::fs::canonicalize(std::ffi::OsStr::from_bytes(path)).unwrap())
        .collect();
    assert_eq!(initial_worktrees, vec![git.clone()]);
    let branch_refs = |checkout: &std::path::Path| {
        let output = phoenix_core::git::test_command(&[])
            .args([
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
            ])
            .current_dir(checkout)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let initial_branches = branch_refs(&git);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(git.join(".phoenix"))
            .unwrap();
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(git.join(".phoenix/worktrees"))
            .unwrap();
        std::fs::write(git.join(".git/info/exclude"), b"/.phoenix/\n").unwrap();
    }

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
    #[cfg(target_os = "linux")]
    let db = db
        .with_qualification_composition_parent(&direct_parent)
        .unwrap();
    let mut state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        std::sync::Arc::new(PrivateBrowserLlm::default()),
    );
    crate::api::federation::gate::enable_test_federation(&mut state);
    let (production_router, inventory) = super::create_router_with_inventory(state.clone());
    for path in inventory.owner_layer.iter().chain(&inventory.peer_layer) {
        assert!(!path.starts_with("/api/test/projects"));
        assert!(!path.starts_with("/api/private/projects"));
        assert!(!(path.starts_with("/api/") && path.contains("{*")));
    }
    let private_path = format!("/api/private/projects/{}/members", uuid::Uuid::new_v4());
    let absent_private = production_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(&private_path)
                .header(
                    "authorization",
                    format!(
                        "Bearer {}",
                        crate::api::federation::gate::TEST_OWNER_PASSWORD
                    ),
                )
                .header("content-type", "application/json")
                .body(axum::body::Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(absent_private.status(), StatusCode::NOT_FOUND);
    let anonymous_private = production_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(&private_path)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anonymous_private.status(), StatusCode::UNAUTHORIZED);
    let unauthenticated_peer = production_router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/federation/peer/query-database")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthenticated_peer.status(), StatusCode::UNAUTHORIZED);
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
    let app = project_fixture_router(
        &state,
        workspace,
        EditTasks::default(),
        direct_parent.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown, stop) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = stop.await;
        })
        .await
        .unwrap();
    });
    let base = format!("http://{addr}");
    let response = reqwest::get(format!("{base}/api/test/projects/capability"))
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
    let private_request_id = uuid::Uuid::new_v4().to_string();
    let private_url = format!("{base}{private_path}");
    let private_body = json!({"requestId": private_request_id, "workspace": "use_this_checkout", "objective": "test"});
    let anonymous = reqwest::Client::new()
        .post(&private_url)
        .json(&private_body)
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), reqwest::StatusCode::UNAUTHORIZED);
    let rejected_origin = reqwest::Client::new()
        .post(&private_url)
        .bearer_auth(crate::api::federation::gate::TEST_OWNER_PASSWORD)
        .header("origin", "https://untrusted.example")
        .json(&private_body)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected_origin.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(db
        .get_product_creation_job(&private_request_id)
        .await
        .unwrap()
        .is_none());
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
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut child = output;
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let mut marker_line = String::new();
    let n = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(600),
        stdout.read_line(&mut marker_line),
    )
    .await
    .expect("B acceptance barrier timed out")
    .unwrap();
    assert!(
        n > 0 && marker_line.len() < 4096,
        "missing or oversized B acceptance marker"
    );
    let marker: serde_json::Value =
        serde_json::from_str(&marker_line).expect("B acceptance marker JSON");
    assert_eq!(marker["phase"], "b-accepted");
    let request_id = marker["requestId"]
        .as_str()
        .expect("B request ID")
        .to_owned();
    uuid::Uuid::parse_str(&request_id).expect("B request UUID");
    assert_unclaimed_cut(&db, &request_id).await;
    let expected_job = db.get_product_creation_job(&request_id).await.unwrap();
    let expected_roots: CapturedRoots = sqlx::query_as("SELECT ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
        .bind(&request_id).fetch_all(db.pool()).await.unwrap();

    let old_runtime = std::sync::Arc::downgrade(&state.runtime);
    shutdown.send(()).expect("old server still running");
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), server)
        .await
        .expect("old server did not stop")
        .unwrap();
    drop(state);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(30), db.pool().close())
        .await
        .expect("old pool did not close");
    drop(db);
    assert!(
        old_runtime.upgrade().is_none(),
        "old runtime survived server teardown"
    );

    let db = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let db = db
        .with_qualification_composition_parent(&direct_parent)
        .unwrap();
    assert_unclaimed_cut(&db, &request_id).await;
    assert_eq!(
        db.get_product_creation_job(&request_id).await.unwrap(),
        expected_job
    );
    let reopened_roots: CapturedRoots = sqlx::query_as("SELECT ordinal, kind, location, resolved_path, checkout_identity, git_dir_identity, common_dir_identity, directory_identity FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
        .bind(&request_id).fetch_all(db.pool()).await.unwrap();
    assert_eq!(reopened_roots, expected_roots);
    drop(expected_job);
    drop(expected_roots);
    let private_provider = std::sync::Arc::new(PrivateBrowserLlm::default());
    let mut state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        private_provider.clone(),
    );
    crate::api::federation::gate::enable_test_federation(&mut state);
    let edit_tasks = EditTasks::default();
    let app = project_fixture_router(&state, workspace, edit_tasks.clone(), direct_parent.clone());
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    let (shutdown, stop) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = stop.await;
        })
        .await
        .unwrap();
    });
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"{\"phase\":\"ready\"}\n").await.unwrap();
    #[cfg(target_os = "linux")]
    let reopened_provider = std::sync::Arc::new(PrivateBrowserLlm::default());
    #[cfg(target_os = "linux")]
    let (db, state, shutdown, server, edit_tasks, direct_marker) = {
        let mut line = String::new();
        let n = phoenix_time::timer::timeout(
            std::time::Duration::from_secs(600),
            stdout.read_line(&mut line),
        )
        .await
        .expect("direct publication barrier timed out")
        .unwrap();
        assert!(
            n > 0 && line.len() < 4096,
            "missing or oversized direct publication marker"
        );
        let marker: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(marker["phase"], "direct-published");
        let direct_request = marker["requestId"].as_str().unwrap();
        uuid::Uuid::parse_str(direct_request).unwrap();
        let before = db
            .get_product_creation_job(direct_request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            before
                .published_product_id
                .as_ref()
                .map(ProductConversationId::as_str),
            marker["memberId"].as_str()
        );
        assert_eq!(
            before.published_conversation_id.as_deref(),
            marker["runtimeId"].as_str()
        );
        let destination = db
            .verify_published_project_workspace_for_qualification(direct_request)
            .await
            .unwrap();
        assert_eq!(
            *private_provider.objectives.lock().unwrap(),
            vec!["Project member: explain this saved workspace.".to_owned()],
            "provider must receive the submitted objective exactly once"
        );
        let private_request = marker["privateRequestId"].as_str().unwrap();
        let private_id = marker["privateRuntimeId"].as_str().unwrap();
        let private_job = db
            .get_product_creation_job(private_request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            private_job.published_conversation_id.as_deref(),
            Some(private_id)
        );
        assert_eq!(
            private_job
                .published_product_id
                .as_ref()
                .map(ProductConversationId::as_str),
            marker["privateMemberId"].as_str()
        );
        let private_workspace = db
            .verify_published_project_workspace_for_qualification(private_request)
            .await
            .unwrap();
        let private_messages = db.get_messages(private_id).await.unwrap();
        assert_eq!(private_messages.len(), 2);
        assert_eq!(private_messages[0].message_id, private_request);
        assert_eq!(
            private_messages[0].message_type,
            phoenix_core::domain::db_schema::MessageType::User
        );
        assert!(
            matches!(&private_messages[0].content, phoenix_core::domain::db_schema::MessageContent::User(user) if user.text == "Project member: explain this saved workspace.")
        );
        assert_eq!(
            private_messages[1].message_type,
            phoenix_core::domain::db_schema::MessageType::Agent
        );
        let private_handle = state
            .runtime
            .private_project_test_handle(private_id)
            .await
            .unwrap();
        assert!(state.runtime.get_or_create(private_id).await.is_err());
        state
            .runtime
            .evict_runtime(
                private_id,
                crate::runtime::EvictionReason::SteeringReconciliation,
            )
            .await;
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(60),
            private_handle.event_tx.closed(),
        )
        .await
        .expect("private runtime did not stop after eviction");
        drop(private_handle);
        let old_runtime = std::sync::Arc::downgrade(&state.runtime);
        shutdown.send(()).expect("direct server still running");
        finish_edit_fixture(server, &edit_tasks, std::time::Duration::from_secs(60))
            .await
            .unwrap();
        drop(state);
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), db.pool().close())
            .await
            .expect("direct pool did not close");
        drop(db);
        assert!(
            old_runtime.upgrade().is_none(),
            "direct runtime survived teardown"
        );
        let db = phoenix_db::Database::open(dbpath.to_str().unwrap())
            .await
            .unwrap()
            .with_qualification_composition_parent(&direct_parent)
            .unwrap();
        assert_eq!(
            db.get_product_creation_job(direct_request)
                .await
                .unwrap()
                .unwrap(),
            before
        );
        assert_eq!(
            db.verify_published_project_workspace_for_qualification(direct_request)
                .await
                .unwrap(),
            destination
        );
        assert_eq!(
            db.get_product_creation_job(private_request)
                .await
                .unwrap()
                .unwrap(),
            private_job
        );
        assert_eq!(
            db.verify_published_project_workspace_for_qualification(private_request)
                .await
                .unwrap(),
            private_workspace
        );
        assert_eq!(
            serde_json::to_value(db.get_messages(private_id).await.unwrap()).unwrap(),
            serde_json::to_value(&private_messages).unwrap()
        );
        let mut state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
            db.clone(),
            reopened_provider.clone(),
        );
        crate::api::federation::gate::enable_test_federation(&mut state);
        let edit_tasks = EditTasks::default();
        let app =
            project_fixture_router(&state, workspace, edit_tasks.clone(), direct_parent.clone());
        let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
        let (shutdown, stop) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async {
                let _ = stop.await;
            })
            .await
            .unwrap();
        });
        stdin.write_all(b"{\"phase\":\"ready\"}\n").await.unwrap();
        (db, state, shutdown, server, edit_tasks, marker)
    };
    stdin.shutdown().await.unwrap();
    drop(stdin);
    let mut result = String::new();
    let completion = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(900),
        stdout.read_to_string(&mut result),
    )
    .await;
    if !matches!(completion, Ok(Ok(_))) {
        let _ = child.start_kill();
    }
    let status =
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), child.wait()).await;
    if status.is_err() {
        let _ = child.start_kill();
        let _ =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(30), child.wait()).await;
    }
    let _ = shutdown.send(());
    let cleanup =
        finish_edit_fixture(server, &edit_tasks, std::time::Duration::from_secs(60)).await;
    assert!(
        cleanup.is_ok(),
        "qualification cleanup failed: {cleanup:?}; browser completion: {completion:?}; browser status: {status:?}"
    );
    completion.expect("browser completion timed out").unwrap();
    let status = status.expect("browser did not exit").unwrap();
    assert!(status.success(), "browser failed: {status}");
    #[cfg(target_os = "linux")]
    assert_eq!(
        reopened_provider
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "settled replay must not invoke the reopened provider"
    );
    let receipt: serde_json::Value = serde_json::from_str(&result).expect("browser receipt");
    #[cfg(target_os = "linux")]
    for (marker_key, receipt_key) in [
        ("requestId", "directRequestId"),
        ("memberId", "directMemberId"),
        ("runtimeId", "directRuntimeId"),
    ] {
        assert_eq!(direct_marker[marker_key], receipt[receipt_key]);
    }
    assert_eq!(receipt["exchangeRequestId"], request_id);
    let id = receipt["projectId"].as_str().unwrap();
    let statuses: Vec<String> = sqlx::query_scalar("SELECT j.status FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id=j.request_id WHERE p.project_id=?1 ORDER BY j.status")
        .bind(id).fetch_all(db.pool()).await.unwrap();
    assert_eq!(statuses, ["accepted", "published", "published"]);
    let rejected_name = receipt["rejectedName"].as_str().unwrap();
    assert!(db.get_project_blueprint(id).await.unwrap().is_none());
    let archived: i64 = sqlx::query_scalar("SELECT archived FROM named_projects WHERE id = ?1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(archived, 1);
    assert!(!archived_request_not_accepted(&db, id, &request_id)
        .await
        .unwrap());
    assert!(
        archived_request_not_accepted(&db, id, &uuid::Uuid::new_v4().to_string())
            .await
            .unwrap()
    );

    let first_request = receipt["firstExchangeRequestId"].as_str().unwrap();
    let second_request = receipt["exchangeRequestId"].as_str().unwrap();
    let first_member = receipt["firstExchangeMemberId"].as_str().unwrap();
    let second_member = receipt["exchangeMemberId"].as_str().unwrap();
    let first_runtime = receipt["firstExchangeRuntimeId"].as_str().unwrap();
    let second_runtime = receipt["runtimeId"].as_str().unwrap();
    assert_ne!(first_request, second_request);
    assert_ne!(first_member, second_member);
    assert_ne!(first_runtime, second_runtime);
    let mut managed_paths = Vec::new();
    for (request, member, runtime, shared_root, message, reply) in [
        (
            first_request,
            first_member,
            first_runtime,
            &replacement,
            "firstExchangeMessageId",
            "firstExchangeAssistantMessageId",
        ),
        (
            second_request,
            second_member,
            second_runtime,
            &shared,
            "messageId",
            "assistantMessageId",
        ),
    ] {
        let capture: Vec<(String, String)> = sqlx::query_as(
            "SELECT kind, location FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal",
        ).bind(request).fetch_all(db.pool()).await.unwrap();
        assert_eq!(
            capture,
            vec![
                (
                    "git_checkout".to_string(),
                    git.to_string_lossy().into_owned()
                ),
                (
                    "directory".to_string(),
                    shared_root.to_string_lossy().into_owned()
                ),
            ]
        );
        let binding: (String, String, String) = sqlx::query_as(
            "SELECT published_product_id, published_conversation_id, status FROM product_creation_jobs WHERE request_id=?1",
        ).bind(request).fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            binding,
            (
                member.to_string(),
                runtime.to_string(),
                "published".to_string()
            )
        );
        let conversation = db.get_conversation(runtime).await.unwrap();
        assert!(!conversation.archived);
        let cwd = std::path::Path::new(&conversation.cwd);
        let managed = std::fs::canonicalize(cwd.join("0-managed")).unwrap();
        assert_ne!(managed, std::fs::canonicalize(&git).unwrap());
        let source_identity = crate::project_root_observation::checkout_identity(&git).unwrap();
        let managed_identity =
            crate::project_root_observation::checkout_identity(&managed).unwrap();
        assert_eq!(managed_identity.common_dir, source_identity.common_dir);
        assert!(phoenix_core::git::observe_linked_worktree_fingerprint(&managed).is_some());
        let pin: String = sqlx::query_scalar("SELECT exact_checkout_oid FROM product_creation_project_root_starts WHERE request_id=?1 AND ordinal=0")
            .bind(request).fetch_one(db.pool()).await.unwrap();
        let head = phoenix_core::git::test_command(&[])
            .args(["rev-parse", "HEAD"])
            .current_dir(&managed)
            .output()
            .unwrap();
        assert!(head.status.success());
        assert_eq!(String::from_utf8(head.stdout).unwrap().trim(), pin);
        let expected: &[u8] = if request == second_request {
            b"git-content-edited"
        } else {
            b"git-content"
        };
        assert!(
            std::fs::read(managed.join("keep")).unwrap() == expected,
            "managed representative contents differ"
        );
        managed_paths.push(managed);
        let reservations: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM product_creation_resource_reservations WHERE request_id=?1",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            reservations, 1,
            "exactly one managed checkout reservation after retry"
        );
        assert_eq!(
            std::fs::canonicalize(cwd.join("1-shared")).unwrap(),
            std::fs::canonicalize(shared_root).unwrap()
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM messages WHERE conversation_id=?1 AND message_id IN (?2, ?3)",
        )
        .bind(runtime)
        .bind(receipt[message].as_str().unwrap())
        .bind(receipt[reply].as_str().unwrap())
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 2);
    }
    assert_ne!(managed_paths[0], managed_paths[1]);
    let live_project = receipt["liveProjectId"].as_str().expect("live Project ID");
    #[cfg(target_os = "linux")]
    assert_retained_direct(&db, &receipt, live_project, &git, &shared).await;
    let live_request = receipt["liveRequestId"].as_str().expect("live request ID");
    let live_member = receipt["liveMemberId"].as_str().expect("live member ID");
    let live_runtime = receipt["liveRuntimeId"].as_str().expect("live runtime ID");
    assert_ne!(live_project, id);
    assert_ne!(live_request, first_request);
    assert_ne!(live_request, second_request);
    let live_capture: Vec<(String, String)> = sqlx::query_as("SELECT kind, location FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
        .bind(live_request).fetch_all(db.pool()).await.unwrap();
    assert_eq!(
        live_capture,
        vec![
            ("git_checkout".into(), git.to_string_lossy().into_owned()),
            ("directory".into(), shared.to_string_lossy().into_owned())
        ]
    );
    let live_binding: (String, String, String, String) = sqlx::query_as("SELECT p.project_id, j.published_product_id, j.published_conversation_id, j.status FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id=j.request_id WHERE j.request_id=?1")
        .bind(live_request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(
        live_binding,
        (
            live_project.into(),
            live_member.into(),
            live_runtime.into(),
            "published".into()
        )
    );
    let live_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM product_creation_projects WHERE project_id=?1")
            .bind(live_project)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        live_count,
        if cfg!(target_os = "linux") { 3 } else { 1 },
        "retained Project member count"
    );
    let live_reservations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product_creation_resource_reservations WHERE request_id=?1",
    )
    .bind(live_request)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(live_reservations, 1, "exactly one live member reservation");
    let source_reservations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product_creation_resource_reservations WHERE resource_identity=?1",
    )
    .bind(git.to_str().unwrap())
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(
        source_reservations, 0,
        "supplied source is not reserved as owned"
    );
    let live_conversation = db.get_conversation(live_runtime).await.unwrap();
    assert!(!live_conversation.archived);
    let live_cwd = std::path::Path::new(&live_conversation.cwd);
    let live_managed = std::fs::canonicalize(live_cwd.join("0-managed")).unwrap();
    let live_shared = live_cwd.join("1-shared");
    assert_ne!(live_managed, git);
    assert!(!managed_paths.contains(&live_managed));
    let live_identity = crate::project_root_observation::checkout_identity(&live_managed).unwrap();
    assert!(
        live_identity.common_dir == source_identity_before.common_dir,
        "live checkout repository differs"
    );
    let registration = phoenix_core::git::observe_linked_worktree_fingerprint(&live_managed)
        .expect("live checkout registration");
    let owned: (String, String, String, String, String, String) = sqlx::query_as(
        "SELECT r.resource_identity, e.checkout_identity, e.registration_identity, e.common_identity, s.exact_checkout_oid, prep.destination          FROM product_creation_jobs j          JOIN product_creation_projects cp ON cp.request_id=j.request_id          JOIN named_projects p ON p.id=cp.project_id AND p.archived=0          JOIN valid_project_workspace_bindings b ON b.request_id=j.request_id AND b.project_id=p.id          JOIN conversations c ON c.id=j.published_conversation_id AND c.work_scope_id=b.work_scope_id AND c.archived=0          JOIN product_conversations pc ON pc.id=j.published_product_id AND pc.kind='ordinary' AND pc.ordinary_lifecycle='open'          JOIN product_creation_project_root_starts s ON s.request_id=j.request_id AND s.ordinal=0          JOIN product_creation_resource_reservations r ON r.id=s.reservation_id AND r.request_id=j.request_id AND r.status='present'          JOIN product_creation_project_physical_evidence e ON e.reservation_id=r.id          JOIN project_workspace_preparations prep ON prep.request_id=j.request_id AND prep.reservation_id=r.id          WHERE j.request_id=?1 AND j.status='published' AND cp.project_id=?2 AND j.published_product_id=?3 AND j.published_conversation_id=?4",
    ).bind(live_request).bind(live_project).bind(live_member).bind(live_runtime)
        .fetch_one(db.pool()).await.unwrap();
    assert!(
        std::fs::canonicalize(&owned.0).unwrap() == live_managed,
        "reservation destination differs"
    );
    assert!(
        owned.1 == live_identity.checkout,
        "owned checkout identity differs"
    );
    assert!(
        owned.2 == format!("{}:{registration}", live_identity.git_dir),
        "owned registration identity differs"
    );
    assert!(
        owned.3 == live_identity.common_dir,
        "owned common directory identity differs"
    );
    assert!(
        std::fs::canonicalize(&owned.5).unwrap() == std::fs::canonicalize(live_cwd).unwrap(),
        "published workspace destination differs"
    );
    assert!(
        owned.4 == source_pin.trim(),
        "live checkout selected a different source revision"
    );
    let live_head = phoenix_core::git::test_command(&[])
        .args(["rev-parse", "HEAD"])
        .current_dir(&live_managed)
        .output()
        .unwrap();
    assert!(live_head.status.success());
    assert!(
        String::from_utf8(live_head.stdout).unwrap().trim() == owned.4,
        "live checkout pin differs"
    );
    assert!(
        std::fs::read(live_managed.join("keep")).unwrap() == b"git-content",
        "live checkout representative contents differ"
    );
    assert_eq!(
        std::fs::canonicalize(&live_shared).unwrap(),
        std::fs::canonicalize(&shared).unwrap()
    );
    let mut source_probe = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(shared.join("qualification-source-probe"))
        .unwrap();
    std::io::Write::write_all(&mut source_probe, b"source-to-exposure").unwrap();
    assert!(
        std::fs::read(live_shared.join("qualification-source-probe")).unwrap()
            == b"source-to-exposure",
        "shared source write was not visible in workspace"
    );
    let mut exposed_probe = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(live_shared.join("qualification-exposure-probe"))
        .unwrap();
    std::io::Write::write_all(&mut exposed_probe, b"exposure-to-source").unwrap();
    assert!(
        std::fs::read(shared.join("qualification-exposure-probe")).unwrap()
            == b"exposure-to-source",
        "workspace write was not visible in shared source"
    );
    let shared_after = std::fs::metadata(&shared).unwrap();
    assert_eq!(
        (shared_after.dev(), shared_after.ino()),
        shared_identity_before
    );
    assert_eq!(
        crate::project_root_observation::checkout_identity(&git).unwrap(),
        source_identity_before
    );
    managed_paths.push(live_managed);
    let worktrees_after = phoenix_core::git::test_command(&[])
        .args(["worktree", "list", "--porcelain", "-z"])
        .current_dir(&git)
        .output()
        .unwrap();
    assert!(worktrees_after.status.success());
    let mut actual_worktrees: Vec<_> = worktrees_after
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|field| field.strip_prefix(b"worktree "))
        .map(|path| std::fs::canonicalize(std::ffi::OsStr::from_bytes(path)).unwrap())
        .collect();
    let mut expected_worktrees = initial_worktrees;
    expected_worktrees.extend(managed_paths.iter().cloned());
    actual_worktrees.sort();
    expected_worktrees.sort();
    assert!(
        actual_worktrees == expected_worktrees,
        "no unexpected worktrees"
    );
    let mut expected_branches = initial_branches
        .iter()
        .map(|entry| entry.split_once(' ').unwrap().0.to_owned())
        .collect::<Vec<_>>();
    for path in &managed_paths {
        let branch = phoenix_core::git::test_command(&[])
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .current_dir(path)
            .output()
            .unwrap();
        if branch.status.success() {
            expected_branches.push(String::from_utf8(branch.stdout).unwrap().trim().to_owned());
        } else {
            assert_eq!(branch.status.code(), Some(1));
        }
    }
    expected_branches.sort();
    expected_branches.dedup();
    let actual_branch_values = branch_refs(&git);
    for entry in &initial_branches {
        assert!(
            actual_branch_values.contains(entry),
            "existing branch ref changed: {entry}"
        );
    }
    let mut actual_branches = actual_branch_values
        .iter()
        .map(|entry| entry.split_once(' ').unwrap().0.to_owned())
        .collect::<Vec<_>>();
    actual_branches.sort();
    assert_eq!(
        actual_branches, expected_branches,
        "no unexpected branch refs"
    );
    assert!(
        std::fs::read(git.join("keep")).unwrap() == b"git-content",
        "source representative contents differ"
    );
    assert!(
        std::fs::read(shared.join("keep")).unwrap() == b"shared-content",
        "shared representative contents differ"
    );
    assert!(
        std::fs::read(replacement.join("keep")).unwrap() == b"replacement-content",
        "replacement representative contents differ"
    );
    #[cfg(target_os = "linux")]
    {
        let edit = &receipt["sharedEdit"];
        assert_eq!(edit["runtimeId"], live_runtime);
        assert_eq!(edit["toolUseId"], FixtureEdit::Shared.tool_id());
        let messages = db.get_messages(live_runtime).await.unwrap();
        let input = messages
            .iter()
            .position(|m| m.message_id == edit["messageId"].as_str().unwrap())
            .unwrap();
        let appended = &messages[input..];
        assert_eq!(appended.len(), 4);
        assert!(
            matches!(&appended[1].content, phoenix_core::domain::db_schema::MessageContent::Agent(blocks)
            if blocks.iter().any(|block| matches!(block, phoenix_core::domain::llm_types::ContentBlock::ToolUse { id, name, input }
                if id == FixtureEdit::Shared.tool_id() && name == "patch" && input["path"] == FixtureEdit::Shared.path())))
        );
        assert_eq!(
            appended[2].message_id,
            edit["toolMessageId"].as_str().unwrap()
        );
        assert!(
            matches!(&appended[2].content, phoenix_core::domain::db_schema::MessageContent::Tool(result)
            if result.tool_use_id == FixtureEdit::Shared.tool_id() && !result.is_error && result.content().contains(FixtureEdit::Shared.after()))
        );
        assert_eq!(
            appended[3].message_id,
            edit["assistantMessageId"].as_str().unwrap()
        );
    }
    let edit = &receipt["managedEdit"];
    assert_eq!(edit["runtimeId"], second_runtime);
    assert_eq!(edit["toolUseId"], EDIT_TOOL_ID);
    let messages = db.get_messages(second_runtime).await.unwrap();
    let input = messages
        .iter()
        .position(|message| message.message_id == edit["messageId"].as_str().unwrap())
        .unwrap();
    let appended = &messages[input..];
    assert_eq!(appended.len(), 4);
    assert!(
        matches!(&appended[1].content, phoenix_core::domain::db_schema::MessageContent::Agent(blocks)
        if blocks.iter().any(|block| matches!(block, phoenix_core::domain::llm_types::ContentBlock::ToolUse { id, name, input }
            if id == EDIT_TOOL_ID && name == "patch" && input["path"] == "0-managed/keep")))
    );
    assert_eq!(
        appended[2].message_id,
        edit["toolMessageId"].as_str().unwrap()
    );
    assert!(
        matches!(&appended[2].content, phoenix_core::domain::db_schema::MessageContent::Tool(result)
        if result.tool_use_id == EDIT_TOOL_ID && !result.is_error && result.content().contains("git-content-edited"))
    );
    assert_eq!(
        appended[3].message_id,
        edit["assistantMessageId"].as_str().unwrap()
    );
    let refused: i64 =
        sqlx::query_scalar("SELECT count(*) FROM product_creation_jobs WHERE request_id=?1")
            .bind(receipt["archivedAttemptRequestId"].as_str().unwrap())
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        refused, 0,
        "archived Project must not accept the attempted request"
    );
    #[cfg(target_os = "linux")]
    {
        let request = receipt["archivedUncertainRequestId"].as_str().unwrap();
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM product_creation_jobs WHERE request_id=?1), \
             (SELECT count(*) FROM product_creation_projects WHERE request_id=?1)",
        )
        .bind(request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            counts,
            (0, 0),
            "refused uncertain request must not have a job or capture"
        );
    }
    let accepted_members: i64 =
        sqlx::query_scalar("SELECT count(*) FROM product_creation_projects WHERE project_id=?1")
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        accepted_members, 3,
        "archive did not accept a further member"
    );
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
    let lease_project = uuid::Uuid::new_v4().to_string();
    let lease_request = uuid::Uuid::new_v4().to_string();
    db.insert_project_blueprint(
        &lease_project,
        "lease-loss",
        &[
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: git.to_string_lossy().into_owned(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: replacement.to_string_lossy().into_owned(),
            },
        ],
    )
    .await
    .unwrap();
    let _ = accept_member(
        State(state.clone()),
        Path(lease_project.clone()),
        Json(MemberInput {
            request_id: lease_request.clone(),
            workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
            objective: None,
        }),
    )
    .await
    .unwrap();
    let cancelled_exchange = uuid::Uuid::new_v4().to_string();
    let _ = accept_member(
        State(state.clone()),
        Path(lease_project.clone()),
        Json(MemberInput {
            request_id: cancelled_exchange.clone(),
            workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
            objective: None,
        }),
    )
    .await
    .unwrap();
    let cancel_claim =
        prepare_exchange_member_with_parents(&state, &lease_project, &cancelled_exchange, None)
            .await
            .unwrap();
    let cancel_gate = std::sync::Arc::new(QualificationGate::default());
    let cancel_state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        std::sync::Arc::new(ProjectQualificationLlm {
            allow_any_objective: false,
            gate: Some(cancel_gate.clone()),
        }),
    );
    let finalized = crate::runtime::creation_worker::stage_project_qualification_objective(
        &cancel_state.runtime,
        &cancel_claim,
    )
    .await
    .unwrap();
    let (_, private) = Box::pin(
        cancel_state
            .runtime
            .wake_published_project_qualification(finalized),
    )
    .await
    .unwrap();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(60),
        cancel_gate.entered.notified(),
    )
    .await
    .expect("cancel provider entered");
    let error = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(60),
        finish_qualification_check(
            private,
            Err(fixture_error(StatusCode::CONFLICT, "injected failure")),
        ),
    )
    .await
    .expect("failure cleanup completed")
    .err()
    .expect("injected failure propagated");
    assert_eq!(error.0, StatusCode::CONFLICT);
    phoenix_time::timer::timeout(
        std::time::Duration::ZERO,
        cancel_gate.provider_dropped.notified(),
    )
    .await
    .expect("provider task was terminated");
    let cancelled_runtime_id = cancel_claim
        .job
        .published_conversation_id
        .as_deref()
        .unwrap();
    let cancelled_messages = db.get_messages(cancelled_runtime_id).await.unwrap();
    assert!(
        !cancelled_messages
            .iter()
            .any(|message| message.message_type
                == phoenix_core::domain::db_schema::MessageType::Agent)
    );
    assert!(cancel_state
        .runtime
        .try_get_handle(cancelled_runtime_id)
        .await
        .is_none());

    let lease_now = phoenix_time::utc_now();
    let lease_claim = db
        .claim_project_product_creation(
            &lease_request,
            "lease-test",
            "lease-token",
            lease_now,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    let start = crate::runtime::creation_worker::prepare_project_root_start(&db, &lease_claim, 0)
        .await
        .unwrap();
    let (checkout, git_dir, common_dir): (String, String, String) = sqlx::query_as("SELECT checkout_identity, git_dir_identity, common_dir_identity FROM product_creation_project_roots WHERE request_id=?1 AND ordinal=0").bind(&lease_request).fetch_one(db.pool()).await.unwrap();
    let source_identity = crate::project_root_observation::CheckoutIdentity {
        checkout,
        git_dir,
        common_dir,
    };
    let parents = FixtureParents {
        private: fixture_dir_identity(&git.join(".phoenix")).unwrap(),
        worktrees: fixture_dir_identity(&git.join(".phoenix/worktrees")).unwrap(),
        private_path: git.join(".phoenix"),
    };
    assert!(db
        .admit_project_creation_effect(&lease_request, 0, &lease_claim.claim, "lease-effect")
        .await
        .unwrap());
    let evidence = fixture_materialize(
        &git,
        std::path::Path::new(&start.2),
        &start.0,
        "lease-owned",
        &source_identity,
        &parents,
    )
    .unwrap();
    let physical = phoenix_db::ProjectCreationPhysicalEvidence {
        ownership_token: "lease-owned",
        exact_checkout_oid: &start.0,
        checkout_identity: &evidence.checkout,
        registration_identity: &evidence.registration,
        common_identity: &evidence.common,
    };
    assert!(db
        .settle_project_creation_effect(
            &lease_request,
            0,
            &lease_claim.claim,
            "lease-effect",
            &physical
        )
        .await
        .unwrap());
    let lease_destination = git
        .join(".phoenix/compositions")
        .join(lease_claim.job.product_conversation_id.as_str());
    let result = db
        .test_prepare_project_workspace_after_compose(
            &lease_request,
            &lease_claim.claim,
            &lease_destination,
            || db.test_set_product_creation_now(lease_now + chrono::Duration::minutes(11)),
        )
        .await;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("preparation claim lost"));
    assert!(lease_destination.is_dir());
    let stored: (Option<String>, i64) = sqlx::query_as("SELECT directory_identity, (SELECT count(*) FROM project_workspace_preparation_roots r WHERE r.request_id=p.request_id) FROM project_workspace_preparations p WHERE request_id=?1").bind(&lease_request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(stored, (None, 0));
    assert!(db
        .prepare_project_workspace(&lease_request, &lease_claim.claim, &lease_destination)
        .await
        .is_err());
    assert!(lease_destination.is_dir());
    db.test_set_product_creation_now(phoenix_time::utc_now());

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
    let root_update_trigger: String = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='project_capture_roots_immutable_update'")
        .fetch_one(db.pool()).await.unwrap();
    sqlx::query("DROP TRIGGER project_capture_roots_immutable_update")
        .execute(db.pool())
        .await
        .unwrap();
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
    sqlx::query(sqlx::AssertSqlSafe(root_update_trigger.replacen(
        "CREATE TRIGGER ",
        "CREATE TRIGGER IF NOT EXISTS ",
        1,
    )))
    .execute(db.pool())
    .await
    .unwrap();
    let restored_trigger: String = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='project_capture_roots_immutable_update'")
        .fetch_one(db.pool()).await.unwrap();
    assert_eq!(restored_trigger, root_update_trigger);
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
    assert!(!db
        .schedule_product_creation_retry(
            request_id,
            &replacement_claim.claim,
            "must remain admitted",
            deadline + chrono::Duration::seconds(601)
        )
        .await
        .unwrap());
    assert!(!db
        .mark_product_creation_cleanup_ambiguous(
            request_id,
            &replacement_claim.claim,
            "must remain admitted",
            deadline + chrono::Duration::seconds(601)
        )
        .await
        .unwrap());
    let winner = if first {
        "first-effect"
    } else {
        "second-effect"
    };
    assert!(!db
        .complete_project_creation_no_effect(request_id, 0, &replacement_claim.claim, "wrong")
        .await
        .unwrap());
    let original_request_id = request_id.to_owned();
    let accepted_identity = crate::project_root_observation::CheckoutIdentity {
        checkout: identities.0.clone(),
        git_dir: identities.1.clone(),
        common_dir: identities.2.clone(),
    };
    let destination = std::path::Path::new(&retried.2);
    let saved = git.with_extension("post-admission-saved");
    std::fs::rename(&git, &saved).unwrap();
    std::fs::create_dir(&git).unwrap();
    assert!(fixture_materialize(
        &git,
        destination,
        &retried.0,
        "foreign",
        &accepted_identity,
        &parents
    )
    .is_err());
    assert_eq!(std::fs::read_dir(&git).unwrap().count(), 0);
    std::fs::remove_dir(&git).unwrap();
    std::fs::rename(saved, &git).unwrap();
    let private_parent = git.join(".phoenix/worktrees");
    let saved_parent = git.join(".phoenix/worktrees-saved");
    let foreign_parent = temp.path().join("foreign-parent");
    std::fs::create_dir(&foreign_parent).unwrap();
    std::fs::write(foreign_parent.join("sentinel"), b"intact").unwrap();
    std::fs::rename(&private_parent, &saved_parent).unwrap();
    std::os::unix::fs::symlink(&foreign_parent, &private_parent).unwrap();
    assert!(fixture_materialize(
        &git,
        destination,
        &retried.0,
        "foreign",
        &accepted_identity,
        &parents
    )
    .is_err());
    assert_eq!(
        std::fs::read(foreign_parent.join("sentinel")).unwrap(),
        b"intact"
    );
    std::fs::remove_file(&private_parent).unwrap();
    std::fs::create_dir(&private_parent).unwrap();
    std::fs::write(private_parent.join("sentinel"), b"intact").unwrap();
    assert!(fixture_materialize(
        &git,
        destination,
        &retried.0,
        "foreign",
        &accepted_identity,
        &parents
    )
    .is_err());
    assert_eq!(
        std::fs::read(private_parent.join("sentinel")).unwrap(),
        b"intact"
    );
    std::fs::remove_file(private_parent.join("sentinel")).unwrap();
    std::fs::remove_dir(&private_parent).unwrap();
    std::fs::rename(saved_parent, private_parent).unwrap();
    std::fs::create_dir(destination).unwrap();
    assert!(fixture_materialize(
        &git,
        destination,
        &retried.0,
        "foreign",
        &accepted_identity,
        &parents
    )
    .is_err());
    assert_eq!(std::fs::read_dir(destination).unwrap().count(), 0);
    std::fs::write(destination.join("sentinel"), b"intact").unwrap();
    assert!(fixture_materialize(
        &git,
        destination,
        &retried.0,
        "foreign",
        &accepted_identity,
        &parents
    )
    .is_err());
    assert_eq!(
        std::fs::read(destination.join("sentinel")).unwrap(),
        b"intact"
    );
    std::fs::remove_file(destination.join("sentinel")).unwrap();
    std::fs::remove_dir(destination).unwrap();
    let evidence = fixture_materialize(
        &git,
        std::path::Path::new(&retried.2),
        &retried.0,
        "fixture-owned",
        &accepted_identity,
        &parents,
    )
    .expect("materialize admitted checkout");
    let physical = phoenix_db::ProjectCreationPhysicalEvidence {
        ownership_token: "fixture-owned",
        exact_checkout_oid: &retried.0,
        checkout_identity: &evidence.checkout,
        registration_identity: &evidence.registration,
        common_identity: &evidence.common,
    };
    assert!(!db
        .settle_project_creation_effect(request_id, 0, &replacement_claim.claim, "wrong", &physical)
        .await
        .unwrap());
    assert!(db
        .settle_project_creation_effect(request_id, 0, &replacement_claim.claim, winner, &physical)
        .await
        .unwrap());
    assert_eq!(
        db.get_product_creation_job(request_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "claimed"
    );
    let reservations = db
        .get_product_creation_resource_reservations(request_id)
        .await
        .unwrap();
    assert_eq!(reservations[0].status, "present");
    assert!(!db
        .reset_product_creation_resource_after_cleanup(
            request_id,
            &replacement_claim.claim,
            &retried.2,
            deadline + chrono::Duration::seconds(601)
        )
        .await
        .unwrap());

    assert!(!db
        .reserve_product_creation_resource(
            "rebind",
            request_id,
            &replacement_claim.claim,
            "foreign",
            &retried.2,
            deadline + chrono::Duration::seconds(601)
        )
        .await
        .unwrap());
    assert!(!db
        .schedule_product_creation_retry(
            request_id,
            &replacement_claim.claim,
            "retry",
            deadline + chrono::Duration::seconds(601)
        )
        .await
        .unwrap());
    assert!(db
        .claim_project_product_creation(
            request_id,
            "later",
            "later",
            deadline + chrono::Duration::seconds(1202),
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());

    assert_eq!(
        reservations[0].ownership_token.as_deref(),
        Some("fixture-owned")
    );
    let recorded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM product_creation_project_physical_evidence WHERE reservation_id = ?1",
    )
    .bind(&reservations[0].id)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(recorded, 1);
    let stored: (String, String, String) = sqlx::query_as("SELECT checkout_identity, registration_identity, common_identity FROM product_creation_project_physical_evidence WHERE reservation_id = ?1")
        .bind(&reservations[0].id).fetch_one(db.pool()).await.unwrap();
    assert_eq!(
        stored,
        (
            evidence.checkout.clone(),
            evidence.registration.clone(),
            evidence.common.clone()
        )
    );

    let compositions = git.join(".phoenix/compositions");
    std::fs::create_dir_all(&compositions).unwrap();
    std::fs::set_permissions(git.join(".phoenix"), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&compositions, std::fs::Permissions::from_mode(0o700)).unwrap();
    let composed = compositions.join(&product_id);
    let original_claim = replacement_claim.claim.clone();
    assert!(db
        .prepare_project_workspace(request_id, &claimed.claim, &composed)
        .await
        .is_err());
    assert!(!composed.exists());
    let displaced_source_before = git.with_file_name("saved-source-before-preparation");
    std::fs::rename(&git, &displaced_source_before).unwrap();
    std::fs::create_dir(&git).unwrap();
    std::fs::write(git.join("sentinel"), b"untouched").unwrap();
    assert!(db
        .prepare_project_workspace(request_id, &original_claim, &composed)
        .await
        .is_err());
    assert_eq!(std::fs::read(git.join("sentinel")).unwrap(), b"untouched");
    assert!(!composed.exists());
    std::fs::remove_file(git.join("sentinel")).unwrap();
    std::fs::remove_dir(&git).unwrap();
    std::fs::rename(&displaced_source_before, &git).unwrap();
    let shared_identity: String = sqlx::query_scalar("SELECT directory_identity FROM product_creation_project_roots WHERE request_id=?1 AND ordinal=1")
        .bind(request_id).fetch_one(db.pool()).await.unwrap();
    let root_update_trigger: String = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='project_capture_roots_immutable_update'")
        .fetch_one(db.pool()).await.unwrap();
    sqlx::query("DROP TRIGGER project_capture_roots_immutable_update")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE product_creation_project_roots SET directory_identity=NULL WHERE request_id=?1 AND ordinal=1")
        .bind(request_id).execute(db.pool()).await.unwrap();
    assert!(db
        .prepare_project_workspace(request_id, &original_claim, &composed)
        .await
        .is_err());
    assert!(!composed.exists());
    sqlx::query("UPDATE product_creation_project_roots SET directory_identity=?2 WHERE request_id=?1 AND ordinal=1")
        .bind(request_id).bind(&shared_identity).execute(db.pool()).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(root_update_trigger.replacen(
        "CREATE TRIGGER ",
        "CREATE TRIGGER IF NOT EXISTS ",
        1,
    )))
    .execute(db.pool())
    .await
    .unwrap();
    let restored_trigger: String = sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='project_capture_roots_immutable_update'")
        .fetch_one(db.pool()).await.unwrap();
    assert_eq!(restored_trigger, root_update_trigger);
    let displaced_shared = replacement.with_file_name("saved-shared-before-preparation");
    std::fs::rename(&replacement, &displaced_shared).unwrap();
    std::fs::create_dir(&replacement).unwrap();
    std::fs::write(replacement.join("sentinel"), b"untouched").unwrap();
    assert!(db
        .prepare_project_workspace(request_id, &original_claim, &composed)
        .await
        .is_err());
    assert!(!composed.exists());
    assert_eq!(
        std::fs::read(replacement.join("sentinel")).unwrap(),
        b"untouched"
    );
    std::fs::remove_file(replacement.join("sentinel")).unwrap();
    std::fs::remove_dir(&replacement).unwrap();
    std::fs::rename(&displaced_shared, &replacement).unwrap();
    let saved_pin = retried.0.clone();
    let managed = std::path::PathBuf::from(&retried.2);
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "-q", "-b", "fixture-pin", &saved_pin])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    assert!(db
        .prepare_project_workspace(request_id, &original_claim, &composed)
        .await
        .unwrap_err()
        .to_string()
        .contains("managed checkout HEAD changed"));
    assert!(!composed.exists());
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "--detach", "-q", "main"])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    assert!(db
        .prepare_project_workspace(request_id, &original_claim, &composed)
        .await
        .unwrap_err()
        .to_string()
        .contains("managed checkout HEAD changed"));
    assert!(!composed.exists());
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "--detach", "-q", &saved_pin])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    db.prepare_project_workspace(request_id, &original_claim, &composed)
        .await
        .unwrap();
    assert_eq!(
        db.read_prepared_project_workspace(request_id, &original_claim)
            .await
            .unwrap(),
        composed.to_str().unwrap()
    );
    assert!(db
        .prepare_project_workspace(request_id, &original_claim, &composed)
        .await
        .is_err());
    let access = std::process::Command::new("sh")
        .args(["-c", "cat 0-managed/keep; printf ':'; cat 1-shared/keep"])
        .current_dir(&composed)
        .output()
        .unwrap();
    assert!(access.status.success());
    assert_eq!(access.stdout, b"git-content:replacement-content");

    let control_project = uuid::Uuid::new_v4().to_string();
    let control_request = uuid::Uuid::new_v4().to_string();
    db.insert_project_blueprint(
        &control_project,
        "control",
        &[
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: git.to_string_lossy().into_owned(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: shared.to_string_lossy().into_owned(),
            },
        ],
    )
    .await
    .unwrap();
    let cancelled_request = uuid::Uuid::new_v4().to_string();
    let (status, Json(receipt)) = accept_member(
        State(state.clone()),
        Path(control_project.clone()),
        Json(MemberInput {
            request_id: cancelled_request.clone(),
            workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
            objective: None,
        }),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(receipt["requestId"], cancelled_request);
    let cancelled_claim = db
        .claim_project_product_creation(
            &cancelled_request,
            "cancel-worker",
            "cancel-claim",
            deadline,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    let cancelled_start =
        crate::runtime::creation_worker::prepare_project_root_start(&db, &cancelled_claim, 0)
            .await
            .unwrap();
    assert!(db
        .admit_project_creation_effect(
            &cancelled_request,
            0,
            &cancelled_claim.claim,
            "cancel-effect"
        )
        .await
        .unwrap());
    let cancelled_evidence = fixture_materialize(
        &git,
        std::path::Path::new(&cancelled_start.2),
        &cancelled_start.0,
        "cancel-owned",
        &accepted_identity,
        &parents,
    )
    .unwrap();
    assert!(db
        .cancel_product_creation(
            &cancelled_request,
            deadline + chrono::Duration::seconds(601)
        )
        .await
        .unwrap());
    let cancelled_physical = phoenix_db::ProjectCreationPhysicalEvidence {
        ownership_token: "cancel-owned",
        exact_checkout_oid: &cancelled_start.0,
        checkout_identity: &cancelled_evidence.checkout,
        registration_identity: &cancelled_evidence.registration,
        common_identity: &cancelled_evidence.common,
    };
    assert!(db
        .settle_project_creation_effect(
            &cancelled_request,
            0,
            &cancelled_claim.claim,
            "cancel-effect",
            &cancelled_physical
        )
        .await
        .unwrap());
    assert_eq!(
        db.get_product_creation_job(&cancelled_request)
            .await
            .unwrap()
            .unwrap()
            .status,
        "cancelling"
    );
    let cancelled_reservations = db
        .get_product_creation_resource_reservations(&cancelled_request)
        .await
        .unwrap();
    assert_eq!(cancelled_reservations[0].status, "cleanup_required");
    assert!(!db
        .reset_product_creation_resource_after_cleanup(
            &cancelled_request,
            &cancelled_claim.claim,
            &cancelled_start.2,
            deadline
        )
        .await
        .unwrap());
    assert!(db
        .claim_next_product_creation_cleanup(
            "blocked",
            "blocked",
            deadline + chrono::Duration::seconds(602),
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());

    assert_eq!(
        cancelled_reservations[0].ownership_token.as_deref(),
        Some("cancel-owned")
    );
    let (status, Json(receipt)) = accept_member(
        State(state.clone()),
        Path(control_project),
        Json(MemberInput {
            request_id: control_request.clone(),
            workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
            objective: None,
        }),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(receipt["requestId"], control_request);
    let request_id = control_request.as_str();
    let replacement_claim = db
        .claim_project_product_creation(
            request_id,
            "control-worker",
            "control-claim",
            deadline,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    let retried =
        crate::runtime::creation_worker::prepare_project_root_start(&db, &replacement_claim, 0)
            .await
            .unwrap();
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
    let ordinary_claim = db
        .claim_product_creation(
            "single-root-control",
            "ordinary-worker",
            "ordinary-token",
            deadline,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .expect("ordinary control claim");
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
    let mut shared_entries: Vec<_> = std::fs::read_dir(&shared)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    shared_entries.sort();
    let mut expected_shared = vec![
        std::ffi::OsString::from("keep"),
        std::ffi::OsString::from("qualification-exposure-probe"),
        std::ffi::OsString::from("qualification-source-probe"),
    ];
    #[cfg(target_os = "linux")]
    expected_shared.extend(
        [
            "direct-from-origin",
            "direct-from-view",
            "qualification-runtime-patch",
        ]
        .map(std::ffi::OsString::from),
    );
    expected_shared.sort();
    assert_eq!(
        shared_entries, expected_shared,
        "shared directory inventory differs"
    );
    assert!(
        std::fs::read(shared.join("qualification-source-probe")).unwrap() == b"source-to-exposure",
        "source probe changed"
    );
    assert!(
        std::fs::read(shared.join("qualification-exposure-probe")).unwrap()
            == b"exposure-to-source",
        "exposure probe changed"
    );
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
    #[cfg(target_os = "linux")]
    {
        let mut expected = before.stdout.clone();
        expected.extend_from_slice(b"?? from-origin\n?? from-view\n");
        assert_eq!(expected, after.stdout);
    }
    #[cfg(not(target_os = "linux"))]
    assert_eq!(before.stdout, after.stdout);
    reopened.pool().close().await;
    db.pool().close().await;
    drop(reopened);
    drop(db);
    let restarted = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    let physical_count: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = ?1")
        .bind(&original_request_id).fetch_one(restarted.pool()).await.unwrap();
    assert_eq!(physical_count, 1);
    let persisted_physical: (String, String, String) = sqlx::query_as("SELECT e.checkout_identity, e.registration_identity, e.common_identity FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = ?1")
        .bind(&original_request_id).fetch_one(restarted.pool()).await.unwrap();
    assert_eq!(
        persisted_physical,
        (evidence.checkout, evidence.registration, evidence.common)
    );

    assert_eq!(
        restarted
            .read_prepared_project_workspace(&original_request_id, &original_claim)
            .await
            .unwrap(),
        composed.to_str().unwrap()
    );
    let reopened_access = std::process::Command::new("sh")
        .args(["-c", "cat 0-managed/keep; printf ':'; cat 1-shared/keep"])
        .current_dir(&composed)
        .output()
        .unwrap();
    assert!(reopened_access.status.success());
    assert_eq!(reopened_access.stdout, b"git-content:replacement-content");
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "-q", "fixture-pin"])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_err());
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "--detach", "-q", "main"])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_err());
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "--detach", "-q", &saved_pin])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_ok());
    let parent = composed.parent().unwrap();
    let displaced_parent = parent.with_file_name("saved-compositions");
    std::fs::rename(parent, &displaced_parent).unwrap();
    std::fs::create_dir(parent).unwrap();
    std::fs::write(parent.join("sentinel"), b"untouched").unwrap();
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_err());
    assert_eq!(
        std::fs::read(parent.join("sentinel")).unwrap(),
        b"untouched"
    );
    std::fs::remove_file(parent.join("sentinel")).unwrap();
    std::fs::remove_dir(parent).unwrap();
    std::fs::rename(&displaced_parent, parent).unwrap();
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_ok());
    let source = std::fs::canonicalize(&git).unwrap();
    let displaced_source = source.with_file_name("saved-source-checkout");
    std::fs::rename(&source, &displaced_source).unwrap();
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("sentinel"), b"untouched").unwrap();
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_err());
    assert_eq!(
        std::fs::read(source.join("sentinel")).unwrap(),
        b"untouched"
    );
    std::fs::remove_file(source.join("sentinel")).unwrap();
    std::fs::remove_dir(&source).unwrap();
    std::fs::rename(&displaced_source, &source).unwrap();
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_ok());
    let saved_root: (String, String, String) = sqlx::query_as("SELECT exposure,target_identity,link_identity FROM project_workspace_preparation_roots WHERE request_id=?1 AND ordinal=1")
        .bind(&original_request_id).fetch_one(restarted.pool()).await.unwrap();
    sqlx::query(
        "DELETE FROM project_workspace_preparation_roots WHERE request_id=?1 AND ordinal=1",
    )
    .bind(&original_request_id)
    .execute(restarted.pool())
    .await
    .unwrap();
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_err());
    sqlx::query("INSERT INTO project_workspace_preparation_roots(request_id,ordinal,exposure,target_identity,link_identity) VALUES (?1,1,?2,?3,?4)")
        .bind(&original_request_id).bind(&saved_root.0).bind(&saved_root.1).bind(&saved_root.2).execute(restarted.pool()).await.unwrap();
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_ok());
    let link = composed.join("1-shared");
    let saved_link = composed.join("saved-shared-link");
    std::fs::rename(&link, &saved_link).unwrap();
    std::os::unix::fs::symlink(&shared, &link).unwrap();
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_err());
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&replacement, &link).unwrap();
    assert!(restarted
        .read_prepared_project_workspace(&original_request_id, &original_claim)
        .await
        .is_err());
    std::fs::remove_file(&link).unwrap();
    std::fs::rename(&saved_link, &link).unwrap();
    for stage in [
        Stage::ResolveRepository,
        Stage::ResolveStartingPin,
        Stage::MaterializeWorktree,
        Stage::FinalizeAttachments,
        Stage::CommitMetadata,
    ] {
        assert!(restarted
            .advance_product_creation_provisioning_stage(
                &original_request_id,
                &original_claim,
                stage
            )
            .await
            .unwrap());
    }
    let scope = WorkScopeId::new();
    let member_id = uuid::Uuid::new_v4().to_string();
    let now = phoenix_time::utc_now();
    let destination = composed.to_str().unwrap().to_owned();
    let conversation = Conversation {
        id: member_id.clone(),
        product_conversation_id: ProductConversationId::parse(product_id.clone()).unwrap(),
        slug: Some(member_id.clone()),
        title: Some("Mixed Project member".into()),
        cwd: destination.clone(),
        parent_conversation_id: None,
        user_initiated: true,
        state: ConvState::Idle,
        state_updated_at: now,
        created_at: now,
        updated_at: now,
        archived: true,
        model: None,
        effort: None,
        service_tier: ServiceTier::Standard,
        project_id: None,
        conv_mode: ConvMode::Direct,
        runtime_role: RuntimeRole::User,
        attached_work_scope_id: Some(scope.clone()),
        desired_base_branch: None,
        message_count: 0,
        transcript_generation: 1,
        seed_parent_id: None,
        seed_label: None,
        continued_in_conv_id: None,
        llm_language: phoenix_core::llm_language::LlmLanguage::default(),
        spawned_from_conversation_id: None,
    };
    let input = ProductCreationPublishInput {
        request_id: original_request_id.clone(),
        claim: original_claim.clone(),
        conversation,
        authority_kind: AuthorityKind::Work,
        environment: EnvironmentContext::UnownedCwd {
            cwd: destination.clone(),
        },
        git_publication: None,
    };
    let mut unstaged = input.clone();
    unstaged.conversation.archived = false;
    assert!(restarted
        .publish_prepared_project_for_qualification(&unstaged)
        .await
        .is_err());
    let mut requesting = input.clone();
    requesting.conversation.state =
        phoenix_core::domain::sm_state::ConvState::LlmRequesting { attempt: 0 };
    assert!(restarted
        .publish_prepared_project_for_qualification(&requesting)
        .await
        .is_err());
    sqlx::query("CREATE TRIGGER fixture_fail_binding BEFORE UPDATE OF project_mapping_request_id ON work_scopes WHEN NEW.project_mapping_request_id IS NOT NULL BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END")
        .execute(restarted.pool()).await.unwrap();
    assert!(restarted
        .publish_prepared_project_for_qualification(&input)
        .await
        .is_err());
    let partial: (i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM conversations WHERE id=?1), (SELECT count(*) FROM work_scopes WHERE id=?2), (SELECT count(*) FROM product_conversations WHERE id=?3)")
        .bind(&member_id).bind(scope.as_str()).bind(&product_id).fetch_one(restarted.pool()).await.unwrap();
    assert_eq!(partial, (0, 0, 0));
    assert_eq!(
        restarted
            .get_product_creation_job(&original_request_id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "claimed"
    );
    sqlx::query("DROP TRIGGER fixture_fail_binding")
        .execute(restarted.pool())
        .await
        .unwrap();
    let ordinary_deadline = restarted
        .next_product_creation_deadline()
        .await
        .unwrap()
        .expect("ordinary wake deadline");
    assert!(restarted
        .publish_prepared_project_for_qualification(&input)
        .await
        .unwrap());
    assert!(
        phoenix_db::list_write::query("UPDATE conversations SET archived = 0 WHERE id = ?1")
            .bind(&member_id)
            .execute(restarted.pool())
            .await
            .is_err()
    );
    assert!(sqlx::query(
        "UPDATE product_creation_jobs SET status = 'published' WHERE request_id = ?1"
    )
    .bind(&original_request_id)
    .execute(restarted.pool())
    .await
    .is_err());
    let staged_binding: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM valid_project_workspace_bindings WHERE request_id = ?1",
    )
    .bind(&original_request_id)
    .fetch_one(restarted.pool())
    .await
    .unwrap();
    assert_eq!(staged_binding, 1);
    if let Some(retry_at) = restarted
        .get_product_creation_job(&original_request_id)
        .await
        .unwrap()
        .unwrap()
        .delivery_retry_at
    {
        if let Ok(delay) = (retry_at - phoenix_time::utc_now()).to_std() {
            // test-timing-allow: retry eligibility is based on the elapsed retry delay.
            phoenix_time::timer::sleep(delay).await;
        }
    }
    let qualification_claim = restarted
        .claim_project_delivery_for_qualification(
            &original_request_id,
            "qualification-worker",
            "qualification-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .expect("staged Project is individually claimable for qualification");
    assert!(restarted
        .claim_project_delivery_for_qualification(
            &original_request_id,
            "another-worker",
            "another-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .is_none());
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "-q", "fixture-pin"])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    assert!(restarted
        .verify_project_workspace_for_delivery(&original_request_id, &qualification_claim.claim)
        .await
        .is_err());
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "--detach", "-q", "main"])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    assert!(restarted
        .verify_project_workspace_for_delivery(&original_request_id, &qualification_claim.claim)
        .await
        .is_err());
    assert!(phoenix_core::git::test_command(&[])
        .args(["checkout", "--detach", "-q", &saved_pin])
        .current_dir(&managed)
        .status()
        .unwrap()
        .success());
    assert_eq!(
        restarted
            .verify_project_workspace_for_delivery(&original_request_id, &qualification_claim.claim)
            .await
            .unwrap(),
        destination
    );
    assert!(restarted
        .verify_project_workspace_for_delivery(&original_request_id, &original_claim)
        .await
        .is_err());
    let shared_link = composed.join("1-shared");
    let saved_link = composed.join("saved-shared-link");
    std::fs::rename(&shared_link, &saved_link).unwrap();
    std::os::unix::fs::symlink(&git, &shared_link).unwrap();
    assert!(restarted
        .verify_project_workspace_for_delivery(&original_request_id, &qualification_claim.claim)
        .await
        .is_err());
    std::fs::remove_file(&shared_link).unwrap();
    std::fs::rename(saved_link, shared_link).unwrap();
    assert!(restarted
        .verify_project_workspace_for_delivery(&original_request_id, &qualification_claim.claim)
        .await
        .is_ok());
    let project_deadline: i64 = sqlx::query_scalar(
        "SELECT delivery_retry_at_unix_micros FROM product_creation_jobs WHERE request_id = ?1",
    )
    .bind(&original_request_id)
    .fetch_one(restarted.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE product_creation_jobs SET delivery_retry_at_unix_micros = 1 WHERE request_id = ?1",
    )
    .bind(&original_request_id)
    .execute(restarted.pool())
    .await
    .unwrap();
    assert!(ordinary_deadline.timestamp_micros() > 1);
    assert_eq!(
        restarted.next_product_creation_deadline().await.unwrap(),
        Some(ordinary_deadline)
    );
    sqlx::query(
        "UPDATE product_creation_jobs SET delivery_retry_at_unix_micros = ?1 WHERE request_id = ?2",
    )
    .bind(project_deadline)
    .bind(&original_request_id)
    .execute(restarted.pool())
    .await
    .unwrap();
    let verified = phoenix_db::Database::open(dbpath.to_str().unwrap())
        .await
        .unwrap();
    let resolver = crate::api::global_read::GlobalReadService::new(
        verified.clone(),
        state.message_retriever.clone(),
    );
    assert!(matches!(
        resolver
            .resolve_reference(&format!("@conv:{product_id}"))
            .await,
        Err(super::AppError::NotFound(_))
    ));
    assert!(resolver
        .resolve_active_work_scope_bash_target(scope.as_str())
        .await
        .is_err());
    let member = verified.get_conversation(&member_id).await.unwrap();
    assert_eq!(member.cwd, destination);
    assert!(matches!(
        crate::api::global_read::resolve_fixture_work_scope(&resolver, &member).await,
        crate::api::global_read::ResolvedWorkScope::Available {
            ref work_scope_id,
            environment_kind: crate::api::global_read::ResolvedEnvironmentKind::ProjectWorkspace,
            ref cwd, worktree_path: None, ref effective_path, ..
        } if work_scope_id == &scope && cwd.as_deref() == Some(destination.as_str())
            && effective_path.as_deref() == Some(destination.as_str())
    ));
    assert_eq!(member.attached_work_scope_id.as_ref(), Some(&scope));
    assert!(member.archived);
    let member_cwd = std::path::Path::new(&member.cwd);
    let witnesses: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT exposure, target_identity, link_identity FROM project_workspace_preparation_roots WHERE request_id=?1 ORDER BY ordinal",
    ).bind(&original_request_id).fetch_all(verified.pool()).await.unwrap();
    assert_eq!(witnesses.len(), 2);
    for (name, target_identity, link_identity) in &witnesses {
        let path = member_cwd.join(name);
        let target = std::fs::metadata(&path).unwrap();
        let link = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!(
            *target_identity,
            format!("{}:{}", target.dev(), target.ino())
        );
        assert_eq!(*link_identity, format!("{}:{}", link.dev(), link.ino()));
    }

    assert_eq!(
        std::fs::read(member_cwd.join("0-managed/keep")).unwrap(),
        b"git-content"
    );
    assert_eq!(
        std::fs::read(member_cwd.join("1-shared/keep")).unwrap(),
        b"replacement-content"
    );
    let managed = member_cwd.join("0-managed");
    let previous_head = phoenix_core::git::test_command(&[])
        .args(["rev-parse", "HEAD"])
        .current_dir(&managed)
        .output()
        .unwrap();
    assert!(previous_head.status.success());
    let moved = phoenix_core::git::test_command(&[])
        .args([
            "-c",
            "user.name=Project Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "Move staged Project HEAD",
        ])
        .current_dir(&managed)
        .output()
        .unwrap();
    assert!(
        moved.status.success(),
        "{}",
        String::from_utf8_lossy(&moved.stderr)
    );
    let new_head = phoenix_core::git::test_command(&[])
        .args(["rev-parse", "HEAD"])
        .current_dir(&managed)
        .output()
        .unwrap();
    assert!(new_head.status.success());
    assert_ne!(previous_head.stdout, new_head.stdout);
    let moved_member = verified.get_conversation(&member_id).await.unwrap();
    assert_eq!(moved_member.cwd, destination);
    assert!(matches!(
        crate::api::global_read::resolve_fixture_work_scope(&resolver, &moved_member).await,
        crate::api::global_read::ResolvedWorkScope::Available {
            environment_kind: crate::api::global_read::ResolvedEnvironmentKind::ProjectWorkspace,
            ..
        }
    ));
    assert!(matches!(
        resolver
            .resolve_reference(&format!("@conv:{product_id}"))
            .await,
        Err(super::AppError::NotFound(_))
    ));
    let bound_project: String =
        sqlx::query_scalar("SELECT project_id FROM product_creation_projects WHERE request_id=?1")
            .bind(&original_request_id)
            .fetch_one(verified.pool())
            .await
            .unwrap();
    assert_eq!(bound_project, id);
    assert!(verified
        .list_all_conversations()
        .await
        .unwrap()
        .iter()
        .any(|c| c.id == member_id));
    assert!(!verified
        .list_conversations()
        .await
        .unwrap()
        .iter()
        .any(|c| c.id == member_id));
    verified
        .create_conversation(
            "ordinary-read-control",
            "ordinary-read-control",
            git.to_str().unwrap(),
            true,
            None,
            None,
        )
        .await
        .unwrap();
    let reopened_state =
        super::hard_delete_cascade_tests::make_federated_test_state_with_db(verified.clone());
    for id in [member_id.as_str(), "ordinary-read-control"] {
        let response = super::stream_conversation(
            axum::extract::State(reopened_state.clone()),
            Path(id.to_string()),
            axum::extract::Query(super::StreamConversationQuery::default()),
        )
        .await
        .expect("conversation stream")
        .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let frames = phoenix_time::timer::timeout(
            std::time::Duration::from_secs(30),
            super::conversation_cwd_validation_tests::sse_frames(response, 1),
        )
        .await
        .expect("conversation init timed out");
        assert_eq!(frames[0].0, "init");
        assert_eq!(frames[0].1["conversation"]["id"], id);
        assert_eq!(frames[0].1["conversation"]["browser_session_active"], false);
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let terminal_addr = listener.local_addr().unwrap();
    let terminal_server = tokio::spawn(async move {
        axum::serve(
            listener,
            super::create_router(reopened_state)
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    for (conversation, expected) in [
        (member_id.as_str(), StatusCode::FORBIDDEN),
        ("ordinary-read-control", StatusCode::SWITCHING_PROTOCOLS),
    ] {
        let response = reqwest::Client::new()
            .get(format!(
                "http://{terminal_addr}/api/conversations/{conversation}/terminal"
            ))
            .bearer_auth(crate::api::federation::gate::TEST_OWNER_PASSWORD)
            .header("Connection", "upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    terminal_server.abort();
    let preview_roots = verified.preview_roots().await.unwrap();
    assert!(!preview_roots.contains(&destination));
    assert!(preview_roots
        .iter()
        .any(|root| root == git.to_str().unwrap()));
    assert!(verified
        .get_conversation_work_scope_context(&member_id)
        .await
        .is_err());
    for stage in [
        Stage::ResolveRepository,
        Stage::ResolveStartingPin,
        Stage::MaterializeWorktree,
        Stage::FinalizeAttachments,
        Stage::CommitMetadata,
    ] {
        assert!(verified
            .advance_product_creation_provisioning_stage(
                "single-root-control",
                &ordinary_claim.claim,
                stage,
            )
            .await
            .unwrap());
    }
    let mut ordinary_input = input.clone();
    ordinary_input.request_id = "single-root-control".into();
    ordinary_input.claim = ordinary_claim.claim.clone();
    ordinary_input.conversation.id = uuid::Uuid::new_v4().to_string();
    ordinary_input.conversation.slug = Some(ordinary_input.conversation.id.clone());
    ordinary_input.conversation.product_conversation_id =
        ordinary_claim.job.product_conversation_id.clone();
    ordinary_input.conversation.cwd = git.to_str().unwrap().to_owned();
    ordinary_input.conversation.attached_work_scope_id = Some(WorkScopeId::new());
    ordinary_input.environment = EnvironmentContext::UnownedCwd {
        cwd: git.to_str().unwrap().to_owned(),
    };
    assert!(verified
        .publish_product_creation_atomically(&ordinary_input)
        .await
        .unwrap());
    let delivery = verified
        .claim_next_product_creation_delivery(
            "delivery",
            "delivery-token",
            deadline + chrono::Duration::hours(2),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .expect("ordinary delivery remains claimable after expiry");
    assert_eq!(delivery.job.request_id, "single-root-control");
    assert!(verified
        .claim_next_product_creation_delivery(
            "delivery-other",
            "delivery-other-token",
            deadline + chrono::Duration::hours(2),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .is_none());
    let reservation_before: (i64, String) = sqlx::query_as(
        "SELECT generation, status FROM product_creation_resource_reservations WHERE request_id=?1 AND id=(SELECT reservation_id FROM project_workspace_preparations WHERE request_id=?1)",
    )
    .bind(&original_request_id)
    .fetch_one(verified.pool())
    .await
    .unwrap();
    assert_eq!(reservation_before.1, "present");
    assert!(verified
        .cancel_product_creation(&original_request_id, deadline + chrono::Duration::hours(2))
        .await
        .unwrap());
    let cancellation: (i64, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT claim_generation, status, published_product_id, published_conversation_id FROM product_creation_jobs WHERE request_id=?1",
    )
    .bind(&original_request_id)
    .fetch_one(verified.pool())
    .await
    .unwrap();
    let reservation_after: (i64, String) = sqlx::query_as(
        "SELECT generation, status FROM product_creation_resource_reservations WHERE request_id=?1 AND id=(SELECT reservation_id FROM project_workspace_preparations WHERE request_id=?1)",
    )
    .bind(&original_request_id)
    .fetch_one(verified.pool())
    .await
    .unwrap();
    assert_eq!(cancellation.1, "cancelling");
    assert!(cancellation.2.is_none() && cancellation.3.is_none());
    assert_eq!(
        reservation_after,
        (cancellation.0, "cleanup_required".into())
    );
    assert!(cancellation.0 > reservation_before.0);
    assert!(verified
        .verify_project_workspace_for_delivery(&original_request_id, &qualification_claim.claim)
        .await
        .is_err());
    assert!(verified.get_conversation(&member_id).await.is_err());
    assert!(matches!(
        crate::api::global_read::resolve_fixture_work_scope(&resolver, &member).await,
        crate::api::global_read::ResolvedWorkScope::Unavailable { .. }
    ));
    let preview_roots = verified.preview_roots().await.unwrap();
    assert!(!preview_roots.contains(&destination));
    assert!(preview_roots
        .iter()
        .any(|root| root == git.to_str().unwrap()));
    assert!(matches!(
        resolver
            .resolve_reference(&format!("@conv:{product_id}"))
            .await,
        Err(super::AppError::NotFound(_))
    ));
    assert!(resolver
        .resolve_active_work_scope_bash_target(scope.as_str())
        .await
        .is_err());
    assert!(verified
        .get_conversation_work_scope_context(&member_id)
        .await
        .is_err());
    assert_eq!(
        verified
            .get_conversation("ordinary-read-control")
            .await
            .unwrap()
            .cwd,
        git.to_str().unwrap()
    );
    let listed = verified.list_all_conversations().await.unwrap();
    assert!(listed.iter().any(|c| c.id == "ordinary-read-control"));
    assert!(!listed.iter().any(|c| c.id == member_id));
    assert!(verified.list_archived_conversations().await.is_ok());
    assert!(!verified
        .request_product_creation_deletion(
            &original_request_id,
            deadline + chrono::Duration::hours(2)
        )
        .await
        .unwrap());
    let after_refused_deletion: (i64, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT claim_generation, status, published_product_id, published_conversation_id FROM product_creation_jobs WHERE request_id=?1",
    )
    .bind(&original_request_id)
    .fetch_one(verified.pool())
    .await
    .unwrap();
    let reservation_after_refusal: (i64, String) = sqlx::query_as(
        "SELECT generation, status FROM product_creation_resource_reservations WHERE request_id=?1 AND id=(SELECT reservation_id FROM project_workspace_preparations WHERE request_id=?1)",
    )
    .bind(&original_request_id)
    .fetch_one(verified.pool())
    .await
    .unwrap();
    assert_eq!(after_refused_deletion, cancellation);
    assert_eq!(reservation_after_refusal, reservation_after);
    assert!(verified
        .claim_next_product_creation_cleanup(
            "mixed-cleanup",
            "mixed-token",
            deadline + chrono::Duration::hours(3),
            chrono::Duration::minutes(10)
        )
        .await
        .unwrap()
        .is_none());
    assert!(composed.exists());
    let retained: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_workspace_preparation_roots WHERE request_id=?1",
    )
    .bind(&original_request_id)
    .fetch_one(verified.pool())
    .await
    .unwrap();
    assert_eq!(retained, 2);
    verified.pool().close().await;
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
    assert!(!restarted
        .complete_project_creation_no_effect(request_id, 0, &replacement_claim.claim, "wrong")
        .await
        .unwrap());
    assert!(restarted
        .complete_project_creation_no_effect(request_id, 0, &replacement_claim.claim, "unresolved")
        .await
        .unwrap());
    assert!(restarted
        .next_product_creation_deadline()
        .await
        .unwrap()
        .is_some());
    let cleanup = restarted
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
    temp.safe_to_remove
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn product_cleanup_and_parent_first_custody_exclude_overlaps() {
    use std::os::unix::fs::DirBuilderExt;

    for parent_first in [false, true] {
        for relationship in ["same", "nested", "ancestor", "disjoint"] {
            let temp = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(temp.path()).unwrap();
            let source = root.join("source");
            let shared = root.join("shared");
            let developer = root.join("Developer");
            let parent = developer.join("Phoenix");
            std::fs::create_dir(&shared).unwrap();
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&developer)
                .unwrap();
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&parent)
                .unwrap();
            assert!(phoenix_core::git::test_command(&[])
                .args(["init", "-q", "-b", "main"])
                .arg(&source)
                .status()
                .unwrap()
                .success());
            std::fs::write(source.join("tracked"), "fixture").unwrap();
            assert!(phoenix_core::git::test_command(&[])
                .args(["add", "tracked"])
                .current_dir(&source)
                .status()
                .unwrap()
                .success());
            assert!(phoenix_core::git::test_command(&[])
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "-q",
                    "-m",
                    "initial"
                ])
                .current_dir(&source)
                .status()
                .unwrap()
                .success());
            let mut db = phoenix_db::Database::open_migrated_for_test(
                root.join("db.sqlite").to_str().unwrap(),
            )
            .await
            .unwrap();
            #[cfg(target_os = "linux")]
            {
                db = db.with_qualification_composition_parent(&parent).unwrap();
            }
            #[cfg(target_os = "macos")]
            {
                db = db
                    .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
                    .unwrap();
            }
            let state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
                db.clone(),
                std::sync::Arc::new(ProjectQualificationLlm::default()),
            );
            let project = uuid::Uuid::new_v4().to_string();
            let request = uuid::Uuid::new_v4().to_string();
            db.insert_project_blueprint(
                &project,
                "custody matrix",
                &[
                    ProjectBlueprintRoot {
                        kind: ProjectRootKind::GitCheckout,
                        location: source.to_str().unwrap().into(),
                    },
                    ProjectBlueprintRoot {
                        kind: ProjectRootKind::Directory,
                        location: shared.to_str().unwrap().into(),
                    },
                ],
            )
            .await
            .unwrap();
            let (status, _) = accept_member(
                State(state),
                Path(project),
                Json(MemberInput {
                    request_id: request.clone(),
                    workspace:
                        phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
                    objective: None,
                }),
            )
            .await
            .unwrap();
            assert_eq!(status, StatusCode::ACCEPTED);
            db.qualification_enable_worker_project(&request);
            let now = phoenix_time::utc_now();
            let project_claim = db
                .claim_project_product_creation(
                    &request,
                    "project-worker",
                    "project-token",
                    now,
                    chrono::Duration::minutes(10),
                )
                .await
                .unwrap()
                .unwrap();
            let target = parent.join(project_claim.job.product_conversation_id.as_str());
            let candidate = match relationship {
                "same" => target.clone(),
                "nested" => target.join("nested"),
                "ancestor" => parent.clone(),
                "disjoint" => parent.join("disjoint"),
                _ => unreachable!(),
            };
            let ordinary = phoenix_db::ProductCreationIntent {
                cwd: source.to_str().unwrap().into(),
                objective: "ordinary custody control".into(),
                origin: phoenix_db::ProductCreationOrigin::UserApi,
                model: None,
                effort: None,
                access_plan: None,
                workspace:
                    phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
                llm_language: phoenix_core::llm_language::LlmLanguage::default(),
                images: Vec::new(),
            };
            db.accept_product_creation("ordinary", &ordinary)
                .await
                .unwrap();
            let ordinary_claim = db
                .claim_product_creation(
                    "ordinary",
                    "ordinary-worker",
                    "ordinary-token",
                    now,
                    chrono::Duration::minutes(10),
                )
                .await
                .unwrap()
                .unwrap();
            if parent_first {
                db.prepare_parent_first_project_directory(&request, &project_claim.claim)
                    .await
                    .unwrap();
            }
            let reservation = db
                .reserve_product_creation_resource(
                    "ordinary-reservation",
                    "ordinary",
                    &ordinary_claim.claim,
                    source.to_str().unwrap(),
                    candidate.to_str().unwrap(),
                    now,
                )
                .await;
            if parent_first && relationship != "disjoint" {
                assert!(
                    matches!(reservation, Err(phoenix_db::DbError::Serialization(ref message)) if message.contains("parent-first workspace custody"))
                );
                assert!(db
                    .get_product_creation_resource_reservations("ordinary")
                    .await
                    .unwrap()
                    .is_empty());
                continue;
            }
            assert!(reservation.unwrap());
            assert!(db.cancel_product_creation("ordinary", now).await.unwrap());
            let cleanup = db
                .claim_next_product_creation_cleanup(
                    "cleanup",
                    "cleanup-token",
                    now,
                    chrono::Duration::minutes(10),
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(cleanup.job.request_id, "ordinary");
            assert_eq!(cleanup.reservations.len(), 1);
            assert_eq!(cleanup.reservations[0].status, "cleanup_required");
            assert_eq!(
                cleanup.reservations[0].resource_identity,
                candidate.to_str().unwrap()
            );
            assert!(db
                .admit_product_creation_cleanup_effect(
                    &cleanup,
                    &cleanup.reservations[0],
                    "cleanup-effect"
                )
                .await
                .unwrap());
            let admitted: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id='ordinary' AND effect_token='cleanup-effect'").fetch_one(db.pool()).await.unwrap();
            assert_eq!(admitted, 1);
            if !parent_first {
                let result = db
                    .prepare_parent_first_project_directory(&request, &project_claim.claim)
                    .await;
                if relationship == "disjoint" {
                    result.unwrap();
                } else {
                    assert!(
                        matches!(result, Err(phoenix_db::DbError::Serialization(ref message)) if message.contains("destination conflicts with existing custody"))
                    );
                    let intents: i64 = sqlx::query_scalar("SELECT count(*) FROM project_parent_first_preparations WHERE request_id=?1").bind(&request).fetch_one(db.pool()).await.unwrap();
                    assert_eq!(intents, 0);
                    assert!(!target.exists());
                }
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn existing_worker_managed_shared_settlement_replay_and_reopen() {
    Box::pin(run_existing_worker_managed_shared(false)).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn existing_worker_multiroot_managed_shared_cold_followup() {
    Box::pin(run_existing_worker_managed_shared(true)).await;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn existing_worker_qualification_shared_process() {
    let ((), ()) = tokio::join!(
        Box::pin(run_existing_worker_managed_shared(false)),
        Box::pin(run_existing_worker_managed_shared(true)),
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn report_unbound_recovery_timeout(db: &phoenix_db::Database, turn_id: i64) {
    type Turn = (i64, Option<String>, i64, i64);
    type Effect = (i64, String, String, i64, String, String, Option<i64>, i64);
    type Attempt = (i64, i64, i64, i64, i64, String, i64, Option<i64>);
    eprintln!("recovery diagnostic: independently queried observations, not an atomic snapshot");
    let report = async {
        let turn: Result<Option<Turn>, _> = sqlx::query_as(
            "SELECT workflow_id, terminal_kind, generation, owns_conversation FROM durable_turns WHERE turn_id=?1",
        ).bind(turn_id).fetch_optional(db.pool()).await;
        eprintln!("recovery diagnostic turn (workflow_id, terminal_kind, generation, owns_conversation): {:?}", turn.map_err(|_| "query or decoding failed"));
        let effects: Result<Vec<Effect>, _> = sqlx::query_as(
            "SELECT e.effect_id, e.family, e.kind, e.generation, e.status, e.capability_kind, e.next_eligible_at, e.pending_reconciliation FROM workflow_effects e JOIN durable_turns t ON t.workflow_id=e.workflow_id WHERE t.turn_id=?1 ORDER BY e.effect_id DESC LIMIT 20",
        ).bind(turn_id).fetch_all(db.pool()).await;
        eprintln!("recovery diagnostic effects, newest 20 (id, family, kind, generation, status, capability, next_eligible_at, pending_reconciliation): {:?}", effects.map_err(|_| "query or decoding failed"));
        let attempts: Result<Vec<Attempt>, _> = sqlx::query_as(
            "SELECT a.effect_id, a.attempt_id, a.ordinal, a.generation, a.process_incarnation, a.status, a.created_at, l.lease_until FROM workflow_attempts a JOIN durable_turns t ON t.workflow_id=a.workflow_id LEFT JOIN workflow_reclaimable_leases l ON l.workflow_id=a.workflow_id AND l.attempt_id=a.attempt_id WHERE t.turn_id=?1 ORDER BY a.attempt_id DESC LIMIT 20",
        ).bind(turn_id).fetch_all(db.pool()).await;
        eprintln!("recovery diagnostic attempts, newest 20 (effect_id, attempt_id, ordinal, generation, process_incarnation, status, created_at, lease_until): {:?}", attempts.map_err(|_| "query or decoding failed"));
        let transitions: Result<Vec<(i64, i64, i64, i64)>, _> = sqlx::query_as(
            "SELECT x.transition_id, x.to_version, x.generation, x.committed_at FROM workflow_transitions x JOIN durable_turns t ON t.workflow_id=x.workflow_id WHERE t.turn_id=?1 ORDER BY x.transition_id DESC LIMIT 20",
        ).bind(turn_id).fetch_all(db.pool()).await;
        eprintln!("recovery diagnostic transitions, newest 20 (id, version, generation, committed_at): {:?}", transitions.map_err(|_| "query or decoding failed"));
    };
    if phoenix_time::timer::timeout(std::time::Duration::from_secs(2), report)
        .await
        .is_err()
    {
        eprintln!("recovery diagnostic query timed out");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn next_recovery_event(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<
        crate::runtime::direct_turn_worker::RecoveryProbeEvent,
    >,
) -> crate::runtime::direct_turn_worker::RecoveryProbeEvent {
    phoenix_time::timer::timeout(std::time::Duration::from_secs(30), events.recv())
        .await
        .expect("direct-turn recovery event timed out")
        .expect("direct-turn recovery probe closed")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
static PRIVATE_WORKER_QUALIFICATION_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_lines)]
async fn run_existing_worker_managed_shared(multi: bool) {
    use crate::runtime::direct_turn_worker::RecoveryProbeEvent;
    use std::os::unix::fs::DirBuilderExt;

    type OrphanClaim = (i64, i64, i64, i64, i64, i64, String, String, String, i64);
    type PositiveTurn = (i64, Option<String>, i64, Option<String>, i64);

    let _qualification_guard = PRIVATE_WORKER_QUALIFICATION_LOCK.lock().await;
    let mut temp = QualificationTemp {
        dir: Some(tempfile::tempdir().unwrap()),
        safe_to_remove: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    };
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let source = root.join("source");
    let shared = root.join("shared");
    let developer = root.join("Developer");
    let parent = developer.join("Phoenix");
    std::fs::create_dir(&shared).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&developer)
        .unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["init", "-q", "-b", "main"])
        .arg(&source)
        .status()
        .unwrap()
        .success());
    std::fs::write(source.join("keep"), "git-content").unwrap();
    std::fs::write(shared.join("keep"), "shared-content").unwrap();
    std::fs::write(
        shared.join("qualification-runtime-patch"),
        FixtureEdit::Shared.before(),
    )
    .unwrap();
    assert!(phoenix_core::git::test_command(&[])
        .args(["add", "keep"])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    assert!(phoenix_core::git::test_command(&[])
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "initial"
        ])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    let sibling = root.join("sibling-checkout");
    assert!(phoenix_core::git::test_command(&[])
        .args(["worktree", "add", "--detach"])
        .arg(&sibling)
        .arg("HEAD")
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    let mut db =
        phoenix_db::Database::open_migrated_for_test(root.join("db.sqlite").to_str().unwrap())
            .await
            .unwrap();
    #[cfg(target_os = "linux")]
    {
        db = db.with_qualification_composition_parent(&parent).unwrap();
    }
    #[cfg(target_os = "macos")]
    {
        db = db
            .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
            .unwrap();
    }
    let gate = std::sync::Arc::new(QualificationGate::default());
    gate.release.add_permits(1);
    let state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        std::sync::Arc::new(ProjectQualificationLlm {
            gate: Some(gate.clone()),
            ..Default::default()
        }),
    );
    let project = uuid::Uuid::new_v4().to_string();
    let request = uuid::Uuid::new_v4().to_string();
    db.insert_project_blueprint(
        &project,
        "worker managed shared",
        &[
            ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: source.to_str().unwrap().into(),
            },
            ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: shared.to_str().unwrap().into(),
            },
        ],
    )
    .await
    .unwrap();
    // Exercise both admission orders through the public creation writers.
    let legacy_id = uuid::Uuid::new_v4().to_string();
    let legacy_conversation = uuid::Uuid::new_v4().to_string();
    let legacy_message = uuid::Uuid::new_v4().to_string();
    db.create_conversation(
        &legacy_conversation,
        &legacy_conversation,
        root.to_str().unwrap(),
        true,
        None,
        None,
    )
    .await
    .unwrap();
    db.insert_conversation_creation_job(&phoenix_db::InsertConversationCreationJob {
        id: legacy_id.clone(),
        conversation_id: legacy_conversation.clone(),
        message_id: Some(legacy_message.clone()),
        intent: phoenix_core::domain::db_schema::ConversationCreationIntent {
            access_plan: None,
            cwd: root.to_str().unwrap().into(),
            model: None,
            effort: None,
            text: "custody test".into(),
            expansion_preflighted: false,
            llm_text: None,
            skill_invocation: None,
            message_id: legacy_message,
            images: Vec::new(),
            files: Vec::new(),
            mode: None,
            base_branch: None,
            checkout_ref: None,
            seed_parent_id: None,
            seed_label: None,
            approved_task: None,
        },
    })
    .await
    .unwrap();
    let phoenix_db::CreationClaimOutcome::Claimed(legacy_job) = db
        .claim_next_conversation_creation_job(
            &phoenix_core::domain::creation_protocol::CreationWorkerId("legacy-worker".into()),
            &phoenix_core::domain::creation_protocol::CreationClaimToken("legacy-token".into()),
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
    else {
        panic!("legacy claim")
    };
    let phoenix_core::domain::creation_protocol::CreationStatus::Claimed(legacy_claim) =
        legacy_job.protocol.status
    else {
        panic!("legacy claimed status")
    };
    for legacy_first in [true, false] {
        let id = uuid::Uuid::new_v4().to_string();
        let (status, _) = accept_member(
            State(state.clone()),
            Path(project.clone()),
            Json(MemberInput {
                request_id: id.clone(),
                workspace:
                    phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
                objective: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        db.qualification_enable_worker_project(&id);
        let job = db
            .claim_next_product_creation(
                "custody-worker",
                "custody-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.job.request_id, id);
        let target = parent.join(job.job.product_conversation_id.as_str());
        let nested = target.join("nested");
        if legacy_first {
            assert!(matches!(
                db.reserve_conversation_creation_resource(
                    "legacy-before",
                    &legacy_id,
                    &legacy_claim,
                    source.to_str().unwrap(),
                    nested.to_str().unwrap(),
                    phoenix_time::utc_now()
                )
                .await
                .unwrap(),
                phoenix_db::CreationCasOutcome::Applied
            ));
            let error = db
                .prepare_parent_first_project_directory(&id, &job.claim)
                .await
                .unwrap_err();
            assert!(
                matches!(error, phoenix_db::DbError::Serialization(ref message) if message.contains("destination conflicts with existing custody"))
            );
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM project_parent_first_preparations WHERE request_id=?1",
            )
            .bind(&id)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(count, 0);
            assert!(!target.exists());
        } else {
            db.prepare_parent_first_project_directory(&id, &job.claim)
                .await
                .unwrap();
            for (reservation, path) in [
                ("legacy-after-same", target.clone()),
                ("legacy-after-nested", nested),
                ("legacy-after-ancestor", parent.clone()),
            ] {
                let err = db
                    .reserve_conversation_creation_resource(
                        reservation,
                        &legacy_id,
                        &legacy_claim,
                        source.to_str().unwrap(),
                        path.to_str().unwrap(),
                        phoenix_time::utc_now(),
                    )
                    .await
                    .unwrap_err();
                assert!(
                    matches!(err, phoenix_db::DbError::Serialization(ref message) if message.contains("parent-first custody"))
                );
            }
            let disjoint = parent.join("legacy-disjoint");
            assert!(matches!(
                db.reserve_conversation_creation_resource(
                    "legacy-disjoint",
                    &legacy_id,
                    &legacy_claim,
                    source.to_str().unwrap(),
                    disjoint.to_str().unwrap(),
                    phoenix_time::utc_now()
                )
                .await
                .unwrap(),
                phoenix_db::CreationCasOutcome::Applied
            ));
        }
        let now = phoenix_time::utc_now();
        assert!(db.cancel_product_creation(&id, now).await.unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "custody-cleanup",
                "custody-cleanup-token",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.job.request_id, id);
        if legacy_first {
            assert!(db
                .finish_product_creation_cleanup(&cleanup, now)
                .await
                .unwrap());
        } else {
            crate::runtime::creation_worker::qualify_reconcile_product_creation_cleanup(
                &state.runtime,
                &cleanup,
            )
            .await
            .unwrap();
            assert_eq!(
                db.get_product_creation_job(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                "cleanup_ambiguous"
            );
        }
    }
    let now = phoenix_time::utc_now();
    db.cancel_conversation_creation(&legacy_conversation, now)
        .await
        .unwrap();
    let legacy_cleanup = db
        .claim_next_conversation_creation_cleanup(
            "legacy-cleanup",
            "legacy-cleanup-token",
            now,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(legacy_cleanup.job_id, legacy_id);
    for reservation in ["legacy-before", "legacy-disjoint"] {
        assert!(matches!(
            db.release_creation_resource(&legacy_cleanup, reservation, now)
                .await
                .unwrap(),
            phoenix_db::CreationCasOutcome::Applied
        ));
    }
    db.finish_conversation_creation_cleanup(&legacy_cleanup, now)
        .await
        .unwrap();

    for point in [
        phoenix_db::ParentFirstTestPoint::BeforeDirectoryAdmission,
        phoenix_db::ParentFirstTestPoint::AfterDirectoryAdmission,
    ] {
        let race_request = uuid::Uuid::new_v4().to_string();
        let (status, _) = accept_member(
            State(state.clone()),
            Path(project.clone()),
            Json(MemberInput {
                request_id: race_request.clone(),
                workspace:
                    phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
                objective: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        db.qualification_enable_worker_project(&race_request);
        let race = db
            .claim_next_product_creation(
                "race-worker",
                "race-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(race.job.request_id, race_request);
        let destination = parent.join(race.job.product_conversation_id.as_str());
        let (reached, resume) = db.qualification_pause_parent_first(&race_request, point);
        let worker_db = db.clone();
        let worker_request = race_request.clone();
        let worker_claim = race.claim.clone();
        let operation = tokio::spawn(async move {
            worker_db
                .prepare_parent_first_project_directory(&worker_request, &worker_claim)
                .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), reached)
            .await
            .unwrap()
            .unwrap();
        let now = phoenix_time::utc_now();
        assert!(db
            .cancel_product_creation(&race_request, now)
            .await
            .unwrap());
        let cancelled = db
            .get_product_creation_job(&race_request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelled.status, "cancelling");
        assert!(cancelled.claim_generation > race.claim.generation);
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "race-cleanup",
                "race-cleanup-token",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.job.request_id, race_request);
        if point == phoenix_db::ParentFirstTestPoint::BeforeDirectoryAdmission {
            assert!(db
                .finish_product_creation_cleanup(&cleanup, now)
                .await
                .unwrap());
        } else {
            assert!(!db
                .finish_product_creation_cleanup(&cleanup, now)
                .await
                .unwrap());
            crate::runtime::creation_worker::qualify_reconcile_product_creation_cleanup(
                &state.runtime,
                &cleanup,
            )
            .await
            .unwrap();
            assert_eq!(
                db.get_product_creation_job(&race_request)
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                "cleanup_ambiguous"
            );
        }
        resume.send(()).unwrap();
        assert!(operation.await.unwrap().is_err());
        let after_resume = db
            .get_product_creation_job(&race_request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after_resume.status,
            if point == phoenix_db::ParentFirstTestPoint::BeforeDirectoryAdmission {
                "cancelled"
            } else {
                "cleanup_ambiguous"
            }
        );
        assert!(after_resume.claim_generation > race.claim.generation);
        assert!(after_resume.published_product_id.is_none());
        assert!(after_resume.published_conversation_id.is_none());
        let identity: Option<Option<String>> = sqlx::query_scalar(
            "SELECT directory_identity FROM project_parent_first_preparations WHERE request_id=?1",
        )
        .bind(&race_request)
        .fetch_optional(db.pool())
        .await
        .unwrap();
        if point == phoenix_db::ParentFirstTestPoint::BeforeDirectoryAdmission {
            assert!(identity.is_none());
            assert!(!destination.exists());
        } else {
            assert_eq!(identity, Some(None));
            assert!(destination.is_dir());
            assert!(!destination.join("0-managed").exists());
            assert!(!destination.join("1-shared").exists());
        }
    }
    for point in [
        phoenix_db::ParentFirstTestPoint::BeforeLinkAdmission,
        phoenix_db::ParentFirstTestPoint::AfterLinkAdmission,
    ] {
        let race_request = uuid::Uuid::new_v4().to_string();
        let (status, _) = accept_member(
            State(state.clone()),
            Path(project.clone()),
            Json(MemberInput {
                request_id: race_request.clone(),
                workspace:
                    phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
                objective: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        db.qualification_enable_worker_project(&race_request);
        let race = db
            .claim_next_product_creation(
                "link-race-worker",
                "link-race-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(race.job.request_id, race_request);
        let (interrupt, interrupted) = tokio::sync::oneshot::channel();
        *crate::runtime::creation_worker::PRIVATE_WORKER_QUALIFICATION
            .lock()
            .unwrap() = Some(
            crate::runtime::creation_worker::PrivateWorkerQualification {
                request_id: race_request.clone(),
                composition_parent: parent.clone(),
                interrupt_claim: Some(interrupt),
                delivery_wake: None,
                home: root.clone(),
                swap_workspace_before_git: false,
                pause_before_git: None,
                pause_effect: None,
            },
        );
        crate::runtime::creation_worker::stage_private_worker_project(&state.runtime, &race)
            .await
            .unwrap();
        interrupted.await.unwrap();
        let destination = parent.join(race.job.product_conversation_id.as_str());
        assert!(destination.join("0-managed").is_dir());
        let (reached, resume) = db.qualification_pause_parent_first(&race_request, point);
        let worker_db = db.clone();
        let worker_request = race_request.clone();
        let worker_claim = race.claim.clone();
        let operation = tokio::spawn(async move {
            worker_db
                .prepare_parent_first_shared_link(&worker_request, &worker_claim)
                .await
        });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), reached)
            .await
            .unwrap()
            .unwrap();
        let now = phoenix_time::utc_now();
        assert!(db
            .cancel_product_creation(&race_request, now)
            .await
            .unwrap());
        let cleanup = db
            .claim_next_product_creation_cleanup(
                "link-race-cleanup",
                "link-race-cleanup-token",
                now,
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.job.request_id, race_request);
        let reservations = db
            .get_product_creation_resource_reservations(&race_request)
            .await
            .unwrap();
        assert_eq!(reservations.len(), 1);
        assert!(!db
            .release_product_creation_resource(&cleanup, &reservations[0].id, now)
            .await
            .unwrap());
        assert!(!db
            .admit_product_creation_cleanup_effect(&cleanup, &reservations[0], "late-cleanup")
            .await
            .unwrap());
        assert_eq!(
            db.get_product_creation_resource_reservations(&race_request)
                .await
                .unwrap()[0]
                .status,
            "cleanup_required"
        );
        assert!(!db
            .finish_product_creation_cleanup(&cleanup, now)
            .await
            .unwrap());
        crate::runtime::creation_worker::qualify_reconcile_product_creation_cleanup(
            &state.runtime,
            &cleanup,
        )
        .await
        .unwrap();
        assert_eq!(
            db.get_product_creation_job(&race_request)
                .await
                .unwrap()
                .unwrap()
                .status,
            "cleanup_ambiguous"
        );
        assert!(destination.join("0-managed").is_dir());
        assert_eq!(
            std::fs::read_to_string(shared.join("keep")).unwrap(),
            "shared-content"
        );
        resume.send(()).unwrap();
        assert!(operation.await.unwrap().is_err());
        let after_resume = db
            .get_product_creation_job(&race_request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_resume.status, "cleanup_ambiguous");
        assert!(after_resume.claim_generation > race.claim.generation);
        assert!(after_resume.published_product_id.is_none());
        assert!(after_resume.published_conversation_id.is_none());
        let after_reservations = db
            .get_product_creation_resource_reservations(&race_request)
            .await
            .unwrap();
        assert_eq!(after_reservations.len(), 1);
        assert_eq!(after_reservations[0].status, "cleanup_required");
        assert!(destination.join("0-managed").is_dir());
        assert_eq!(
            std::fs::read_to_string(shared.join("keep")).unwrap(),
            "shared-content"
        );
        let evidence: (i64, Option<String>) = sqlx::query_as("SELECT shared_link_attempted, shared_link_identity FROM project_parent_first_preparations WHERE request_id=?1")
            .bind(&race_request).fetch_one(db.pool()).await.unwrap();
        assert_eq!(evidence.1, None);
        if point == phoenix_db::ParentFirstTestPoint::BeforeLinkAdmission {
            assert_eq!(evidence.0, 0);
            assert!(!destination.join("1-shared").exists());
        } else {
            assert_eq!(evidence.0, 1);
            assert_eq!(
                std::fs::read_link(destination.join("1-shared")).unwrap(),
                shared
            );
        }
    }
    let rejected_request = uuid::Uuid::new_v4().to_string();
    let (status, _) = accept_member(
        State(state.clone()),
        Path(project.clone()),
        Json(MemberInput {
            request_id: rejected_request.clone(),
            workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
            objective: None,
        }),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    db.qualification_enable_worker_project(&rejected_request);
    let rejected = db
        .claim_next_product_creation(
            "foreign-fixture",
            "foreign-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rejected.job.request_id, rejected_request);
    let foreign = parent.join(rejected.job.product_conversation_id.as_str());
    std::fs::create_dir(&foreign).unwrap();
    std::fs::write(foreign.join("sentinel"), "foreign").unwrap();
    assert!(db
        .prepare_parent_first_project_directory(&rejected_request, &rejected.claim)
        .await
        .is_err());
    assert_eq!(
        std::fs::read_to_string(foreign.join("sentinel")).unwrap(),
        "foreign"
    );
    let evidence: (Option<String>,) = sqlx::query_as(
        "SELECT directory_identity FROM project_parent_first_preparations WHERE request_id=?1",
    )
    .bind(&rejected_request)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert!(evidence.0.is_none());
    let retained_foreign = parent.join("retained-foreign-fixture");
    std::fs::rename(&foreign, &retained_foreign).unwrap();
    assert!(db
        .prepare_parent_first_project_directory(&rejected_request, &rejected.claim)
        .await
        .is_err());
    assert!(!foreign.exists());
    assert_eq!(
        std::fs::read_to_string(retained_foreign.join("sentinel")).unwrap(),
        "foreign"
    );

    let now = phoenix_time::utc_now();
    assert!(db
        .cancel_product_creation(&rejected_request, now)
        .await
        .unwrap());
    let cleanup = db
        .claim_next_product_creation_cleanup(
            "foreign-cleanup",
            "foreign-cleanup-token",
            now,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cleanup.job.request_id, rejected_request);
    assert!(!db
        .finish_product_creation_cleanup(&cleanup, now)
        .await
        .unwrap());
    crate::runtime::creation_worker::qualify_reconcile_product_creation_cleanup(
        &state.runtime,
        &cleanup,
    )
    .await
    .unwrap();
    assert_eq!(
        db.get_product_creation_job(&rejected_request)
            .await
            .unwrap()
            .unwrap()
            .status,
        "cleanup_ambiguous"
    );
    assert_eq!(
        std::fs::read_to_string(retained_foreign.join("sentinel")).unwrap(),
        "foreign"
    );

    let second_source = root.join("second-source");
    let main_project = if multi {
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q", "-b", "main"])
            .arg(&second_source)
            .status()
            .unwrap()
            .success());
        std::fs::write(second_source.join("keep"), "git-content").unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["add", "keep"])
            .current_dir(&second_source)
            .status()
            .unwrap()
            .success());
        assert!(phoenix_core::git::test_command(&[])
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "-m",
                "initial"
            ])
            .current_dir(&second_source)
            .status()
            .unwrap()
            .success());
        let second_sibling = root.join("second-sibling-checkout");
        assert!(phoenix_core::git::test_command(&[])
            .args(["worktree", "add", "--detach"])
            .arg(&second_sibling)
            .arg("HEAD")
            .current_dir(&second_source)
            .status()
            .unwrap()
            .success());
        let second_project = uuid::Uuid::new_v4().to_string();
        db.insert_project_blueprint(
            &second_project,
            "multi managed shared",
            &[
                ProjectBlueprintRoot {
                    kind: ProjectRootKind::GitCheckout,
                    location: source.to_str().unwrap().into(),
                },
                ProjectBlueprintRoot {
                    kind: ProjectRootKind::GitCheckout,
                    location: second_source.to_str().unwrap().into(),
                },
                ProjectBlueprintRoot {
                    kind: ProjectRootKind::Directory,
                    location: shared.to_str().unwrap().into(),
                },
            ],
        )
        .await
        .unwrap();
        second_project
    } else {
        project.clone()
    };
    let sibling = if multi {
        root.join("second-sibling-checkout")
    } else {
        sibling
    };
    let second_index_before = if multi {
        Some(std::fs::read(second_source.join(".git/index")).unwrap())
    } else {
        None
    };
    let (status, _) = accept_member(
        State(state.clone()),
        Path(main_project.clone()),
        Json(MemberInput {
            request_id: request.clone(),
            workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
            objective: None,
        }),
    )
    .await
    .unwrap();
    assert_eq!(status, StatusCode::ACCEPTED);
    db.qualification_enable_worker_project(&request);
    let (interrupt_tx, interrupt_rx) = tokio::sync::oneshot::channel();
    let (wake_tx, wake_rx) = tokio::sync::oneshot::channel();
    *crate::runtime::creation_worker::PRIVATE_WORKER_QUALIFICATION
        .lock()
        .unwrap() = Some(
        crate::runtime::creation_worker::PrivateWorkerQualification {
            request_id: request.clone(),
            composition_parent: parent.clone(),
            interrupt_claim: Some(interrupt_tx),
            delivery_wake: Some(wake_tx),
            home: root.clone(),
            swap_workspace_before_git: false,
            pause_before_git: None,
            pause_effect: None,
        },
    );
    state.runtime.start_creation_worker().await.unwrap();
    phoenix_time::timer::timeout(std::time::Duration::from_secs(120), interrupt_rx)
        .await
        .unwrap()
        .unwrap();
    let first = db
        .get_product_creation_job(&request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.status, "claimed");
    let reservations = db
        .get_product_creation_resource_reservations(&request)
        .await
        .unwrap();
    assert_eq!(reservations.len(), if multi { 2 } else { 1 });
    if multi {
        let first_id = format!("{request}:project-root:0");
        let second_id = format!("{request}:project-root:1");
        assert_eq!(
            reservations
                .iter()
                .find(|r| r.id == first_id)
                .unwrap()
                .status,
            "present"
        );
        assert_eq!(
            reservations
                .iter()
                .find(|r| r.id == second_id)
                .unwrap()
                .status,
            "reserved"
        );
        assert!(reservations
            .iter()
            .all(|r| r.generation == first.claim_generation));
    }
    let first_reservation = reservations.iter().find(|r| r.status == "present").unwrap();
    let checkout = std::path::PathBuf::from(&first_reservation.resource_identity);
    let workspace = checkout.parent().unwrap();
    assert_eq!(workspace.parent().unwrap(), root.join("Developer/Phoenix"));
    assert_eq!(checkout.file_name().unwrap(), "0-managed");
    let checkout_metadata = std::fs::symlink_metadata(&checkout).unwrap();
    assert!(checkout_metadata.file_type().is_dir());
    assert!(!checkout_metadata.file_type().is_symlink());
    assert_ne!(
        std::fs::canonicalize(&checkout).unwrap(),
        std::fs::canonicalize(&source).unwrap()
    );
    assert!(first_reservation.ownership_token.is_some());
    assert!(!phoenix_core::git::test_command(&[])
        .args(["symbolic-ref", "-q", "HEAD"])
        .current_dir(&checkout)
        .status()
        .unwrap()
        .success());
    assert!(phoenix_core::git::test_command(&[])
        .args(["remote", "add", "origin", "invalid://unavailable"])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    let changed = phoenix_db::list_write::query(
        "UPDATE product_creation_jobs SET provisioning_stage = 'finalize_attachments', claim_lease_until_unix_micros = 1 WHERE request_id = ?1 AND status = 'claimed'",
    )
    .bind(&request)
    .execute(db.pool())
    .await
    .unwrap();
    assert_eq!(changed.rows_affected(), 1);
    state.runtime.kick_creation_worker();
    let job = phoenix_time::timer::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let job = db
                .get_product_creation_job(&request)
                .await
                .unwrap()
                .unwrap();
            if job.status == "published" {
                break job;
            }
            assert!(
                !["failed", "delivery_failed"].contains(&job.status.as_str()),
                "worker failed: {job:?}"
            );
            tokio::task::yield_now().await;
        }
    })
    .await;
    let job = match job {
        Ok(job) => job,
        Err(error) => panic!(
            "worker publication timed out: {error}; job={:?}; reservations={:?}",
            db.get_product_creation_job(&request).await,
            db.get_product_creation_resource_reservations(&request)
                .await,
        ),
    };
    assert!(phoenix_core::git::test_command(&[])
        .args(["remote", "remove", "origin"])
        .current_dir(&source)
        .status()
        .unwrap()
        .success());
    if multi {
        let provisioning_generation: i64 = sqlx::query_scalar(
            "SELECT generation FROM project_parent_first_preparations WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(provisioning_generation > first.claim_generation);
        assert!(job.claim_generation > provisioning_generation);
        let reservations: Vec<(String, i64, String)> = sqlx::query_as("SELECT id, generation, status FROM product_creation_resource_reservations WHERE request_id = ?1 ORDER BY id")
            .bind(&request).fetch_all(db.pool()).await.unwrap();
        assert_eq!(
            reservations,
            vec![
                (
                    format!("{request}:project-root:0"),
                    provisioning_generation,
                    "present".into()
                ),
                (
                    format!("{request}:project-root:1"),
                    provisioning_generation,
                    "present".into()
                ),
            ]
        );
    }
    assert!(job.claim_generation > first.claim_generation);
    let id = job.published_conversation_id.unwrap();
    let conversation = db.get_conversation(&id).await.unwrap();
    assert!(!conversation.archived);
    assert_eq!(std::path::Path::new(&conversation.cwd), workspace);
    assert_eq!(
        workspace.file_name().unwrap(),
        conversation.product_conversation_id.as_str()
    );
    let plan = db.managed_project_plan(&request).await.unwrap();
    let target_root = plan
        .roots()
        .iter()
        .find(|r| match r {
            phoenix_db::ManagedProjectRoot::Checkout {
                source: captured, ..
            } => captured == if multi { &second_source } else { &source },
            phoenix_db::ManagedProjectRoot::Shared { .. } => false,
        })
        .expect("captured target checkout identity");
    let first_checkout = checkout.clone();
    let checkout = workspace.join(target_root.exposure());
    let target_leaf = std::path::Path::new("keep");
    let target_path = format!("{}/{}", target_root.exposure(), target_leaf.display());
    let shared_exposure = workspace.join(plan.shared().expect("captured shared root").exposure());
    assert!(std::fs::symlink_metadata(&shared_exposure)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_link(&shared_exposure).unwrap(), shared);
    assert_eq!(
        std::fs::canonicalize(std::path::Path::new(&conversation.cwd).join(target_root.exposure()))
            .unwrap(),
        checkout
    );
    assert_eq!(
        std::fs::canonicalize(
            std::path::Path::new(&conversation.cwd)
                .join(plan.shared().expect("captured shared root").exposure())
        )
        .unwrap(),
        shared
    );
    phoenix_time::timer::timeout(std::time::Duration::from_secs(120), wake_rx)
        .await
        .expect("worker delivery wake did not finish")
        .expect("worker delivery wake signal dropped")
        .expect("worker delivery wake failed");
    if phoenix_time::timer::timeout(std::time::Duration::from_secs(120), gate.entered.notified())
        .await
        .is_err()
    {
        let handle = state.runtime.private_project_test_handle(&id).await;
        let phase = handle
            .as_ref()
            .map(|handle| format!("{:?}", handle.state_rx.borrow().phase));
        panic!("initial objective never reached the provider; phase={phase:?}; job={:?}; messages={:?}", db.get_product_creation_job(&request).await.unwrap(), db.get_messages(&id).await.unwrap());
    }
    let receipt: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM steering_acceptance_receipts WHERE conversation_id=?1 AND message_id=?2")
        .bind(&id).bind(&request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(receipt, 1);
    assert_eq!(
        db.verify_published_managed_project_workspace(&request)
            .await
            .unwrap(),
        conversation.cwd
    );
    assert!(db
        .verify_published_direct_project_workspace(&request)
        .await
        .is_err());
    assert!(db
        .prepare_private_project_followup(&id, &request, "followup")
        .await
        .is_err());
    let wrong_binding = db
        .prepare_fixture_managed_project_followup(
            &uuid::Uuid::new_v4().to_string(),
            &request,
            "followup",
        )
        .await
        .unwrap_err();
    assert!(wrong_binding
        .to_string()
        .contains("private Project follow-up binding is invalid"));
    let handle = state
        .runtime
        .private_project_test_handle(&id)
        .await
        .expect("initial objective runtime missing after provider entry");
    let mut phases = handle.state_rx.clone();
    let initial_messages = phoenix_time::timer::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let phase = phases.borrow_and_update().phase.clone();
            let messages = db.get_messages(&id).await.unwrap();
            let agents = messages.iter().filter(|m| m.message_type == phoenix_core::domain::db_schema::MessageType::Agent).count();
            if phase == crate::state_machine::ConvState::Idle && agents > 0 {
                break messages;
            }
            if matches!(phase, crate::state_machine::ConvState::Failed { .. } | crate::state_machine::ConvState::CreationFailed { .. } | crate::state_machine::ConvState::Error { .. }) {
                panic!("initial objective failed at {phase:?}; messages={messages:?}");
            }
            phases.changed().await.unwrap_or_else(|error| panic!("initial objective runtime ended at {phase:?}: {error}; messages={messages:?}"));
        }
    }).await.unwrap_or_else(|_| panic!("initial objective failed to settle; phase={:?}", phases.borrow().phase));
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        initial_messages
            .iter()
            .filter(|m| m.message_id == request
                && m.message_type == phoenix_core::domain::db_schema::MessageType::User)
            .count(),
        1
    );
    assert_eq!(
        initial_messages
            .iter()
            .filter(|m| m.message_type == phoenix_core::domain::db_schema::MessageType::Agent)
            .count(),
        1
    );
    assert_eq!(initial_messages.len(), 2);
    assert!(
        matches!(&initial_messages[0].content, phoenix_core::domain::db_schema::MessageContent::User(user)
        if user.text == "[[scenario:plain_text]] [[ttft:0]] Project member")
    );
    assert!(
        matches!(&initial_messages[1].content, phoenix_core::domain::db_schema::MessageContent::Agent(blocks)
        if matches!(blocks.as_slice(), [phoenix_core::domain::llm_types::ContentBlock::Text { text }] if text == "I've analyzed the situation and here's what I found."))
    );
    state
        .runtime
        .evict_runtime(&id, crate::runtime::EvictionReason::SteeringReconciliation)
        .await;
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), handle.event_tx.closed())
        .await
        .expect("initial runtime did not retire");
    drop(handle);
    assert_eq!(gate.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let initial_history = serde_json::to_value(db.get_messages(&id).await.unwrap()).unwrap();
    assert_eq!(initial_history.as_array().unwrap().len(), 2);
    let expected_cwd = conversation.cwd.clone();
    state
        .runtime
        .signal_fatal_local_authority("private worker test shutdown");
    let weak = std::sync::Arc::downgrade(&state.runtime);
    drop(state);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
        while weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    *crate::runtime::creation_worker::PRIVATE_WORKER_QUALIFICATION
        .lock()
        .unwrap() = None;
    drop(db);
    let mut reopened_db =
        phoenix_db::Database::open_migrated_for_test(root.join("db.sqlite").to_str().unwrap())
            .await
            .unwrap();
    #[cfg(target_os = "linux")]
    {
        reopened_db = reopened_db
            .with_qualification_composition_parent(&parent)
            .unwrap();
    }
    #[cfg(target_os = "macos")]
    {
        reopened_db = reopened_db
            .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
            .unwrap();
    }
    let mut edit_provider = std::sync::Arc::new(ProjectEditLlm(
        std::sync::atomic::AtomicUsize::new(0),
        FixtureEdit::Managed,
        std::sync::OnceLock::new(),
        Some(target_path.clone()),
    ));
    let mut followup_state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        reopened_db.clone(),
        edit_provider.clone(),
    );
    assert!(edit_provider
        .2
        .set((
            std::sync::Arc::downgrade(&followup_state.runtime),
            id.clone()
        ))
        .is_ok());
    followup_state
        .runtime
        .start_direct_turn_worker()
        .await
        .unwrap();
    let followup_service = crate::send_chat_service::SendChatApplicationService::new(
        reopened_db.clone(),
        followup_state.runtime.clone(),
    );
    let followup = crate::send_chat_service::SendChatRequest {
        conversation_id: id.clone(),
        origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
        text: FixtureEdit::Managed.text().into(),
        message_id: uuid::Uuid::new_v4().to_string(),
        images: vec![],
        files: vec![],
        user_agent: None,
        expansion_policy: crate::send_chat_service::MessageExpansionPolicy::LiteralText,
    };
    assert!(matches!(
        followup_service.send(followup.clone()).await.unwrap(),
        crate::send_chat_service::SendChatOutcome::Rejected {
            code: "project_private_admission",
            ..
        }
    ));
    let enrolled: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM managed_project_members WHERE request_id = ?1)",
    )
    .bind(&request)
    .fetch_one(reopened_db.pool())
    .await
    .unwrap();
    assert!(!enrolled);
    let source_index_before = std::fs::read(source.join(".git/index")).unwrap();
    let sibling_git_index = phoenix_core::git::test_command(&[])
        .args(["rev-parse", "--git-path", "index"])
        .current_dir(&sibling)
        .output()
        .unwrap();
    assert!(sibling_git_index.status.success());
    let sibling_index_path =
        std::path::PathBuf::from(String::from_utf8(sibling_git_index.stdout).unwrap().trim());
    let sibling_index_before = std::fs::read(&sibling_index_path).unwrap();
    let fixture_managed_root = std::fs::canonicalize(&checkout).unwrap();
    let fixture_managed_identity =
        crate::project_root_observation::checkout_identity(&fixture_managed_root).unwrap();
    let fixture_root = temp
        .dir
        .take()
        .expect("fixture temp directory remains owned until authority creation");
    let fixture_authority = crate::runtime::PrivateProjectFixtureAuthority::for_fixture_root(
        fixture_root,
        temp.safe_to_remove.clone(),
        &fixture_managed_root,
        fixture_managed_identity,
        target_leaf,
    )
    .unwrap();
    if multi {
        let trigger_names = [
            "project_capture_roots_immutable_update",
            "project_capture_bound_update",
        ];
        let mut trigger_sql = Vec::new();
        for name in trigger_names {
            let definition: String = sqlx::query_scalar(
                "SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = ?1",
            )
            .bind(name)
            .fetch_one(reopened_db.pool())
            .await
            .unwrap();
            trigger_sql.push(definition);
        }
        let original_path: String = sqlx::query_scalar("SELECT resolved_path FROM product_creation_project_roots WHERE request_id = ?1 AND ordinal = ?2")
            .bind(&request).bind(target_root.ordinal()).fetch_one(reopened_db.pool()).await.unwrap();
        assert!(sqlx::query("UPDATE product_creation_project_roots SET resolved_path = ?1 WHERE request_id = ?2 AND ordinal = ?3")
            .bind(source.to_str().unwrap()).bind(&request).bind(target_root.ordinal()).execute(reopened_db.pool()).await.is_err(), "published capture must be immutable before fault injection");
        for (drop_sql, expected_error) in [
            (
                "DROP TRIGGER project_capture_roots_immutable_update",
                "published project capture is immutable",
            ),
            (
                "DROP TRIGGER project_capture_bound_update",
                "Project capture root is immutable",
            ),
        ] {
            let mut tx = reopened_db.pool().begin().await.unwrap();
            sqlx::query(drop_sql).execute(&mut *tx).await.unwrap();
            let error = sqlx::query("UPDATE product_creation_project_roots SET resolved_path = ?1 WHERE request_id = ?2 AND ordinal = ?3")
                .bind(source.to_str().unwrap()).bind(&request).bind(target_root.ordinal()).execute(&mut *tx).await.unwrap_err();
            assert!(
                error.to_string().contains(expected_error),
                "unexpected guard failure: {error}"
            );
            tx.rollback().await.unwrap();
        }
        {
            let mut tx = reopened_db.pool().begin().await.unwrap();
            for drop_sql in [
                "DROP TRIGGER project_capture_roots_immutable_update",
                "DROP TRIGGER project_capture_bound_update",
            ] {
                sqlx::query(drop_sql).execute(&mut *tx).await.unwrap();
            }
            sqlx::query("UPDATE product_creation_project_roots SET resolved_path = ?1 WHERE request_id = ?2 AND ordinal = ?3")
            .bind(source.to_str().unwrap()).bind(&request).bind(target_root.ordinal()).execute(&mut *tx).await.unwrap();
            let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM valid_project_workspace_bindings WHERE request_id = ?1)",
        )
        .bind(&request)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
            assert!(!valid, "substituted captured mapping must fail closed");
            tx.rollback().await.unwrap();
        }
        let mut tx = reopened_db.pool().begin().await.unwrap();
        for drop_sql in [
            "DROP TRIGGER project_capture_roots_immutable_update",
            "DROP TRIGGER project_capture_bound_update",
        ] {
            sqlx::query(drop_sql).execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        sqlx::query("UPDATE product_creation_project_roots SET resolved_path = ?1 WHERE request_id = ?2 AND ordinal = ?3")
            .bind(source.to_str().unwrap()).bind(&request).bind(target_root.ordinal()).execute(reopened_db.pool()).await.unwrap();
        assert!(followup_service
            .send_private_project_followup(followup.clone(), &request, &fixture_authority)
            .await
            .is_err());
        assert_eq!(
            std::fs::read_to_string(first_checkout.join(target_leaf)).unwrap(),
            "git-content"
        );
        assert_eq!(
            std::fs::read_to_string(checkout.join(target_leaf)).unwrap(),
            "git-content"
        );
        let mut tx = reopened_db.pool().begin().await.unwrap();
        sqlx::query("UPDATE product_creation_project_roots SET resolved_path = ?1 WHERE request_id = ?2 AND ordinal = ?3")
            .bind(&original_path).bind(&request).bind(target_root.ordinal()).execute(&mut *tx).await.unwrap();
        for definition in &trigger_sql {
            sqlx::query(sqlx::AssertSqlSafe(definition.as_str()))
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        let restored_path: String = sqlx::query_scalar("SELECT resolved_path FROM product_creation_project_roots WHERE request_id = ?1 AND ordinal = ?2")
            .bind(&request).bind(target_root.ordinal()).fetch_one(reopened_db.pool()).await.unwrap();
        assert_eq!(restored_path, original_path);
        for (name, definition) in trigger_names.into_iter().zip(&trigger_sql) {
            let restored: String = sqlx::query_scalar(
                "SELECT sql FROM sqlite_schema WHERE type = 'trigger' AND name = ?1",
            )
            .bind(name)
            .fetch_one(reopened_db.pool())
            .await
            .unwrap();
            assert_eq!(&restored, definition);
        }
        assert!(sqlx::query("UPDATE product_creation_project_roots SET resolved_path = ?1 WHERE request_id = ?2 AND ordinal = ?3")
            .bind(source.to_str().unwrap()).bind(&request).bind(target_root.ordinal()).execute(reopened_db.pool()).await.is_err(), "restored guards must refuse substitution");
    }
    assert!(followup_service
        .send_private_project_followup(
            followup.clone(),
            &uuid::Uuid::new_v4().to_string(),
            &fixture_authority,
        )
        .await
        .is_err());
    phoenix_db::list_write::query("UPDATE conversations SET archived = 1 WHERE id = ?1")
        .bind(&id)
        .execute(reopened_db.pool())
        .await
        .unwrap();
    assert!(followup_service
        .send_private_project_followup(followup.clone(), &request, &fixture_authority)
        .await
        .is_err());
    phoenix_db::list_write::query("UPDATE conversations SET archived = 0 WHERE id = ?1")
        .bind(&id)
        .execute(reopened_db.pool())
        .await
        .unwrap();
    let shared_sentinel_before = std::fs::read(shared.join("qualification-runtime-patch")).unwrap();
    let shared_before = std::fs::read(shared.join("keep")).unwrap();
    let displaced_checkout = workspace.join("displaced-checkout");
    std::fs::rename(&checkout, &displaced_checkout).unwrap();
    std::fs::create_dir(&checkout).unwrap();
    assert!(reopened_db
        .verify_published_project_workspace_for_qualification(&request)
        .await
        .is_err());
    assert!(followup_service
        .send_private_project_followup(followup.clone(), &request, &fixture_authority)
        .await
        .is_err());
    std::fs::remove_dir(&checkout).unwrap();
    std::fs::rename(&displaced_checkout, &checkout).unwrap();
    let displaced_link = workspace.join("displaced-shared");
    std::fs::rename(&shared_exposure, &displaced_link).unwrap();
    std::os::unix::fs::symlink(&shared, &shared_exposure).unwrap();
    assert!(reopened_db
        .verify_published_project_workspace_for_qualification(&request)
        .await
        .is_err());
    assert!(followup_service
        .send_private_project_followup(followup.clone(), &request, &fixture_authority)
        .await
        .is_err());
    std::fs::remove_file(&shared_exposure).unwrap();
    std::fs::rename(&displaced_link, &shared_exposure).unwrap();
    reopened_db
        .verify_published_project_workspace_for_qualification(&request)
        .await
        .unwrap();
    assert!(
        !followup_state
            .runtime
            .probe_private_followup_tool(&id, Some(u64::MAX))
            .await
    );
    let mut failed_followup = followup.clone();
    failed_followup.message_id = uuid::Uuid::new_v4().to_string();
    failed_followup.text = format!("Recovery canceled follow-up {}", failed_followup.message_id);
    let provider_calls_before_failure = edit_provider.0.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(provider_calls_before_failure, 0);
    let old_edit_provider = edit_provider.clone();
    let (probe, mut old_events) =
        crate::runtime::direct_turn_worker::RecoveryProbe::new(id.clone(), Some(2));
    *followup_state
        .runtime
        .direct_turn_recovery_probe
        .lock()
        .unwrap() = Some(probe);
    let history_before_failure =
        serde_json::to_value(reopened_db.get_messages(&id).await.unwrap()).unwrap();
    followup_state
        .runtime
        .inject_private_followup_binding_failure(&id)
        .await;
    sqlx::query("CREATE TRIGGER fail_private_followup_cancel BEFORE UPDATE OF terminal_kind ON durable_turns WHEN NEW.terminal_kind IS NOT OLD.terminal_kind BEGIN SELECT RAISE(ABORT, 'injected cancellation persistence failure'); END")
        .execute(reopened_db.pool()).await.unwrap();
    let failure = followup_service
        .send_private_project_followup(failed_followup.clone(), &request, &fixture_authority)
        .await;
    assert!(
        matches!(
            &failure,
            Err(crate::send_chat_service::SendChatServiceError::Internal(message))
                if message == "injected private Project binding failure"
        ),
        "expected injected private Project binding failure, got {failure:?}"
    );
    let still_active: (i64, Option<String>, i64, i64, Option<String>) = sqlx::query_as(
        "SELECT t.turn_id, t.terminal_kind, t.generation, t.owns_conversation, t.canonical_message_id FROM durable_turns t JOIN private_project_followup_turns p ON p.turn_id=t.turn_id WHERE t.conversation_id=?1 AND t.client_turn_key=?2"
    ).bind(&id).bind(&failed_followup.message_id).fetch_one(reopened_db.pool()).await.unwrap();
    assert_eq!(
        (
            &still_active.1,
            still_active.2,
            still_active.3,
            &still_active.4
        ),
        (&None, 0, 1, &None),
        "the committed private follow-up remains unbound before in-process manager replacement"
    );
    let turn_id = u64::try_from(still_active.0).unwrap();
    assert!(matches!(next_recovery_event(&mut old_events).await,
        RecoveryProbeEvent::RetryableCancellation { turn_id: observed, code: Some(code), message }
        if observed == turn_id && code == "1811" && message == "injected cancellation persistence failure"));
    assert!(matches!(next_recovery_event(&mut old_events).await,
        RecoveryProbeEvent::DispatchFinished { turn_id: observed, result: Err(error) }
        if observed == turn_id && error.contains("injected cancellation persistence failure")));
    followup_state.runtime.kick_direct_turn_worker();
    assert!(matches!(next_recovery_event(&mut old_events).await,
        RecoveryProbeEvent::ClaimPaused { turn_id: observed } if observed == turn_id));
    let orphan: OrphanClaim = sqlx::query_as(
        "SELECT a.workflow_id, a.effect_id, a.attempt_id, a.ordinal, a.generation, a.process_incarnation, a.status, e.status, e.capability_kind, l.lease_until FROM durable_turns t JOIN workflow_attempts a ON a.workflow_id=t.workflow_id JOIN workflow_effects e ON e.workflow_id=a.workflow_id AND e.effect_id=a.effect_id JOIN workflow_reclaimable_leases l ON l.workflow_id=a.workflow_id AND l.attempt_id=a.attempt_id WHERE t.turn_id=?1 AND a.status='Begun'",
    )
    .bind(still_active.0)
    .fetch_one(reopened_db.pool())
    .await
    .unwrap();
    assert_eq!((orphan.3, orphan.4), (1, 0));
    assert_eq!(
        (orphan.6.as_str(), orphan.7.as_str(), orphan.8.as_str()),
        ("Begun", "Executing", "ReclaimableObservation")
    );
    let failed_attempts: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT a.ordinal, a.process_incarnation, a.status FROM workflow_attempts a JOIN durable_turns t ON t.workflow_id=a.workflow_id WHERE t.turn_id=?1 ORDER BY a.ordinal",
    ).bind(still_active.0).fetch_all(reopened_db.pool()).await.unwrap();
    assert_eq!(
        failed_attempts,
        vec![
            (0, orphan.5, "AuthorityLost".into()),
            (1, orphan.5, "Begun".into())
        ]
    );
    let extended = sqlx::query(
        "UPDATE workflow_reclaimable_leases SET lease_until=?1 WHERE workflow_id=?2 AND attempt_id=?3 AND lease_until=?4",
    )
    .bind(i64::MAX)
    .bind(orphan.0)
    .bind(orphan.2)
    .bind(orphan.9)
    .execute(reopened_db.pool())
    .await
    .unwrap();
    assert_eq!(extended.rows_affected(), 1);
    let observed_lease_until: i64 = sqlx::query_scalar(
        "SELECT lease_until FROM workflow_reclaimable_leases WHERE workflow_id=?1 AND attempt_id=?2",
    )
    .bind(orphan.0)
    .bind(orphan.2)
    .fetch_one(reopened_db.pool())
    .await
    .unwrap();
    assert_eq!(observed_lease_until, i64::MAX);
    let lease_until = u64::try_from(observed_lease_until).unwrap();
    let contender = phoenix_db::workflow::ClaimAuthoritativeTurnInput {
        turn_id: phoenix_workflow::TurnAuthorityId(turn_id),
        workflow_id: phoenix_workflow::WorkflowId(u64::try_from(orphan.0).unwrap()),
        process_incarnation: phoenix_workflow::ProcessIncarnation(
            u64::try_from(orphan.5).unwrap().checked_add(1).unwrap(),
        ),
        now: phoenix_workflow::Timestamp(lease_until - 1),
        lease_until: phoenix_workflow::LeaseExpiry(lease_until),
    };
    let contested = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        reopened_db
            .workflow_repository()
            .claim_authoritative_turn(&contender),
    )
    .await
    .expect("live-lease contender timed out")
    .unwrap();
    assert_eq!(
        contested.outcome,
        phoenix_workflow::ClaimOutcome::AuthorityConflict
    );
    assert!(contested.authority.is_none());
    assert!(contested.attempt.is_none());
    assert_eq!(
        contested.canonical_turn.as_ref().map(|turn| turn.id),
        Some(phoenix_workflow::TurnAuthorityId(turn_id))
    );
    let attempts_while_live: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT a.ordinal, a.process_incarnation, a.status FROM workflow_attempts a JOIN durable_turns t ON t.workflow_id=a.workflow_id WHERE t.turn_id=?1 ORDER BY a.ordinal",
    ).bind(still_active.0).fetch_all(reopened_db.pool()).await.unwrap();
    assert_eq!(attempts_while_live, failed_attempts);
    let (live_receipts, live_deliveries): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM workflow_receipts WHERE workflow_id=?1), (SELECT count(*) FROM workflow_deliveries WHERE workflow_id=?1)",
    ).bind(orphan.0).fetch_one(reopened_db.pool()).await.unwrap();
    assert_eq!((live_receipts, live_deliveries), (0, 0));
    assert!(old_events.try_recv().is_err());
    followup_state
        .runtime
        .signal_fatal_local_authority("follow-up binding-failure manager replacement");
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        followup_state.runtime.fence_fatal_local_authority(),
    )
    .await
    .expect("prior manager drain timed out");
    let prior_runtime = std::sync::Arc::downgrade(&followup_state.runtime);
    drop(followup_service);
    drop(followup_state);
    assert!(matches!(
        next_recovery_event(&mut old_events).await,
        RecoveryProbeEvent::WorkerJoined { success: true }
    ));
    assert!(matches!(
        next_recovery_event(&mut old_events).await,
        RecoveryProbeEvent::ManagerDropped
    ));
    assert!(prior_runtime.upgrade().is_none());
    // Force expiry of the observed orphan only after the old worker and manager stop.
    // An in-process replacement worker must perform the actual reclaim and cancellation.
    let expired = sqlx::query(
        "UPDATE workflow_reclaimable_leases SET lease_until=0 WHERE workflow_id=?1 AND attempt_id=?2 AND lease_until=?3 AND EXISTS (SELECT 1 FROM workflow_attempts a JOIN workflow_effects e ON e.workflow_id=a.workflow_id AND e.effect_id=a.effect_id WHERE a.workflow_id=?1 AND a.attempt_id=?2 AND a.process_incarnation=?4 AND a.status='Begun' AND e.status='Executing' AND e.capability_kind='ReclaimableObservation')",
    )
    .bind(orphan.0)
    .bind(orphan.2)
    .bind(observed_lease_until)
    .bind(orphan.5)
    .execute(reopened_db.pool())
    .await
    .unwrap();
    assert_eq!(expired.rows_affected(), 1);

    sqlx::query("DROP TRIGGER fail_private_followup_cancel")
        .execute(reopened_db.pool())
        .await
        .unwrap();
    reopened_db.pool().close().await;
    drop(reopened_db);
    let mut reopened_db =
        phoenix_db::Database::open_migrated_for_test(root.join("db.sqlite").to_str().unwrap())
            .await
            .unwrap();
    #[cfg(target_os = "linux")]
    {
        reopened_db = reopened_db
            .with_qualification_composition_parent(&parent)
            .unwrap();
    }
    #[cfg(target_os = "macos")]
    {
        reopened_db = reopened_db
            .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
            .unwrap();
    }
    let recovery_provider = std::sync::Arc::new(RecoveryPositiveLlm::default());
    followup_state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        reopened_db.clone(),
        recovery_provider.clone(),
    );
    assert!(prior_runtime.upgrade().is_none());
    let (replacement_probe, mut replacement_events) =
        crate::runtime::direct_turn_worker::RecoveryProbe::new(id.clone(), None);
    *followup_state
        .runtime
        .direct_turn_recovery_probe
        .lock()
        .unwrap() = Some(replacement_probe);
    followup_state
        .runtime
        .start_direct_turn_worker()
        .await
        .unwrap();
    let replacement_event = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        replacement_events.recv(),
    )
    .await;
    if replacement_event.is_err() {
        report_unbound_recovery_timeout(&reopened_db, still_active.0).await;
    }
    assert!(
        matches!(replacement_event, Ok(Some(RecoveryProbeEvent::DispatchFinished {
        turn_id: observed, result: Ok(())
    })) if observed == turn_id)
    );
    let failed: (i64, String, i64, i64, Option<String>, i64) = sqlx::query_as(
        "SELECT t.turn_id, t.terminal_kind, t.generation, t.owns_conversation, t.canonical_message_id, t.materialized FROM durable_turns t JOIN private_project_followup_turns p ON p.turn_id=t.turn_id WHERE t.conversation_id=?1 AND t.client_turn_key=?2"
    ).bind(&id).bind(&failed_followup.message_id).fetch_one(reopened_db.pool()).await.unwrap();
    assert_eq!(failed.0, still_active.0);
    assert_eq!(
        (&failed.1, failed.2, failed.3, &failed.4, failed.5),
        (&"Cancelled".to_string(), 1, 0, &None, 0)
    );
    let recovery_service = crate::send_chat_service::SendChatApplicationService::new(
        reopened_db.clone(),
        followup_state.runtime.clone(),
    );
    assert!(matches!(
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(60),
            recovery_service.send_private_project_followup(
                failed_followup.clone(),
                &request,
                &fixture_authority,
            ),
        )
        .await
        .expect("recovering manager canceled follow-up replay timed out")
        .unwrap(),
        crate::send_chat_service::SendChatOutcome::Rejected {
            code: "turn_terminal",
            ..
        }
    ));
    assert!(followup_state
        .runtime
        .fatal_local_authority_receiver()
        .borrow()
        .is_none());

    let mut positive = followup.clone();
    positive.message_id = uuid::Uuid::new_v4().to_string();
    positive.text = format!("Recovery positive follow-up {}", positive.message_id);
    let positive_canonical_id = format!("{}:{}", id, positive.message_id);
    assert!(matches!(
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(60),
            recovery_service.send_private_project_followup(
                positive.clone(),
                &request,
                &fixture_authority,
            ),
        )
        .await
        .expect("recovering manager positive follow-up delivery timed out")
        .unwrap(),
        crate::send_chat_service::SendChatOutcome::Delivered
    ));
    let positive_turn: PositiveTurn =
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
            loop {
                let turn: Option<PositiveTurn> = sqlx::query_as(
                    "SELECT t.turn_id, t.terminal_kind, t.owns_conversation, t.canonical_message_id, t.materialized FROM durable_turns t JOIN private_project_followup_turns p ON p.turn_id=t.turn_id WHERE t.conversation_id=?1 AND t.client_turn_key=?2"
                ).bind(&id).bind(&positive.message_id).fetch_optional(reopened_db.pool()).await.unwrap();
                if let Some(turn) = turn {
                    if turn.1.is_some() && turn.2 == 0 {
                        break turn;
                    }
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("new follow-up on recovering manager did not terminate");
    assert!(matches!(
        next_recovery_event(&mut replacement_events).await,
        RecoveryProbeEvent::DispatchFinished { turn_id: observed, result: Ok(()) }
            if observed == u64::try_from(positive_turn.0).unwrap()
    ));
    assert_ne!(positive_turn.0, failed.0);
    assert_eq!(
        (
            positive_turn.1.as_deref(),
            positive_turn.2,
            positive_turn.3.as_deref(),
            positive_turn.4
        ),
        (
            Some("Completed"),
            0,
            Some(positive_canonical_id.as_str()),
            1
        )
    );
    let completed_messages = reopened_db.get_messages(&id).await.unwrap();
    assert!(completed_messages.iter().any(|message| matches!(&message.content,
        phoenix_core::domain::db_schema::MessageContent::Agent(blocks)
            if matches!(blocks.as_slice(), [phoenix_core::domain::llm_types::ContentBlock::Text { text }] if text == RECOVERY_POSITIVE_REPLY))));
    let handle = phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        followup_state.runtime.private_project_test_handle(&id),
    )
    .await
    .expect("recovering manager runtime lookup timed out")
    .expect("recovering manager did not retain the positive follow-up runtime");
    let mut phases = handle.state_rx.clone();
    drop(handle);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
        loop {
            if phases.borrow_and_update().phase == crate::state_machine::ConvState::Idle {
                break;
            }
            phases
                .changed()
                .await
                .expect("positive follow-up runtime ended before becoming idle");
        }
    })
    .await
    .expect("positive follow-up runtime did not publish idle");
    drop(phases);
    assert!(followup_state
        .runtime
        .fatal_local_authority_receiver()
        .borrow()
        .is_none());
    followup_state
        .runtime
        .signal_fatal_local_authority("follow-up recovery observation complete");
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        followup_state.runtime.fence_fatal_local_authority(),
    )
    .await
    .expect("replacement manager drain timed out");
    let replacement_runtime = std::sync::Arc::downgrade(&followup_state.runtime);
    drop(recovery_service);
    drop(followup_state);
    assert!(matches!(
        next_recovery_event(&mut replacement_events).await,
        RecoveryProbeEvent::WorkerJoined { success: true }
    ));
    assert!(matches!(
        next_recovery_event(&mut replacement_events).await,
        RecoveryProbeEvent::ManagerDropped
    ));
    assert!(replacement_runtime.upgrade().is_none());
    let failed_after: (String, i64, i64, Option<String>, i64) = sqlx::query_as(
        "SELECT terminal_kind, generation, owns_conversation, canonical_message_id, materialized FROM durable_turns WHERE turn_id=?1",
    )
    .bind(failed.0)
    .fetch_one(reopened_db.pool())
    .await
    .unwrap();
    assert_eq!(failed_after, ("Cancelled".into(), 1, 0, None, 0));
    let attempts: Vec<(i64, i64, i64, String)> = sqlx::query_as(
        "SELECT a.attempt_id, a.ordinal, a.process_incarnation, a.status FROM workflow_attempts a JOIN durable_turns t ON t.workflow_id=a.workflow_id WHERE t.turn_id=?1 ORDER BY a.ordinal",
    )
    .bind(still_active.0)
    .fetch_all(reopened_db.pool())
    .await
    .unwrap();
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0].3, "AuthorityLost");
    assert_eq!(
        attempts[1],
        (orphan.2, orphan.3, orphan.5, "AuthorityLost".into())
    );
    assert_eq!(attempts[2].1, orphan.3 + 1);
    assert_ne!(attempts[2].2, orphan.5);
    assert_eq!(attempts[2].3, "AuthorityLost");
    let (receipts, deliveries): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM workflow_receipts WHERE workflow_id=?1), (SELECT count(*) FROM workflow_deliveries WHERE workflow_id=?1)",
    ).bind(orphan.0).fetch_one(reopened_db.pool()).await.unwrap();
    assert_eq!((receipts, deliveries), (0, 0));
    assert_eq!(
        old_edit_provider
            .0
            .load(std::sync::atomic::Ordering::SeqCst),
        provider_calls_before_failure
    );
    assert_eq!(
        recovery_provider
            .calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    {
        use phoenix_core::domain::llm_types::{ContentBlock, MessageRole};

        let requests = recovery_provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let provider_request = &requests[0];
        let user = provider_request
            .messages
            .iter()
            .rev()
            .find(|message| message.role == MessageRole::User)
            .expect("positive request must contain a user message");
        assert_eq!(
            user.source_message_id.as_deref(),
            Some(positive_canonical_id.as_str())
        );
        assert_eq!(
            user.content,
            vec![ContentBlock::Text {
                text: positive.text.clone()
            }]
        );
        let entire_request = format!("{provider_request:?}");
        assert!(
            !entire_request.contains(&failed_followup.message_id),
            "canceled message ID appeared in provider request"
        );
        assert!(
            !entire_request.contains(&failed_followup.text),
            "canceled message text appeared in provider request"
        );
    }
    let history_after_recovery = reopened_db.get_messages(&id).await.unwrap();
    let history_after_recovery_json = serde_json::to_value(&history_after_recovery).unwrap();
    let history_rows = history_after_recovery_json.as_array().unwrap();
    let prefix = history_before_failure.as_array().unwrap();
    assert_eq!(history_rows.len(), prefix.len() + 2);
    assert_eq!(&history_rows[..prefix.len()], prefix.as_slice());
    let new_messages = &history_after_recovery[prefix.len()..];
    assert_eq!(new_messages[0].message_id, positive_canonical_id);
    assert!(matches!(&new_messages[0].content,
        phoenix_core::domain::db_schema::MessageContent::User(user) if user.text == positive.text));
    assert!(matches!(&new_messages[1].content,
        phoenix_core::domain::db_schema::MessageContent::Agent(blocks)
            if matches!(blocks.as_slice(), [phoenix_core::domain::llm_types::ContentBlock::Text { text }] if text == RECOVERY_POSITIVE_REPLY)));
    assert!(!history_after_recovery
        .iter()
        .any(|message| message.message_id == format!("{}:{}", id, failed_followup.message_id)));
    assert_eq!(
        std::fs::read_to_string(checkout.join("keep")).unwrap(),
        "git-content"
    );
    assert_eq!(std::fs::read(shared.join("keep")).unwrap(), shared_before);
    assert_eq!(
        std::fs::read_to_string(first_checkout.join(target_leaf)).unwrap(),
        "git-content"
    );
    assert_eq!(
        std::fs::read_to_string(source.join(target_leaf)).unwrap(),
        "git-content"
    );
    assert_eq!(
        std::fs::read_to_string(sibling.join(target_leaf)).unwrap(),
        "git-content"
    );
    assert_eq!(
        std::fs::read(source.join(".git/index")).unwrap(),
        source_index_before
    );
    assert_eq!(
        std::fs::read(&sibling_index_path).unwrap(),
        sibling_index_before
    );
    assert_eq!(
        std::fs::read(shared.join("qualification-runtime-patch")).unwrap(),
        shared_sentinel_before
    );
    if multi {
        assert_eq!(
            std::fs::read_to_string(second_source.join(target_leaf)).unwrap(),
            "git-content"
        );
        assert_eq!(
            std::fs::read(second_source.join(".git/index")).unwrap(),
            *second_index_before.as_ref().unwrap()
        );
    }
    edit_provider = std::sync::Arc::new(ProjectEditLlm(
        std::sync::atomic::AtomicUsize::new(0),
        FixtureEdit::Managed,
        std::sync::OnceLock::new(),
        Some(target_path.clone()),
    ));
    followup_state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        reopened_db.clone(),
        edit_provider.clone(),
    );
    assert!(edit_provider
        .2
        .set((
            std::sync::Arc::downgrade(&followup_state.runtime),
            id.clone()
        ))
        .is_ok());
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(30),
        followup_state.runtime.start_direct_turn_worker(),
    )
    .await
    .expect("follow-up continuation worker startup timed out")
    .unwrap();
    let mut followup_service = crate::send_chat_service::SendChatApplicationService::new(
        reopened_db.clone(),
        followup_state.runtime.clone(),
    );
    assert!(matches!(
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(60),
            followup_service.send_private_project_followup(
                failed_followup.clone(),
                &request,
                &fixture_authority,
            ),
        )
        .await
        .expect("fresh manager canceled follow-up replay timed out")
        .unwrap(),
        crate::send_chat_service::SendChatOutcome::Rejected {
            code: "turn_terminal",
            ..
        }
    ));
    let failed_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM durable_turns WHERE conversation_id=?1 AND client_turn_key=?2",
    )
    .bind(&id)
    .bind(&failed_followup.message_id)
    .fetch_one(reopened_db.pool())
    .await
    .unwrap();
    assert_eq!(failed_count, 1);

    if multi {
        let wrong_ordinal_path = first_checkout.join(target_leaf);
        let first_checkout_before = std::fs::read(&wrong_ordinal_path).unwrap();
        let mut wrong_ordinal = followup.clone();
        wrong_ordinal.message_id = uuid::Uuid::new_v4().to_string();
        wrong_ordinal.text = WRONG_ORDINAL_TEXT.into();
        assert!(matches!(
            followup_service
                .send_private_project_followup(wrong_ordinal, &request, &fixture_authority)
                .await
                .unwrap(),
            crate::send_chat_service::SendChatOutcome::Delivered
        ));
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
            loop {
                let messages = reopened_db.get_messages(&id).await.unwrap();
                let done = messages.iter().any(|message| matches!(&message.content,
                    phoenix_core::domain::db_schema::MessageContent::Agent(blocks)
                    if blocks.iter().any(|block| matches!(block, phoenix_core::domain::llm_types::ContentBlock::Text { text } if text == "The wrong-ordinal edit was refused; no fallback was attempted."))));
                let active = reopened_db.workflow_repository().load_active_runtime_turn(
                    &phoenix_workflow::ConversationAuthority(id.clone()),
                ).await.unwrap();
                if done && active.is_none() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }).await.expect("wrong-ordinal refusal did not complete");
        assert_eq!(
            std::fs::read(&wrong_ordinal_path).unwrap(),
            first_checkout_before
        );
        assert_eq!(
            edit_provider.0.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "wrong-ordinal tool attempt must be refused without fallback"
        );
    }

    if multi {
        let history_before_fresh_edit =
            serde_json::to_value(reopened_db.get_messages(&id).await.unwrap()).unwrap();
        let wrong_ordinal_sentinel = std::fs::read(first_checkout.join(target_leaf)).unwrap();
        followup_state
            .runtime
            .signal_fatal_local_authority("wrong-ordinal fixture runtime restart");
        let prior_runtime = std::sync::Arc::downgrade(&followup_state.runtime);
        drop(followup_service);
        drop(followup_state);
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
            while prior_runtime.upgrade().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("wrong-ordinal runtime did not shut down before fresh edit");
        reopened_db.pool().close().await;
        drop(reopened_db);
        reopened_db =
            phoenix_db::Database::open_migrated_for_test(root.join("db.sqlite").to_str().unwrap())
                .await
                .unwrap();
        #[cfg(target_os = "linux")]
        {
            reopened_db = reopened_db
                .with_qualification_composition_parent(&parent)
                .unwrap();
        }
        #[cfg(target_os = "macos")]
        {
            reopened_db = reopened_db
                .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
                .unwrap();
        }
        assert_eq!(
            serde_json::to_value(reopened_db.get_messages(&id).await.unwrap()).unwrap(),
            history_before_fresh_edit,
            "database reopen must preserve the wrong-ordinal exchange history"
        );
        assert_eq!(
            std::fs::read(first_checkout.join(target_leaf)).unwrap(),
            wrong_ordinal_sentinel,
            "wrong-ordinal checkout sentinel changed before the fresh edit"
        );
        edit_provider = std::sync::Arc::new(ProjectEditLlm(
            std::sync::atomic::AtomicUsize::new(0),
            FixtureEdit::Managed,
            std::sync::OnceLock::new(),
            Some(target_path.clone()),
        ));
        followup_state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
            reopened_db.clone(),
            edit_provider.clone(),
        );
        assert!(prior_runtime.upgrade().is_none());
        assert!(edit_provider
            .2
            .set((
                std::sync::Arc::downgrade(&followup_state.runtime),
                id.clone(),
            ))
            .is_ok());
        followup_state
            .runtime
            .start_direct_turn_worker()
            .await
            .unwrap();
        followup_service = crate::send_chat_service::SendChatApplicationService::new(
            reopened_db.clone(),
            followup_state.runtime.clone(),
        );
        assert_eq!(
            edit_provider.0.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "fresh runtime must not run before the positive edit"
        );
    }

    let outcome = followup_service
        .send_private_project_followup(followup.clone(), &request, &fixture_authority)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        crate::send_chat_service::SendChatOutcome::Delivered
    ));
    let classified: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM private_project_followup_turns p JOIN durable_turns t ON t.turn_id = p.turn_id WHERE t.conversation_id = ?1 AND t.client_turn_key = ?2",
    ).bind(&id).bind(&followup.message_id).fetch_one(reopened_db.pool()).await.unwrap();
    assert_eq!(classified, 1);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let messages = reopened_db.get_messages(&id).await.unwrap();
            let done = messages.iter().any(|m| matches!(&m.content,
                phoenix_core::domain::db_schema::MessageContent::Agent(blocks) if blocks.iter().any(|b| matches!(b, phoenix_core::domain::llm_types::ContentBlock::Text { text } if text == FixtureEdit::Managed.reply()))));
            let active = reopened_db.workflow_repository().load_active_runtime_turn(
                &phoenix_workflow::ConversationAuthority(id.clone()),
            ).await.unwrap();
            if done && active.is_none() { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("private follow-up did not complete");
    assert!(
        !followup_state
            .runtime
            .probe_private_followup_tool(&id, Some(u64::MAX))
            .await
    );
    assert!(
        !followup_state
            .runtime
            .probe_private_followup_tool(&id, None)
            .await
    );
    assert_eq!(edit_provider.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(
        std::fs::read_to_string(checkout.join("keep")).unwrap(),
        FixtureEdit::Managed.after()
    );
    assert_eq!(
        std::fs::read_to_string(source.join("keep")).unwrap(),
        "git-content"
    );
    assert_eq!(
        std::fs::read(source.join(".git/index")).unwrap(),
        source_index_before
    );
    assert_eq!(
        std::fs::read(&sibling_index_path).unwrap(),
        sibling_index_before
    );
    if multi {
        assert_eq!(
            std::fs::read_to_string(first_checkout.join(target_leaf)).unwrap(),
            "git-content"
        );
        assert_eq!(
            std::fs::read_to_string(second_source.join(target_leaf)).unwrap(),
            "git-content"
        );
        assert_eq!(
            std::fs::read(second_source.join(".git/index")).unwrap(),
            second_index_before.clone().unwrap()
        );
    }
    assert_eq!(
        std::fs::read_to_string(sibling.join("keep")).unwrap(),
        "git-content"
    );
    assert_eq!(std::fs::read(shared.join("keep")).unwrap(), shared_before);
    assert_eq!(
        std::fs::read(shared.join("qualification-runtime-patch")).unwrap(),
        shared_sentinel_before
    );
    // Keep A's registration resident while B commits but fails to bind. B must
    // settle under its own worker claim, and a subsequent C must still run.
    assert_eq!(
        followup_state
            .runtime
            .private_followup_registered_message(&id)
            .await
            .as_deref(),
        Some(followup.message_id.as_str())
    );
    let history_after_a =
        serde_json::to_value(reopened_db.get_messages(&id).await.unwrap()).unwrap();
    let mut unbound_b = followup.clone();
    unbound_b.message_id = uuid::Uuid::new_v4().to_string();
    followup_state
        .runtime
        .inject_private_followup_binding_failure(&id)
        .await;
    sqlx::query("CREATE TRIGGER fail_private_followup_cancel_again BEFORE UPDATE OF terminal_kind ON durable_turns WHEN NEW.terminal_kind IS NOT OLD.terminal_kind BEGIN SELECT RAISE(ABORT, 'injected cancellation persistence failure'); END")
        .execute(reopened_db.pool()).await.unwrap();
    let failure = followup_service
        .send_private_project_followup(unbound_b.clone(), &request, &fixture_authority)
        .await;
    assert!(
        matches!(
            &failure,
            Err(crate::send_chat_service::SendChatServiceError::Internal(message))
                if message == "injected private Project binding failure"
        ),
        "expected injected private Project binding failure, got {failure:?}"
    );
    sqlx::query("DROP TRIGGER fail_private_followup_cancel_again")
        .execute(reopened_db.pool())
        .await
        .unwrap();
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let terminal: Option<String> = sqlx::query_scalar("SELECT terminal_kind FROM durable_turns WHERE conversation_id=?1 AND client_turn_key=?2")
                .bind(&id).bind(&unbound_b.message_id).fetch_one(reopened_db.pool()).await.unwrap();
            if terminal.as_deref() == Some("Cancelled") { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("stale registration blocked unbound settlement");
    assert_eq!(edit_provider.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(
        serde_json::to_value(reopened_db.get_messages(&id).await.unwrap()).unwrap(),
        history_after_a
    );
    assert_eq!(
        std::fs::read_to_string(checkout.join("keep")).unwrap(),
        FixtureEdit::Managed.after()
    );
    let mut next_c = followup.clone();
    next_c.message_id = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        followup_service
            .send_private_project_followup(next_c, &request, &fixture_authority)
            .await
            .unwrap(),
        crate::send_chat_service::SendChatOutcome::Delivered
    ));
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let active = reopened_db
                .workflow_repository()
                .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(id.clone()))
                .await
                .unwrap();
            if edit_provider.0.load(std::sync::atomic::Ordering::SeqCst) == 4 && active.is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("valid follow-up after unbound settlement did not complete");
    assert_eq!(
        std::fs::read_to_string(checkout.join("keep")).unwrap(),
        "git-content-edited-edited"
    );

    let history_before_reopen =
        serde_json::to_value(reopened_db.get_messages(&id).await.unwrap()).unwrap();
    assert!(matches!(
        followup_service
            .send_private_project_followup(followup.clone(), &request, &fixture_authority)
            .await
            .unwrap(),
        crate::send_chat_service::SendChatOutcome::AlreadyPersisted
    ));
    assert_eq!(
        serde_json::to_value(reopened_db.get_messages(&id).await.unwrap()).unwrap(),
        history_before_reopen
    );
    assert!(matches!(
        followup_service.send(followup.clone()).await.unwrap(),
        crate::send_chat_service::SendChatOutcome::Rejected {
            code: "project_private_admission",
            ..
        }
    ));
    followup_state
        .runtime
        .signal_fatal_local_authority("follow-up qualification shutdown");
    let weak_followup = std::sync::Arc::downgrade(&followup_state.runtime);
    drop(followup_service);
    drop(followup_state);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
        while weak_followup.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    reopened_db.pool().close().await;
    drop(reopened_db);
    let mut reopened_db =
        phoenix_db::Database::open_migrated_for_test(root.join("db.sqlite").to_str().unwrap())
            .await
            .unwrap();
    #[cfg(target_os = "linux")]
    {
        reopened_db = reopened_db
            .with_qualification_composition_parent(&parent)
            .unwrap();
    }
    #[cfg(target_os = "macos")]
    {
        reopened_db = reopened_db
            .with_mac_qualification_parent_assuming_hosted_topology(&parent, &root)
            .unwrap();
    }
    if multi {
        assert_eq!(
            std::fs::read_to_string(first_checkout.join(target_leaf)).unwrap(),
            "git-content"
        );
        assert_eq!(
            std::fs::read_to_string(second_source.join(target_leaf)).unwrap(),
            "git-content"
        );
        assert_eq!(
            std::fs::read(second_source.join(".git/index")).unwrap(),
            second_index_before.clone().unwrap()
        );
        assert_eq!(
            std::fs::read_to_string(sibling.join(target_leaf)).unwrap(),
            "git-content"
        );
        assert_eq!(
            std::fs::read(&sibling_index_path).unwrap(),
            sibling_index_before
        );
        assert_eq!(
            std::fs::read(source.join(".git/index")).unwrap(),
            source_index_before
        );
        assert_eq!(std::fs::read(shared.join("keep")).unwrap(), shared_before);
        assert_eq!(
            std::fs::read(shared.join("qualification-runtime-patch")).unwrap(),
            shared_sentinel_before
        );
        assert_eq!(
            std::fs::read_to_string(checkout.join(target_leaf)).unwrap(),
            "git-content-edited-edited"
        );
        assert_eq!(
            std::fs::read_to_string(source.join(target_leaf)).unwrap(),
            "git-content"
        );
    }
    let persisted = reopened_db.get_messages(&id).await.unwrap();
    assert_eq!(
        serde_json::to_value(&persisted).unwrap(),
        history_before_reopen
    );
    let persisted_json = serde_json::to_value(&persisted).unwrap();
    let persisted_rows = persisted_json.as_array().unwrap();
    let original_rows = initial_history.as_array().unwrap();
    assert_eq!(
        &persisted_rows[..original_rows.len()],
        original_rows.as_slice()
    );
    let tool_use_count = persisted.iter().filter(|m| matches!(&m.content,
        phoenix_core::domain::db_schema::MessageContent::Agent(blocks) if blocks.iter().any(|b| matches!(b,
            phoenix_core::domain::llm_types::ContentBlock::ToolUse { id, name, input }
            if id == FixtureEdit::Managed.tool_id() && name == "patch" && input["path"] == target_path)))).count();
    assert_eq!(tool_use_count, 2);
    let canonical_followup_id: String = sqlx::query_scalar("SELECT canonical_message_id FROM durable_turns WHERE conversation_id=?1 AND client_turn_key=?2")
        .bind(&id).bind(&followup.message_id).fetch_one(reopened_db.pool()).await.unwrap();
    let user_count = persisted
        .iter()
        .filter(|m| m.message_id == canonical_followup_id)
        .count();
    assert_eq!(user_count, 1);
    let reply_count = persisted.iter().filter(|m| matches!(&m.content,
        phoenix_core::domain::db_schema::MessageContent::Agent(blocks) if blocks.iter().any(|b| matches!(b, phoenix_core::domain::llm_types::ContentBlock::Text { text } if text == FixtureEdit::Managed.reply())))).count();
    assert_eq!(reply_count, 2);
    let tool_count = persisted
        .iter()
        .filter(|m| {
            matches!(&m.content,
        phoenix_core::domain::db_schema::MessageContent::Tool(result)
            if result.tool_use_id == FixtureEdit::Managed.tool_id() && !result.is_error)
        })
        .count();
    assert_eq!(tool_count, 2);
    let reopen_gate = std::sync::Arc::new(QualificationGate::default());
    let reopened_state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        reopened_db.clone(),
        std::sync::Arc::new(ProjectQualificationLlm {
            gate: Some(reopen_gate.clone()),
            ..Default::default()
        }),
    );
    let reopened = reopened_db
        .verify_published_project_workspace_for_qualification(&request)
        .await
        .unwrap();
    assert_eq!(reopened, expected_cwd);
    assert_eq!(
        reopened_db.get_conversation(&id).await.unwrap().cwd,
        expected_cwd
    );
    assert_eq!(
        reopened_db
            .get_product_creation_resource_reservations(&request)
            .await
            .unwrap()[0]
            .resource_identity,
        first_checkout.to_str().unwrap()
    );
    let selected = crate::runtime::creation_worker::select_published_project_qualification(
        &reopened_state.runtime,
        &request,
    )
    .await
    .unwrap();
    let (outcome, private) = Box::pin(
        reopened_state
            .runtime
            .wake_published_project_qualification(selected),
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        crate::runtime::SteeringWakeOutcome::NothingToDrain
    ));
    assert_eq!(
        private.handle.state_rx.borrow().phase,
        crate::state_machine::ConvState::Idle
    );
    assert_eq!(
        reopen_gate.calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(
        serde_json::to_value(reopened_db.get_messages(&id).await.unwrap()).unwrap(),
        history_before_reopen
    );
    private.retire().await.unwrap();
    if !multi {
        // Simulate a published capture from before the expected-count migration.
        let mut legacy = reopened_db.pool().begin().await.unwrap();
        sqlx::query("DROP TRIGGER project_identity_bound_update")
            .execute(&mut *legacy)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER project_capture_expected_root_count_immutable")
            .execute(&mut *legacy)
            .await
            .unwrap();
        let changed = sqlx::query(
            "UPDATE product_creation_projects SET expected_root_count = NULL WHERE request_id = ?1",
        )
        .bind(&request)
        .execute(&mut *legacy)
        .await
        .unwrap();
        assert_eq!(changed.rows_affected(), 1);
        sqlx::query("CREATE TRIGGER project_capture_expected_root_count_immutable BEFORE UPDATE OF expected_root_count ON product_creation_projects WHEN NEW.expected_root_count IS NOT OLD.expected_root_count BEGIN SELECT RAISE(ABORT, 'Project capture count is immutable'); END")
        .execute(&mut *legacy).await.unwrap();
        sqlx::query("CREATE TRIGGER project_identity_bound_update BEFORE UPDATE ON product_creation_projects WHEN EXISTS (SELECT 1 FROM work_scopes WHERE project_mapping_request_id = OLD.request_id) BEGIN SELECT RAISE(ABORT, 'published project identity is immutable'); END")
        .execute(&mut *legacy).await.unwrap();
        legacy.commit().await.unwrap();
        assert_eq!(
            reopened_db
                .verify_published_project_workspace_for_qualification(&request)
                .await
                .unwrap(),
            expected_cwd
        );
    }
    let mut partial_requests = Vec::new();
    if multi {
        for phase in ["checkout-directory", "registration"] {
            let partial_request = uuid::Uuid::new_v4().to_string();
            let (status, _) = accept_member(
                State(reopened_state.clone()),
                Path(main_project.clone()),
                Json(MemberInput {
                    request_id: partial_request.clone(),
                    workspace:
                        phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
                    objective: None,
                }),
            )
            .await
            .unwrap();
            assert_eq!(status, StatusCode::ACCEPTED);
            reopened_db.qualification_enable_worker_project(&partial_request);
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (resume_tx, resume_rx) = std::sync::mpsc::channel();
            *crate::runtime::creation_worker::PRIVATE_WORKER_QUALIFICATION
                .lock()
                .unwrap() = Some(
                crate::runtime::creation_worker::PrivateWorkerQualification {
                    request_id: partial_request.clone(),
                    composition_parent: parent.clone(),
                    interrupt_claim: None,
                    delivery_wake: None,
                    home: root.clone(),
                    swap_workspace_before_git: false,
                    pause_before_git: None,
                    pause_effect: Some((1, phase, started_tx, resume_rx)),
                },
            );
            let worker =
                crate::runtime::creation_worker::drain_pending_jobs(&reopened_state.runtime);
            tokio::pin!(worker);
            tokio::select! {
                result = &mut worker => panic!("worker finished before second effect pause: {result:?}"),
                started = started_rx => started.unwrap(),
            }
            let partial_workspace: String = sqlx::query_scalar(
                "SELECT destination FROM project_parent_first_preparations WHERE request_id=?1",
            )
            .bind(&partial_request)
            .fetch_one(reopened_db.pool())
            .await
            .unwrap();
            let partial_workspace = std::path::PathBuf::from(partial_workspace);
            let second_checkout = partial_workspace.join("1-managed");
            assert_eq!(second_checkout.exists(), phase == "registration");
            assert_eq!(
                std::fs::read_to_string(partial_workspace.join("0-managed").join(target_leaf))
                    .unwrap(),
                "git-content"
            );
            assert!(!partial_workspace.join("2-shared").exists());
            let before: Vec<(String, String)> = sqlx::query_as("SELECT id, status FROM product_creation_resource_reservations WHERE request_id = ?1 ORDER BY id")
                .bind(&partial_request).fetch_all(reopened_db.pool()).await.unwrap();
            assert_eq!(
                before,
                vec![
                    (
                        format!("{partial_request}:project-root:0"),
                        "present".into()
                    ),
                    (
                        format!("{partial_request}:project-root:1"),
                        "reserved".into()
                    )
                ]
            );
            let evidence_before: (i64, i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM product_creation_project_roots WHERE request_id=?1), (SELECT count(*) FROM product_creation_project_root_starts WHERE request_id=?1), (SELECT count(*) FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id=e.reservation_id WHERE r.request_id=?1), (SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id=?1)")
                .bind(&partial_request).fetch_one(reopened_db.pool()).await.unwrap();
            assert_eq!(evidence_before, (3, 2, 1, 1));
            assert!(reopened_db
                .cancel_product_creation(&partial_request, phoenix_time::utc_now())
                .await
                .unwrap());
            resume_tx.send(()).unwrap();
            worker.await.unwrap();
            assert_eq!(second_checkout.exists(), phase == "registration");
            assert_eq!(
                std::fs::read_to_string(partial_workspace.join("0-managed").join(target_leaf))
                    .unwrap(),
                "git-content"
            );
            assert!(!partial_workspace.join("2-shared").exists());
            let status: String =
                sqlx::query_scalar("SELECT status FROM product_creation_jobs WHERE request_id=?1")
                    .bind(&partial_request)
                    .fetch_one(reopened_db.pool())
                    .await
                    .unwrap();
            assert_eq!(status, "cleanup_ambiguous");
            let retained: (i64, i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM product_creation_project_roots WHERE request_id=?1), (SELECT count(*) FROM product_creation_project_root_starts WHERE request_id=?1), (SELECT count(*) FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id=e.reservation_id WHERE r.request_id=?1), (SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id=?1)")
                .bind(&partial_request).fetch_one(reopened_db.pool()).await.unwrap();
            assert_eq!(retained, evidence_before);
            let statuses: Vec<String> = sqlx::query_scalar("SELECT status FROM product_creation_resource_reservations WHERE request_id=?1 ORDER BY id")
                .bind(&partial_request).fetch_all(reopened_db.pool()).await.unwrap();
            assert_eq!(statuses, ["cleanup_required", "cleanup_required"]);
            partial_requests.push(partial_request);
            *crate::runtime::creation_worker::PRIVATE_WORKER_QUALIFICATION
                .lock()
                .unwrap() = None;
        }
    }
    let mut previous_swap_request: Option<String> = None;
    let mut revoked_requests = Vec::new();
    for (swap, cancel, phase) in [
        (true, false, "registration"),
        (false, false, "registration"),
        (false, true, "checkout-directory"),
        (false, true, "registration"),
        (false, true, "private-directory"),
        (false, true, "populate"),
        (false, true, "marker"),
    ] {
        let db = reopened_db.clone();
        let state = reopened_state.clone();
        let swapped_request = uuid::Uuid::new_v4().to_string();
        let (status, _) = accept_member(
            State(state.clone()),
            Path(project.clone()),
            Json(MemberInput {
                request_id: swapped_request.clone(),
                workspace:
                    phoenix_core::domain::product_creation::ProductCreationWorkspace::default(),
                objective: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::ACCEPTED);
        db.qualification_enable_worker_project(&swapped_request);
        let swapped = db
            .claim_next_product_creation(
                "swap-fixture",
                "swap-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(swapped.job.request_id, swapped_request);
        if let Some(previous) = &previous_swap_request {
            let prior: (String, String, i64) = sqlx::query_as(
                "SELECT j.cwd, j.status, p.expected_root_count FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id = j.request_id WHERE j.request_id = ?1",
            ).bind(previous).fetch_one(db.pool()).await.unwrap();
            assert!(matches!(prior.1.as_str(), "claimed" | "cleanup_ambiguous"));
            assert_eq!(prior.2, 2);
            assert_eq!(prior.0, project);
            assert!(!std::path::Path::new(&prior.0).is_absolute());
            assert_eq!(
                std::path::Path::new(&prior.0).parent(),
                Some(std::path::Path::new(""))
            );
        }
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        *crate::runtime::creation_worker::PRIVATE_WORKER_QUALIFICATION
            .lock()
            .unwrap() = Some(
            crate::runtime::creation_worker::PrivateWorkerQualification {
                request_id: swapped_request.clone(),
                composition_parent: parent.clone(),
                interrupt_claim: None,
                delivery_wake: None,
                home: root.clone(),
                swap_workspace_before_git: swap,
                pause_before_git: None,
                pause_effect: Some((0, phase, started_tx, resume_rx)),
            },
        );
        let staging =
            crate::runtime::creation_worker::stage_private_worker_project(&state.runtime, &swapped);
        tokio::pin!(staging);
        tokio::select! {
            result = &mut staging => panic!("checkout completed before claim-loss fixture (swap={swap}): {result:?}"),
            started = started_rx => started.unwrap(),
        }
        if cancel {
            assert!(db
                .cancel_product_creation(&swapped_request, phoenix_time::utc_now())
                .await
                .unwrap());
        } else {
            phoenix_db::list_write::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros = 1 WHERE request_id = ?1")
                .bind(&swapped_request).execute(db.pool()).await.unwrap();
        }
        let competing = db
            .claim_project_product_creation(
                &swapped_request,
                "competing-fixture",
                "competing-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap();
        assert!(
            competing.is_none(),
            "unsettled checkout admitted a competing claim"
        );
        let scheduler_claim = db
            .claim_next_product_creation(
                "competing-scheduler",
                "scheduler-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap();
        assert!(
            scheduler_claim.is_none(),
            "scheduler reclaimed an unsettled checkout"
        );
        resume_tx.send(()).unwrap();
        let swap_result = staging.await;
        assert!(swap_result.is_err(), "stale claim published a checkout");
        let replacement = parent.join(swapped.job.product_conversation_id.as_str());
        if swap {
            assert_eq!(
                std::fs::read_to_string(replacement.join("foreign-sentinel")).unwrap(),
                "foreign"
            );
            assert_eq!(std::fs::read_dir(&replacement).unwrap().count(), 1);
        } else {
            let checkout = replacement.join("0-managed");
            assert_eq!(checkout.exists(), phase != "checkout-directory");
            assert_eq!(
                checkout.join(".git").exists(),
                matches!(phase, "private-directory" | "populate" | "marker")
            );
            assert_eq!(checkout.join("keep").exists(), phase == "marker");
            if phase == "marker" {
                let dot_git = std::fs::read_to_string(checkout.join(".git")).unwrap();
                let git_dir =
                    std::path::PathBuf::from(dot_git.trim().strip_prefix("gitdir: ").unwrap());
                assert!(!git_dir.join("phoenix-product-creation-owner").exists());
            }
        }
        let swapped_job = db
            .get_product_creation_job(&swapped_request)
            .await
            .unwrap()
            .unwrap();
        assert!(swapped_job.published_conversation_id.is_none());
        assert!(swapped_job.published_product_id.is_none());
        if cancel {
            assert_eq!(swapped_job.status, "cleanup_ambiguous");
            assert!(swapped_job.claim_generation > swapped.claim.generation);
            let reservations = db
                .get_product_creation_resource_reservations(&swapped_request)
                .await
                .unwrap();
            assert_eq!(reservations.len(), 1);
            assert_eq!(reservations[0].status, "cleanup_required");
            assert!(reservations[0].ownership_token.is_none());
            let evidence: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = ?1")
                .bind(&swapped_request).fetch_one(db.pool()).await.unwrap();
            assert_eq!(evidence, 0);
            assert!(!replacement.join("1-shared").exists());
        }
        let unresolved: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id=?1",
        )
        .bind(&swapped_request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(unresolved, 1);
        revoked_requests.push(swapped_request.clone());
        previous_swap_request = Some(swapped_request);
        *crate::runtime::creation_worker::PRIVATE_WORKER_QUALIFICATION
            .lock()
            .unwrap() = None;
    }
    phoenix_db::list_write::query(
        "UPDATE product_creation_jobs SET status = 'delivery_failed' WHERE request_id = ?1",
    )
    .bind(&request)
    .execute(reopened_db.pool())
    .await
    .unwrap();
    let followup_service = crate::send_chat_service::SendChatApplicationService::new(
        reopened_db.clone(),
        reopened_state.runtime.clone(),
    );
    assert!(followup_service
        .send_private_project_followup(followup.clone(), &request, &fixture_authority)
        .await
        .is_err());
    drop(followup_service);
    drop(reopened_state);
    reopened_db.pool().close().await;
    drop(reopened_db);
    let cold =
        phoenix_db::Database::open_migrated_for_test(root.join("db.sqlite").to_str().unwrap())
            .await
            .unwrap();
    for request in revoked_requests {
        let retained: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(cold.pool())
        .await
        .unwrap();
        assert_eq!(retained, 1);
        let roots: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM product_creation_project_roots WHERE request_id = ?1",
        )
        .bind(&request)
        .fetch_one(cold.pool())
        .await
        .unwrap();
        assert_eq!(roots, 2);
        let settled: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id = e.reservation_id WHERE r.request_id = ?1")
            .bind(&request).fetch_one(cold.pool()).await.unwrap();
        assert_eq!(settled, 0);
    }
    for request in partial_requests {
        let status: String =
            sqlx::query_scalar("SELECT status FROM product_creation_jobs WHERE request_id=?1")
                .bind(&request)
                .fetch_one(cold.pool())
                .await
                .unwrap();
        assert_eq!(status, "cleanup_ambiguous");
        let retained: (i64, i64, i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM product_creation_project_roots WHERE request_id=?1), (SELECT count(*) FROM product_creation_project_root_starts WHERE request_id=?1), (SELECT count(*) FROM product_creation_project_physical_evidence e JOIN product_creation_resource_reservations r ON r.id=e.reservation_id WHERE r.request_id=?1), (SELECT count(*) FROM product_creation_project_effect_admissions WHERE request_id=?1)").bind(&request).fetch_one(cold.pool()).await.unwrap();
        assert_eq!(retained, (3, 2, 1, 1));
    }
    cold.pool().close().await;
    drop(cold);
    temp.safe_to_remove
        .store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Debug)]
struct ManagedJourneyLlm {
    calls: std::sync::atomic::AtomicUsize,
    expected_read: &'static str,
    checkout: Option<String>,
    supplied: bool,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Default for ManagedJourneyLlm {
    fn default() -> Self {
        Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
            expected_read: "original content",
            checkout: None,
            supplied: false,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[async_trait::async_trait]
#[allow(clippy::too_many_lines)]
impl phoenix_llm::LlmService for ManagedJourneyLlm {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        use phoenix_core::domain::llm_types::{ContentBlock, MessageRole, Usage};
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if request.messages.iter().flat_map(|message| &message.content).any(|block| {
            matches!(block, ContentBlock::Text { text } if text.contains("Analyze the reordered Project journey."))
        }) {
            return Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![ContentBlock::Text { text: "Reordered member ready.".into() }], true, Usage::default(),
            ));
        }
        let start = request
            .messages
            .iter()
            .rposition(|message| {
                message.role == MessageRole::User
                    && message
                        .content
                        .iter()
                        .any(|block| matches!(block, ContentBlock::Text { .. }))
            })
            .expect("user turn");
        let turn = &request.messages[start..];
        let edit_refusal = turn[0].content.iter().find_map(|block| match block {
            ContentBlock::Text { text }
                if text == "Try the edit after the checkout is replaced." =>
            {
                Some((
                    "replacement-inode-edit",
                    "workspace directory changed",
                    "Replacement inode edit refused.",
                ))
            }
            ContentBlock::Text { text }
                if text == "Try the edit after custody acquires a Git marker." =>
            {
                Some((
                    "git-custody-edit",
                    "checkout custody contains a Git marker",
                    "Git-visible custody edit refused.",
                ))
            }
            _ => None,
        });
        if let Some((tool_id, reason, reply)) = edit_refusal {
            if let Some((is_error, content)) = turn
                .iter()
                .flat_map(|message| &message.content)
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        is_error,
                        content,
                        ..
                    } if tool_use_id == tool_id => Some((*is_error, content)),
                    _ => None,
                })
            {
                assert!(is_error, "{content}");
                assert!(content.contains(reason), "{content}");
                return Ok(phoenix_llm::LlmResponse::non_streaming(
                    vec![ContentBlock::Text { text: reply.into() }],
                    true,
                    Usage::default(),
                ));
            }
            assert!(request
                .tool_availability
                .callable_names()
                .iter()
                .any(|name| name == "managed_edit"));
            return Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![ContentBlock::ToolUse {
                    id: tool_id.into(),
                    name: "managed_edit".into(),
                    input: json!({"checkout": self.checkout.as_deref().unwrap(), "name":"original", "expected":"original content", "content":"must not be written"}),
                }],
                false,
                Usage::default(),
            ));
        }
        let followup = turn[0].content.iter().any(|block| matches!(block, ContentBlock::Text { text } if text == "Read and create in checkout two." || text == "Read and create in the available checkout." || text == "Read and edit in the named first and second checkouts."));
        if !followup {
            assert!(request.tool_availability.declarations().is_empty());
            return phoenix_llm::LlmService::complete(
                &ProjectQualificationLlm {
                    allow_any_objective: true,
                    gate: None,
                },
                request,
            )
            .await;
        }
        let names = request.tool_availability.callable_names();
        let mut expected = vec!["managed_create", "managed_edit"];
        if crate::tools::managed_project_files::inspect::available() {
            expected.push("managed_list");
        }
        expected.extend(["managed_read", "managed_recovery"]);
        assert_eq!(
            names.iter().map(String::as_str).collect::<Vec<_>>(),
            expected
        );
        let checkout = self.checkout.as_deref().unwrap_or("second");
        if self.checkout.is_some() {
            let expected = format!(
                "Available checkout names: {}",
                serde_json::json!([checkout])
            );
            for name in ["managed_read", "managed_create", "managed_edit"] {
                let tool = request
                    .tool_availability
                    .declarations()
                    .iter()
                    .find(|tool| tool.name == name)
                    .unwrap();
                assert!(tool.description.contains(&expected), "{}", tool.description);
            }
        }
        if self.expected_read == "second sentinel" {
            for name in ["managed_read", "managed_create", "managed_edit"] {
                let tool = request
                    .tool_availability
                    .declarations()
                    .iter()
                    .find(|tool| tool.name == name)
                    .unwrap();
                assert!(
                    tool.description
                        .contains("Available checkout names: [\"first\",\"second\"]"),
                    "{}",
                    tool.description
                );
                assert!(!tool.description.contains("shared"));
                assert!(tool.input_schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|field| field == "checkout"));
            }
        }
        let results: Vec<_> = turn
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    is_error,
                    content,
                    ..
                } = block
                {
                    Some((tool_use_id, *is_error, content))
                } else {
                    None
                }
            })
            .collect();
        let (name, id, input) = match results.len() {
            0 => (
                "managed_read",
                "managed-read",
                serde_json::json!({"checkout":checkout, "name":"original"}),
            ),
            1 => {
                assert_eq!(results[0].0, "managed-read");
                assert!(!results[0].1);
                assert_eq!(results[0].2, self.expected_read);
                (
                    "managed_create",
                    "managed-create",
                    serde_json::json!({"checkout":checkout, "name":"created", "content":"new managed content"}),
                )
            }
            2 => {
                assert_eq!(results[1].0, "managed-create");
                assert!(!results[1].1, "{}", results[1].2);
                assert!(results[1].2.contains("Created the new file"));
                (
                    "managed_create",
                    "managed-no-clobber",
                    serde_json::json!({"checkout":checkout, "name":"original", "content":"overwrite"}),
                )
            }
            3 => {
                assert_eq!(results[2].0, "managed-no-clobber");
                assert!(results[2].1);
                assert!(
                    results[2].2.contains("target already exists"),
                    "{}",
                    results[2].2
                );
                (
                    "managed_read",
                    "managed-traversal",
                    serde_json::json!({"checkout":checkout, "name":"../original"}),
                )
            }
            4 => {
                assert_eq!(results[3].0, "managed-traversal");
                assert!(results[3].1);
                (
                    "managed_edit",
                    "managed-stale-edit",
                    serde_json::json!({"checkout":checkout, "name":"original", "expected":"stale", "content":"wrong"}),
                )
            }
            5 => {
                assert_eq!(results[4].0, "managed-stale-edit");
                assert!(results[4].1);
                assert!(results[4].2.contains("stale managed edit"));
                (
                    "managed_edit",
                    "managed-edit-original",
                    serde_json::json!({"checkout":checkout, "name":"original", "expected":self.expected_read, "content":"edited managed content"}),
                )
            }
            6 => {
                assert_eq!(results[5].0, "managed-edit-original");
                assert!(!results[5].1, "{}", results[5].2);
                assert!(results[5].2.contains("Prior object retained"));
                (
                    "managed_recovery",
                    "managed-recovery",
                    serde_json::json!({}),
                )
            }
            7 => {
                assert_eq!(results[6].0, "managed-recovery");
                assert!(!results[6].1, "{}", results[6].2);
                assert!(results[6].2.contains("workspace identity"));
                assert!(results[6].2.contains("exchanged"));
                assert!(results[6].2.contains("do not replay or roll back"));
                if self.expected_read != "second sentinel" {
                    return Ok(phoenix_llm::LlmResponse::non_streaming(
                        vec![ContentBlock::Text {
                            text: "Managed follow-up complete; unsafe operations refused.".into(),
                        }],
                        true,
                        Usage::default(),
                    ));
                }
                (
                    "managed_read",
                    "read-first",
                    serde_json::json!({"checkout":"first", "name":"original"}),
                )
            }
            8 => {
                assert!(!results[7].1);
                assert_eq!(results[7].2, "first sentinel");
                (
                    "managed_edit",
                    "edit-first",
                    serde_json::json!({"checkout":"first", "name":"original", "expected":"first sentinel", "content":"edited first content"}),
                )
            }
            9 => {
                assert!(!results[8].1, "{}", results[8].2);
                (
                    "managed_read",
                    "read-second-after-first",
                    serde_json::json!({"checkout":"second", "name":"original"}),
                )
            }
            10 => {
                assert!(!results[9].1, "{}", results[9].2);
                assert_eq!(results[9].2, "edited managed content");
                (
                    "managed_create",
                    "create-first",
                    serde_json::json!({"checkout":"first", "name":"created", "content":"first new content"}),
                )
            }
            11 => {
                assert!(!results[10].1, "{}", results[10].2);
                (
                    "managed_read",
                    "missing-checkout",
                    serde_json::json!({"name":"original"}),
                )
            }
            12 => {
                assert!(results[11].1);
                (
                    "managed_edit",
                    "unknown-checkout",
                    serde_json::json!({"checkout":"unknown", "name":"original", "expected":"edited first content", "content":"bad"}),
                )
            }
            13 => {
                assert!(results[12].1);
                assert!(
                    results[12].2.contains(if self.supplied {
                        "unknown supplied checkout"
                    } else {
                        "unknown checkout name"
                    }),
                    "{}",
                    results[12].2
                );
                (
                    "managed_create",
                    "shared-checkout",
                    serde_json::json!({"checkout":"shared", "name":"refused-unique", "content":"bad"}),
                )
            }
            14 => {
                assert!(results[13].1);
                assert!(
                    results[13].2.contains(if self.supplied {
                        "unknown supplied checkout"
                    } else {
                        "shared folder is not a managed checkout"
                    }),
                    "{}",
                    results[13].2
                );
                ("managed_recovery", "both-recovery", serde_json::json!({}))
            }
            15 => {
                assert!(!results[14].1, "{}", results[14].2);
                if self.supplied {
                    assert!(results[14].2.contains("/first\""), "{}", results[14].2);
                    assert!(results[14].2.contains("/second\""), "{}", results[14].2);
                } else {
                    assert!(results[14].2.contains("0-managed"));
                    assert!(results[14].2.contains("1-managed"));
                }
                return Ok(phoenix_llm::LlmResponse::non_streaming(
                    vec![ContentBlock::Text {
                        text: "Managed follow-up complete; unsafe operations refused.".into(),
                    }],
                    true,
                    Usage::default(),
                ));
            }
            _ => panic!("unexpected managed tool results"),
        };
        Ok(phoenix_llm::LlmResponse::non_streaming(
            vec![ContentBlock::ToolUse {
                id: id.into(),
                name: name.into(),
                input,
            }],
            false,
            Usage::default(),
        ))
    }
    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn managed_delivery_busy_exhausts_through_worker_without_acceptance() {
    use sqlx::Connection as _;
    use std::os::unix::fs::DirBuilderExt;
    struct ProbeGuard(std::sync::Arc<crate::runtime::creation_worker::ManagedContentionProbe>);
    impl Drop for ProbeGuard {
        fn drop(&mut self) {
            self.0.proceed.close();
            let mut slot = crate::runtime::creation_worker::MANAGED_CONTENTION_PROBE
                .lock()
                .unwrap();
            if slot
                .as_ref()
                .is_some_and(|probe| std::sync::Arc::ptr_eq(probe, &self.0))
            {
                *slot = None;
            }
        }
    }
    if std::env::var_os("PHOENIX_MANAGED_BUSY_CHILD").is_none() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("completed");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "api::handlers::project_blueprint_browser_fixture::managed_delivery_busy_exhausts_through_worker_without_acceptance",
                "--nocapture",
            ])
            .env("PHOENIX_MANAGED_BUSY_CHILD", &marker)
            .env("PHOENIX_MANAGED_PROJECTS", "1")
            .spawn()
            .unwrap();
        let deadline = phoenix_time::Instant::now() + std::time::Duration::from_secs(600);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if phoenix_time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("managed contention subprocess timed out");
            }
            // test-timing-allow: polling observes subprocess exit under a deadline.
            phoenix_time::timer::sleep(std::time::Duration::from_millis(50)).await;
        };
        assert!(
            status.success(),
            "managed contention subprocess failed: {status}"
        );
        assert!(
            marker.is_file(),
            "managed contention subprocess did not complete the test"
        );
        return;
    }
    assert_eq!(
        std::env::var("PHOENIX_MANAGED_PROJECTS").as_deref(),
        Ok("1")
    );
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("compositions");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .unwrap();
    let shared = temp.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    let mut roots = Vec::new();
    for name in ["first", "second"] {
        let root = temp.path().join(name);
        std::fs::create_dir(&root).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q", "-b", "main"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        std::fs::write(root.join("original"), "original content").unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["add", "original"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
        assert!(phoenix_core::git::test_command(&[])
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "-m",
                "initial"
            ])
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
        roots.push(ProjectBlueprintRoot {
            kind: ProjectRootKind::GitCheckout,
            location: root.to_str().unwrap().into(),
        });
    }
    roots.push(ProjectBlueprintRoot {
        kind: ProjectRootKind::Directory,
        location: shared.to_str().unwrap().into(),
    });
    let db = phoenix_db::Database::open_migrated_for_test(
        temp.path().join("worker.db").to_str().unwrap(),
    )
    .await
    .unwrap()
    .with_qualification_composition_parent(&parent)
    .unwrap();
    let provider = std::sync::Arc::new(ManagedJourneyLlm::default());
    let state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        provider.clone(),
    );
    let project = uuid::Uuid::new_v4().to_string();
    let request = uuid::Uuid::new_v4().to_string();
    db.insert_project_blueprint(&project, "managed retry", &roots)
        .await
        .unwrap();
    let blueprint = db.get_project_blueprint(&project).await.unwrap().unwrap();
    let capture = crate::project_root_observation::validate_project_capture(&blueprint).unwrap();
    let input = crate::api::types::CreateProductConversationRequest {
        request_id: request.clone(),
        cwd: project.clone(),
        model: None,
        effort: None,
        objective: "Inspect managed retry".into(),
        llm_language: None,
        images: Vec::new(),
        access_plan: None,
        workspace:
            phoenix_core::domain::product_creation::ProductCreationWorkspace::ManagedWorktree,
    };
    crate::conversation_actions::accept_managed_project_member(
        &state.runtime,
        &project,
        &input,
        &roots
            .iter()
            .map(|root| {
                (
                    match root.kind {
                        ProjectRootKind::GitCheckout => "git_checkout",
                        ProjectRootKind::Directory => "directory",
                    }
                    .to_string(),
                    root.location.clone(),
                )
            })
            .collect::<Vec<_>>(),
        Some(&capture),
    )
    .await
    .unwrap();
    let member: i64 =
        sqlx::query_scalar("SELECT count(*) FROM managed_project_members WHERE request_id=?1")
            .bind(&request)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(member, 1);
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(90),
        crate::runtime::creation_worker::drain_pending_jobs(&state.runtime),
    )
    .await
    .expect("managed worker did not stage the Project")
    .unwrap();
    let staged = db
        .get_product_creation_job(&request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(staged.status, "delivery_pending");
    assert!(staged.claim_token.is_none());
    let due = phoenix_db::list_write::query("UPDATE product_creation_jobs SET delivery_retry_at_unix_micros = NULL WHERE request_id = ?1 AND status = 'delivery_pending'")
        .bind(&request).execute(db.pool()).await.unwrap();
    assert_eq!(due.rows_affected(), 1);
    let mut blocker = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(temp.path().join("worker.db")),
    )
    .await
    .unwrap();
    let (ready_tx, mut ready_rx) = tokio::sync::mpsc::unbounded_channel();
    let (finished_tx, mut finished_rx) = tokio::sync::mpsc::unbounded_channel();
    let (errors_tx, mut errors_rx) = tokio::sync::mpsc::unbounded_channel();
    let probe = std::sync::Arc::new(crate::runtime::creation_worker::ManagedContentionProbe {
        request_id: request.clone(),
        ready: ready_tx,
        proceed: tokio::sync::Semaphore::new(0),
        finished: finished_tx,
        persistence_errors: errors_tx,
    });
    let _guard = ProbeGuard(probe.clone());
    {
        let mut slot = crate::runtime::creation_worker::MANAGED_CONTENTION_PROBE
            .lock()
            .unwrap();
        assert!(slot.is_none());
        *slot = Some(probe.clone());
    }
    let _heartbeats =
        crate::runtime::creation_worker::control_contention_heartbeats(&state.runtime);
    for expected in 1..=4 {
        let runtime = state.runtime.clone();
        let drain = tokio::spawn(async move {
            crate::runtime::creation_worker::drain_pending_jobs(&runtime).await
        });
        let generation =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(90), ready_rx.recv())
                .await
                .expect("managed worker did not enter delivery")
                .unwrap();
        let extended = phoenix_db::list_write::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros = ?1 WHERE request_id = ?2 AND claim_generation = ?3 AND status = 'delivery_pending'")
            .bind((phoenix_time::utc_now() + chrono::Duration::minutes(10)).timestamp_micros())
            .bind(&request)
            .bind(generation)
            .execute(db.pool())
            .await
            .unwrap();
        assert_eq!(extended.rows_affected(), 1);
        let transaction = blocker.begin_with("BEGIN IMMEDIATE").await.unwrap();
        probe.proceed.add_permits(1);
        let finished =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(90), finished_rx.recv())
                .await
                .expect("managed worker did not complete locked retry")
                .unwrap();
        assert_eq!(finished, (generation, true));
        let (error_generation, code) = errors_rx.try_recv().expect("missing persistence error");
        assert_eq!(error_generation, generation);
        assert_eq!(
            code.as_deref()
                .and_then(|code| code.parse::<i32>().ok())
                .map(|code| code & 0xff),
            Some(5)
        );
        transaction.rollback().await.unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(90), drain)
            .await
            .expect("managed worker did not unwind")
            .unwrap()
            .unwrap();
        let job = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.claim_generation, generation);
        assert!(job.claim_token.is_some());
        assert!(job.claim_lease_until.is_some());
        assert!(job.delivery_retry_at.is_none());
        assert_eq!(job.delivery_attempt_count, expected);
        let claim_state: String = sqlx::query_scalar(
            "SELECT delivery_claim_state FROM managed_project_members WHERE request_id=?1",
        )
        .bind(&request)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(claim_state, "delivery");
        let conversation = job
            .published_conversation_id
            .as_ref()
            .expect("staged conversation");
        assert!(db
            .get_steering_acceptance_fingerprint(conversation, &request)
            .await
            .unwrap()
            .is_none());
        let artifacts: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM steering_messages WHERE conversation_id=?1 AND message_id=?2), (SELECT count(*) FROM messages WHERE conversation_id=?1 AND message_id=?2)")
            .bind(conversation).bind(&request).fetch_one(db.pool()).await.unwrap();
        assert_eq!(artifacts, (0, 0));
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(job.status, "delivery_pending");
        let expired = phoenix_db::list_write::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros=0 WHERE request_id=?1 AND status='delivery_pending' AND claim_generation=?2 AND claim_token=?3")
            .bind(&request).bind(generation).bind(job.claim_token.as_deref().unwrap()).execute(db.pool()).await.unwrap();
        assert_eq!(expired.rows_affected(), 1);
    }
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(90),
        crate::runtime::creation_worker::drain_pending_jobs(&state.runtime),
    )
    .await
    .expect("managed reconciliation did not settle")
    .unwrap();
    let job = db
        .get_product_creation_job(&request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job.status, "delivery_failed");
    assert_eq!(job.delivery_attempt_count, 4);
    eprintln!("managed delivery exhausted after four fenced busy attempts with no acceptance or provider call");
    state
        .runtime
        .signal_fatal_local_authority("managed exhaustion test shutdown");
    let weak = std::sync::Arc::downgrade(&state.runtime);
    drop(state);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
        while weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    assert!(db
        .product_creation_delivery_retryable(&request)
        .await
        .unwrap());
    assert!(db
        .retry_failed_product_creation_delivery(&request)
        .await
        .unwrap());
    phoenix_db::list_write::query("UPDATE product_creation_jobs SET delivery_attempt_count=4, delivery_retry_at_unix_micros=0 WHERE request_id=?1")
        .bind(&request).execute(db.pool()).await.unwrap();
    let now = phoenix_time::utc_now();
    let claimed = db
        .claim_next_product_creation_delivery(
            "final-control",
            "final-control-token",
            now,
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.job.request_id, request);
    let mut obsolete_claim = claimed.clone();
    obsolete_claim.claim.token = "stale-token".into();
    assert_eq!(
        db.settle_exhausted_managed_delivery(&obsolete_claim)
            .await
            .unwrap(),
        phoenix_db::ManagedDeliverySettlement::ClaimLost
    );
    let conversation = claimed.job.published_conversation_id.as_deref().unwrap();
    sqlx::query("INSERT INTO steering_acceptance_receipts(conversation_id,message_id,request_fingerprint) VALUES (?1,?2,NULL)")
        .bind(conversation).bind(&request)
        .execute(db.pool()).await.unwrap();
    assert_eq!(
        db.settle_exhausted_managed_delivery(&claimed)
            .await
            .unwrap(),
        phoenix_db::ManagedDeliverySettlement::Ambiguous
    );
    assert!(!db
        .product_creation_delivery_retryable(&request)
        .await
        .unwrap());
    assert!(!db
        .retry_failed_product_creation_delivery(&request)
        .await
        .unwrap());

    sqlx::query(
        "DELETE FROM steering_acceptance_receipts WHERE conversation_id=?1 AND message_id=?2",
    )
    .bind(conversation)
    .bind(&request)
    .execute(db.pool())
    .await
    .unwrap();
    phoenix_db::list_write::query("UPDATE product_creation_jobs SET status='delivery_pending', delivery_attempt_count=1, delivery_retry_at_unix_micros=0 WHERE request_id=?1")
        .bind(&request).execute(db.pool()).await.unwrap();
    sqlx::query(
        "UPDATE managed_project_members SET delivery_claim_state='unstarted' WHERE request_id=?1",
    )
    .bind(&request)
    .execute(db.pool())
    .await
    .unwrap();
    for expected in 1..4 {
        let prior = db
            .claim_next_product_creation_delivery(
                "exact-prior",
                "exact-prior-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(prior.job.delivery_attempt_count, expected);
        phoenix_db::list_write::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros=0 WHERE request_id=?1 AND claim_generation=?2")
            .bind(&request).bind(prior.claim.generation).execute(db.pool()).await.unwrap();
    }
    let claimed = db
        .claim_next_product_creation_delivery(
            "exact-control",
            "exact-control-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    let entry = crate::state_machine::event::SteerEntry {
        origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
        text: "Inspect managed retry".into(),
        llm_text: None,
        images: Vec::new(),
        files: Vec::new(),
        message_id: request.clone(),
        user_agent: None,
        skill_invocation: None,
    };
    assert_eq!(claimed.job.delivery_attempt_count, 4);
    db.append_product_creation_steering_entry(
        &claimed,
        &entry,
        &format!("product-create:{request}"),
    )
    .await
    .unwrap();
    sqlx::query("DELETE FROM steering_messages WHERE conversation_id=?1 AND message_id=?2")
        .bind(claimed.job.published_conversation_id.as_deref().unwrap())
        .bind(&request)
        .execute(db.pool())
        .await
        .unwrap();
    phoenix_db::list_write::query("UPDATE product_creation_jobs SET claim_lease_until_unix_micros=0 WHERE request_id=?1 AND claim_generation=?2")
        .bind(&request).bind(claimed.claim.generation).execute(db.pool()).await.unwrap();
    let reconciliation = db
        .claim_next_product_creation_delivery(
            "exact-reconcile",
            "exact-reconcile-token",
            phoenix_time::utc_now(),
            chrono::Duration::minutes(10),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(db
        .managed_delivery_reconciliation_only(&reconciliation)
        .await
        .unwrap());
    assert_eq!(
        db.settle_exhausted_managed_delivery(&reconciliation)
            .await
            .unwrap(),
        phoenix_db::ManagedDeliverySettlement::Published
    );
    assert_eq!(
        db.get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap()
            .status,
        "published"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM steering_messages WHERE message_id=?1")
            .bind(&request)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(count, 0);
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    std::fs::write(
        std::env::var_os("PHOENIX_MANAGED_BUSY_CHILD").unwrap(),
        "completed",
    )
    .unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn managed_project_real_browser_first_response() {
    use std::os::unix::fs::DirBuilderExt;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
    if std::env::var_os("PHOENIX_MANAGED_PROJECT_BROWSER_QUALIFY").is_none() {
        return;
    }
    assert_eq!(
        std::env::var("PHOENIX_MANAGED_PROJECTS").as_deref(),
        Ok("1")
    );
    {
        match std::env::var("PHOENIX_EDIT_JOURNEY_PROCESS").as_deref() {
            Ok("recover") => {
                managed_edit_journey_restart_recovery().await;
                return;
            }
            Ok("stage") => {}
            _ => {
                let temp = tempfile::tempdir().unwrap();
                for phase in ["stage", "recover"] {
                    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", "api::handlers::project_blueprint_browser_fixture::managed_project_real_browser_first_response", "--nocapture"])
                        .env("PHOENIX_EDIT_JOURNEY_PROCESS", phase)
                        .env("PHOENIX_EDIT_JOURNEY_ROOT", temp.path())
                        .kill_on_drop(true)
                        .spawn().unwrap();
                    let status = phoenix_time::timer::timeout(
                        std::time::Duration::from_secs(900),
                        child.wait(),
                    )
                    .await
                    .expect("managed journey subprocess timed out")
                    .unwrap();
                    assert!(
                        status.success(),
                        "managed journey {phase} subprocess failed: {status}"
                    );
                }
                return;
            }
        }
    }
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    eprintln!("managed journey: initialize repositories");
    let root =
        std::fs::canonicalize(std::env::var_os("PHOENIX_EDIT_JOURNEY_ROOT").unwrap()).unwrap();
    let first = root.join("first");
    let second = root.join("second");
    let shared = root.join("shared");
    #[cfg(target_os = "linux")]
    let parent = root.join("compositions");
    #[cfg(target_os = "macos")]
    let parent = root.join("Developer/Phoenix");
    #[cfg(target_os = "linux")]
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&parent)
        .unwrap();
    #[cfg(target_os = "macos")]
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(root.join("Developer"))
        .unwrap();
    std::fs::create_dir(&shared).unwrap();
    std::fs::write(shared.join("sentinel"), "shared sentinel").unwrap();
    for (root, sentinel) in [(&first, "first sentinel"), (&second, "second sentinel")] {
        std::fs::create_dir(root).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["init", "-q", "-b", "main"])
            .arg(root)
            .status()
            .unwrap()
            .success());
        std::fs::write(root.join("original"), sentinel).unwrap();
        assert!(phoenix_core::git::test_command(&[])
            .args(["add", "original"])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
        assert!(phoenix_core::git::test_command(&[])
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "-m",
                "initial"
            ])
            .current_dir(root)
            .status()
            .unwrap()
            .success());
    }
    eprintln!("managed journey: open database");
    let db =
        phoenix_db::Database::open_migrated_for_test(root.join("journey.db").to_str().unwrap())
            .await
            .unwrap();
    #[cfg(target_os = "linux")]
    let db = db.with_qualification_composition_parent(&parent).unwrap();
    #[cfg(target_os = "macos")]
    let db = db.with_disposable_mac_managed_project_home(&root).unwrap();
    let history_product = seed_disposable_history(&db, &root).await;
    let provider = std::sync::Arc::new(ManagedJourneyLlm {
        expected_read: "second sentinel",
        ..Default::default()
    });
    let mut state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        provider.clone(),
    );
    state.runtime_env = std::sync::Arc::new(private_explorer_runtime(&root));
    crate::api::federation::gate::enable_test_federation(&mut state);
    eprintln!("managed journey: start creation worker");
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(60),
        state.runtime.start_creation_worker(),
    )
    .await
    .expect("creation worker startup timed out")
    .unwrap();
    eprintln!("managed journey: start direct-turn worker");
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(60),
        state.runtime.start_direct_turn_worker(),
    )
    .await
    .expect("direct-turn worker startup timed out")
    .unwrap();
    let app = project_fixture_router(&state, workspace, EditTasks::default(), parent.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let parent_entries = |path: &std::path::Path| -> Vec<std::ffi::OsString> {
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .map(|entries| entries.map(|entry| entry.unwrap().file_name()).collect())
            .unwrap_or_default();
        entries.sort();
        entries
    };
    let initial_parent_entries = parent_entries(&parent);
    let git_snapshot = |path: &std::path::Path, args: &[&str]| {
        let output = phoenix_core::git::test_command(&[])
            .args(args)
            .current_dir(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    let initial_worktrees: Vec<_> = [&first, &second]
        .into_iter()
        .map(|path| git_snapshot(path, &["worktree", "list", "--porcelain"]))
        .collect();
    eprintln!("managed journey: launch browser");
    let mut child = tokio::process::Command::new("node")
        .arg(workspace.join("ui/scripts/managed-project-journey.mjs"))
        .current_dir(workspace.join("ui"))
        .env("PHOENIX_PROJECT_BASE_URL", format!("http://{address}"))
        .env(
            "PHOENIX_PROJECT_PASSWORD",
            crate::api::federation::gate::TEST_OWNER_PASSWORD,
        )
        .env("PHOENIX_PROJECT_GIT_ROOT", &first)
        .env("PHOENIX_PROJECT_GIT_ROOT_TWO", &second)
        .env("PHOENIX_PROJECT_SHARED_ROOT", &shared)
        .env("PHOENIX_HISTORY_PRODUCT", &history_product)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdout = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    for index in 0..3 {
        line.clear();
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(180),
            stdout.read_line(&mut line),
        )
        .await
        .expect("rejection witness timed out")
        .unwrap();
        let marker: serde_json::Value = serde_json::from_str(&line).expect("rejection marker");
        assert_eq!(marker["phase"], "managed-rejection");
        assert_eq!(marker["index"], index);
        let request = marker["requestId"].as_str().unwrap();
        for (table, query) in [
            ("product_creation_jobs", "SELECT count(*) FROM product_creation_jobs WHERE request_id=?1"),
            ("product_creation_projects", "SELECT count(*) FROM product_creation_projects WHERE request_id=?1"),
            ("product_creation_project_roots", "SELECT count(*) FROM product_creation_project_roots WHERE request_id=?1"),
            ("managed_project_members", "SELECT count(*) FROM managed_project_members WHERE request_id=?1"),
            ("product_creation_source_identities", "SELECT count(*) FROM product_creation_source_identities WHERE request_id=?1"),
            ("product_creation_initial_execution_receipts", "SELECT count(*) FROM product_creation_initial_execution_receipts WHERE request_id=?1"),
            ("product_creation_resource_reservations", "SELECT count(*) FROM product_creation_resource_reservations WHERE request_id=?1"),
        ] {
            let count: i64 =
                sqlx::query_scalar(query)
                    .bind(request)
                    .fetch_one(db.pool())
                    .await
                    .unwrap();
            assert_eq!(count, 0, "unexpected {table} for rejected request");
        }
        let worktree_identities: i64 = sqlx::query_scalar("SELECT count(*) FROM product_creation_worktree_identities i JOIN product_creation_resource_reservations r ON r.id=i.reservation_id WHERE r.request_id=?1")
            .bind(request).fetch_one(db.pool()).await.unwrap();
        assert_eq!(worktree_identities, 0);
        assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(parent_entries(&parent), initial_parent_entries);
        for (ordinal, original) in [&first, &second].into_iter().enumerate() {
            let unavailable =
                std::path::PathBuf::from(format!("{}.unavailable", original.display()));
            let path = if ordinal == index {
                &unavailable
            } else {
                original
            };
            assert!(
                git_snapshot(path, &["status", "--porcelain", "--untracked-files=all"]).is_empty()
            );
            assert_eq!(
                git_snapshot(path, &["worktree", "list", "--porcelain"]).replace(
                    &unavailable.to_string_lossy().to_string(),
                    &original.to_string_lossy()
                ),
                initial_worktrees[ordinal]
            );
        }
        let mut shared_actual = shared.clone();
        if index == 2 {
            shared_actual = std::path::PathBuf::from(format!("{}.unavailable", shared.display()));
        }
        assert_eq!(
            std::fs::read_to_string(shared_actual.join("sentinel")).unwrap(),
            "shared sentinel"
        );
        assert_eq!(
            parent_entries(&shared_actual),
            vec![std::ffi::OsString::from("sentinel")]
        );
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"continue\n")
            .await
            .unwrap();
    }
    line.clear();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        stdout.read_line(&mut line),
    )
    .await
    .expect("lost acceptance timed out")
    .unwrap();
    let lost: serde_json::Value = serde_json::from_str(&line).expect("lost acceptance marker");
    assert_eq!(lost["phase"], "managed-accepted-lost");
    let lost_request = lost["requestId"].as_str().unwrap();
    let project_id = lost["projectId"].as_str().unwrap();
    let captured: Vec<(String, String)> = sqlx::query_as("SELECT kind, location FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
        .bind(lost_request).fetch_all(db.pool()).await.unwrap();
    assert_eq!(
        captured,
        vec![
            ("git_checkout".into(), first.to_string_lossy().into_owned()),
            ("git_checkout".into(), second.to_string_lossy().into_owned()),
            ("directory".into(), shared.to_string_lossy().into_owned()),
        ]
    );
    let changed = format!("{}-changed", second.display());
    assert_eq!(
        sqlx::query("UPDATE named_project_roots SET location=?1 WHERE project_id=?2 AND ordinal=1")
            .bind(&changed)
            .bind(project_id)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
        1
    );
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"continue\n")
        .await
        .unwrap();
    line.clear();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        stdout.read_line(&mut line),
    )
    .await
    .expect("exact replay timed out")
    .unwrap();
    let replayed: serde_json::Value = serde_json::from_str(&line).expect("replay marker");
    assert_eq!(replayed["phase"], "managed-replayed");
    assert_eq!(replayed["requestId"], lost["requestId"]);
    assert_eq!(replayed["productId"], lost["productId"]);
    for (table, query) in [
        (
            "product_creation_jobs",
            "SELECT count(*) FROM product_creation_jobs WHERE request_id=?1",
        ),
        (
            "product_creation_projects",
            "SELECT count(*) FROM product_creation_projects WHERE request_id=?1",
        ),
        (
            "managed_project_members",
            "SELECT count(*) FROM managed_project_members WHERE request_id=?1",
        ),
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(lost_request)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 1, "duplicate or missing {table} after replay");
    }
    let after: Vec<(String, String)> = sqlx::query_as("SELECT kind, location FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
        .bind(lost_request).fetch_all(db.pool()).await.unwrap();
    assert_eq!(after, captured);
    assert_eq!(
        sqlx::query("UPDATE named_project_roots SET location=?1 WHERE project_id=?2 AND ordinal=1")
            .bind(second.to_string_lossy().as_ref())
            .bind(project_id)
            .execute(db.pool())
            .await
            .unwrap()
            .rows_affected(),
        1
    );
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"continue\n")
        .await
        .unwrap();
    line.clear();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        stdout.read_line(&mut line),
    )
    .await
    .expect("first response timed out")
    .unwrap();
    eprintln!("managed journey: first response received");
    let marker: serde_json::Value = serde_json::from_str(&line).expect("first response marker");
    assert_eq!(marker["phase"], "managed-first-response");
    let request_id = marker["requestId"].as_str().unwrap();
    assert_eq!(request_id, lost_request);
    let job = db
        .get_product_creation_job(request_id)
        .await
        .unwrap()
        .unwrap();
    let runtime_id = job.published_conversation_id.as_deref().unwrap();
    let injected = crate::runtime::creation_worker::MANAGED_RETRY_PROBE
        .lock()
        .unwrap()
        .clone()
        .expect("managed delivery transient fault must run");
    assert_eq!(injected.0, request_id);
    assert!(
        job.claim_generation > injected.1,
        "retry must adopt a new claim generation"
    );
    assert_eq!(job.delivery_attempt_count, 2);
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let managed_root = db
        .verify_published_managed_project_workspace(request_id)
        .await
        .unwrap();
    let plan = db.managed_project_plan(request_id).await.unwrap();
    let mut expected_parent_entries = initial_parent_entries.clone();
    expected_parent_entries.push(
        std::path::Path::new(&managed_root)
            .file_name()
            .unwrap()
            .to_os_string(),
    );
    expected_parent_entries.sort();
    assert_eq!(
        std::path::Path::new(&managed_root).parent(),
        Some(parent.as_path())
    );
    assert!(std::path::Path::new(&managed_root).is_dir());
    assert_eq!(parent_entries(&parent), expected_parent_entries);
    for (ordinal, source) in [&first, &second].into_iter().enumerate() {
        let after = git_snapshot(source, &["worktree", "list", "--porcelain"]);
        assert_eq!(
            after
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            initial_worktrees[ordinal]
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count()
                + 1,
            "exact replay must not create another linked worktree"
        );
    }

    let first_exposure = plan
        .roots()
        .iter()
        .find(|root| {
            matches!(
                root,
                phoenix_db::ManagedProjectRoot::Checkout { ordinal: 0, .. }
            )
        })
        .unwrap()
        .exposure()
        .clone();
    let second_exposure = plan
        .roots()
        .iter()
        .find(|root| {
            matches!(
                root,
                phoenix_db::ManagedProjectRoot::Checkout { ordinal: 1, .. }
            )
        })
        .unwrap()
        .exposure()
        .clone();
    eprintln!("managed journey: await settled first turn");
    let handle = state
        .runtime
        .private_project_test_handle(runtime_id)
        .await
        .unwrap();
    let mut phases = handle.state_rx.clone();
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
        loop {
            if phases.borrow_and_update().phase == crate::state_machine::ConvState::Idle {
                break;
            }
            phases
                .changed()
                .await
                .expect("first runtime ended before settling");
        }
    })
    .await
    .expect("first turn did not settle before cold reopen");
    let Json(listed) = super::list_conversations(State(state.clone()))
        .await
        .unwrap();
    let listed_member = listed
        .conversations
        .iter()
        .find(|row| row["id"] == runtime_id)
        .expect("managed Project member in conversation list");
    assert_eq!(listed_member["chat_input_mode"], "managed_literal_text");
    let Json(association) =
        super::get_creation_managed_association(State(state.clone()), Path(request_id.to_owned()))
            .await
            .unwrap();
    assert_eq!(association["destination"], "managed");
    assert!(
        db.workflow_repository()
            .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
                runtime_id.to_owned()
            ),)
            .await
            .unwrap()
            .is_none(),
        "idle runtime retained an active durable turn"
    );
    let fingerprint = db
        .get_steering_acceptance_fingerprint(runtime_id, request_id)
        .await
        .unwrap();
    assert_eq!(
        fingerprint,
        Some(crate::db::SteeringAcceptanceFingerprint::Exact(format!(
            "product-create:{request_id}"
        )))
    );
    let persisted = serde_json::to_string(&db.get_messages(runtime_id).await.unwrap()).unwrap();
    assert_eq!(
        persisted
            .matches("Analyze the managed Project journey.")
            .count(),
        1
    );
    assert_eq!(
        persisted
            .matches("I've analyzed the situation and here's what I found.")
            .count(),
        1
    );
    eprintln!("managed journey: evict and restart runtime");
    state
        .runtime
        .evict_runtime(
            runtime_id,
            crate::runtime::EvictionReason::SteeringReconciliation,
        )
        .await;
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), handle.event_tx.closed())
        .await
        .expect("runtime did not stop");
    drop(handle);
    state.runtime.external_effect_shutdown().cancel();
    state
        .runtime
        .signal_fatal_local_authority("managed_journey_cold_reopen");
    server.abort();
    let _ = server.await;
    drop(state);
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), db.pool().close())
        .await
        .expect("old database did not close");
    drop(db);
    let db =
        phoenix_db::Database::open_migrated_for_test(root.join("journey.db").to_str().unwrap())
            .await
            .unwrap();
    #[cfg(target_os = "linux")]
    let db = db.with_qualification_composition_parent(&parent).unwrap();
    #[cfg(target_os = "macos")]
    let db = db.with_disposable_mac_managed_project_home(&root).unwrap();
    assert_eq!(
        db.verify_published_managed_project_workspace(request_id)
            .await
            .unwrap(),
        managed_root
    );
    let reopened_provider = std::sync::Arc::new(ManagedJourneyLlm {
        expected_read: "second sentinel",
        ..Default::default()
    });
    let mut state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        reopened_provider.clone(),
    );
    crate::api::federation::gate::enable_test_federation(&mut state);
    state.runtime.start_creation_worker().await.unwrap();
    state.runtime.start_direct_turn_worker().await.unwrap();
    let app = project_fixture_router(&state, workspace, EditTasks::default(), parent);
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    eprintln!("managed journey: resume browser after cold restart");
    let handoff = serde_json::json!({
        "compositionCwd": managed_root,
        "managedFirst": std::path::Path::new(&managed_root).join(&first_exposure),
        "managedSecond": std::path::Path::new(&managed_root).join(&second_exposure),
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{handoff}\n").as_bytes())
        .await
        .unwrap();
    let mut remaining = String::new();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        stdout.read_to_string(&mut remaining),
    )
    .await
    .expect("follow-up timed out")
    .unwrap();
    let status = child.wait().await.unwrap();
    if !status.success() {
        eprintln!(
            "managed journey reopened provider calls: {}",
            reopened_provider
                .calls
                .load(std::sync::atomic::Ordering::SeqCst)
        );
        let observations = async {
            type Turn = (i64, i64, Option<String>, i64);
            let turns: Result<Vec<Turn>, _> = sqlx::query_as(
                "SELECT turn_id, workflow_id, terminal_kind, generation FROM durable_turns WHERE conversation_id=?1 ORDER BY turn_id DESC LIMIT 10",
            ).bind(runtime_id).fetch_all(db.pool()).await;
            eprintln!(
                "managed journey turns (id, workflow, terminal, generation): {:?}",
                turns.map_err(|_| "query or decoding failed")
            );
            let effects: Result<Vec<(i64, i64, String, String)>, _> = sqlx::query_as(
                "SELECT e.workflow_id, e.effect_id, e.kind, e.status FROM workflow_effects e JOIN durable_turns t ON t.workflow_id=e.workflow_id WHERE t.conversation_id=?1 ORDER BY t.turn_id DESC, e.effect_id DESC LIMIT 20",
            ).bind(runtime_id).fetch_all(db.pool()).await;
            eprintln!(
                "managed journey effects (workflow, id, kind, status): {:?}",
                effects.map_err(|_| "query or decoding failed")
            );
        };
        if phoenix_time::timer::timeout(std::time::Duration::from_secs(2), observations)
            .await
            .is_err()
        {
            eprintln!("managed journey diagnostic timed out");
        }
    }
    assert!(status.success(), "browser failed: {status}; {remaining}");
    assert!(remaining.contains("managed-cold-followup"));
    let lifecycle: serde_json::Value = remaining
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value["phase"] == "managed-project-edited-archived")
        .expect("multi-root lifecycle witness");
    assert_eq!(lifecycle["historyRetained"], true);
    assert_eq!(lifecycle["newMemberOpened"], true);
    let new_request = lifecycle["newRequest"].as_str().unwrap();
    let new_workspace = db
        .verify_published_managed_project_workspace(new_request)
        .await
        .unwrap();
    assert_ne!(new_workspace, managed_root);
    for exposure in [&first_exposure, &second_exposure] {
        assert!(std::path::Path::new(&new_workspace).join(exposure).exists());
    }
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(&new_workspace)
                .join(&first_exposure)
                .join("original")
        )
        .unwrap(),
        "second sentinel"
    );
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(&new_workspace)
                .join(&second_exposure)
                .join("original")
        )
        .unwrap(),
        "first sentinel"
    );
    eprintln!("managed journey: reordered member opened and workspace verified");
    assert_eq!(
        std::fs::read_to_string(root.join("disposable-history-workspace/retained")).unwrap(),
        "disposable history workspace"
    );
    for (key, expected) in [
        ("oldRequest", vec![&first, &second, &shared]),
        ("newRequest", vec![&second, &first, &shared]),
    ] {
        let actual: Vec<(String, String)> = sqlx::query_as(
            "SELECT kind, location FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal",
        ).bind(lifecycle[key].as_str().unwrap()).fetch_all(db.pool()).await.unwrap();
        let expected: Vec<(String, String)> = expected
            .iter()
            .enumerate()
            .map(|(i, path)| {
                (
                    if i == 2 { "directory" } else { "git_checkout" }.into(),
                    path.to_string_lossy().into_owned(),
                )
            })
            .collect();
        assert_eq!(actual, expected);
    }

    assert!(
        reopened_provider
            .calls
            .load(std::sync::atomic::Ordering::SeqCst)
            >= 8
    );
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(&managed_root)
                .join(&second_exposure)
                .join("created")
        )
        .unwrap(),
        "new managed content"
    );
    let outcomes: Vec<(String, String)> = sqlx::query_as("SELECT leaf_name, outcome FROM managed_direct_turn_file_effects WHERE conversation_id=?1 ORDER BY rowid")
        .bind(runtime_id).fetch_all(db.pool()).await.unwrap();
    assert_eq!(
        outcomes,
        vec![
            ("created".into(), "created".into()),
            ("original".into(), "refused".into()),
            ("created".into(), "created".into())
        ]
    );
    assert_eq!(
        std::fs::read_to_string(first.join("original")).unwrap(),
        "first sentinel"
    );
    assert_eq!(
        std::fs::read_to_string(second.join("original")).unwrap(),
        "second sentinel"
    );
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(&managed_root)
                .join(&second_exposure)
                .join("original")
        )
        .unwrap(),
        "edited managed content"
    );
    let edit_outcomes: Vec<(String, String, String)> = sqlx::query_as("SELECT outcome, effect_token, custody_workspace FROM managed_direct_turn_edits WHERE conversation_id=?1 ORDER BY rowid")
        .bind(runtime_id).fetch_all(db.pool()).await.unwrap();
    assert_eq!(edit_outcomes.len(), 3);
    assert_eq!(edit_outcomes[2].0, "exchanged");
    assert_eq!(edit_outcomes[0].0, "refused");
    assert_eq!(edit_outcomes[1].0, "exchanged");
    assert_eq!(
        std::fs::read_to_string(
            std::path::Path::new(&edit_outcomes[1].2)
                .join(format!(".phoenix-edit-{}", edit_outcomes[1].1))
        )
        .unwrap(),
        "second sentinel"
    );
    assert!(!first.join("created").exists());
    assert!(!second.join("created").exists());
    assert!(!shared.join("created").exists());
    for root in [&first, &second, &shared] {
        assert!(!root.join("refused-unique").exists());
    }
    for exposure in [&first_exposure, &second_exposure] {
        assert!(!std::path::Path::new(&managed_root)
            .join(exposure)
            .join("refused-unique")
            .exists());
    }
    for (checkout, expected) in [
        (first.clone(), ""),
        (second.clone(), ""),
        (
            std::path::Path::new(&managed_root).join(&first_exposure),
            " M original\n?? created\n",
        ),
        (
            std::path::Path::new(&managed_root).join(&second_exposure),
            " M original\n?? created\n",
        ),
    ] {
        let status = phoenix_core::git::test_command(&[])
            .args(["status", "--porcelain", "--untracked-files=all"])
            .current_dir(checkout)
            .output()
            .unwrap();
        assert!(status.status.success());
        assert_eq!(String::from_utf8(status.stdout).unwrap(), expected);
    }
    std::fs::write(root.join("edit-restart.json"), serde_json::to_vec(&serde_json::json!({
        "conversation": runtime_id,
        "request": lost_request,
        "product": lost["productId"],
        "project": project_id,
        "roots": captured,
        "managed_root": managed_root,
        "initial_parent_entries": initial_parent_entries,
        "reordered_request": new_request,
        "reordered_workspace": new_workspace,
        "checkout": std::path::Path::new(&managed_root).join(&second_exposure),
        "first_checkout": std::path::Path::new(&managed_root).join(&first_exposure),
        "retained": std::path::Path::new(&edit_outcomes[1].2).join(format!(".phoenix-edit-{}", edit_outcomes[1].1)),
    })).unwrap()).unwrap();
    eprintln!("managed journey: verified, stopping servers");
    server.abort();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn seed_disposable_history(db: &phoenix_db::Database, root: &std::path::Path) -> String {
    let workspace = root.join("disposable-history-workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("retained"), "disposable history workspace").unwrap();
    let conversation = db
        .create_conversation(
            "disposable-history",
            "disposable-history",
            workspace.to_str().unwrap(),
            true,
            None,
            None,
        )
        .await
        .unwrap();
    db.add_message(
        "disposable-history-message",
        &conversation.id,
        &phoenix_db::MessageContent::user("Disposable History witness retained."),
        None,
        None,
    )
    .await
    .unwrap();
    db.finish_rerunnable_close(
        &conversation.product_conversation_id,
        &conversation.id,
        "Disposable History witness retained.",
    )
    .await
    .unwrap();
    conversation.product_conversation_id.as_str().to_owned()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn managed_single_project_real_browser() {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    struct EditInodeSwap {
        checkout: std::path::PathBuf,
        displaced: std::path::PathBuf,
    }
    impl Drop for EditInodeSwap {
        fn drop(&mut self) {
            // Only remove fixture-owned paths; preserve unexpected entries as evidence.
            let _ = std::fs::remove_file(self.checkout.join("original"));
            let _ = std::fs::remove_dir(&self.checkout);
            let _ = std::fs::rename(&self.displaced, &self.checkout);
        }
    }
    struct GitMarker(std::path::PathBuf);
    impl Drop for GitMarker {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    if std::env::var_os("PHOENIX_MANAGED_PROJECT_BROWSER_QUALIFY").is_none() {
        return;
    }
    supplied_project_browser_journey(false).await;
    supplied_project_browser_journey(true).await;
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let source = root.join("solo-source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("original"), "original content").unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "original"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-q",
            "-m",
            "initial",
        ],
    ] {
        assert!(phoenix_core::git::test_command(&[])
            .args(args)
            .current_dir(&source)
            .status()
            .unwrap()
            .success());
    }
    let alternate = root.join("alternate-source");
    assert!(phoenix_core::git::test_command(&[])
        .arg("clone")
        .arg(&source)
        .arg(&alternate)
        .status()
        .unwrap()
        .success());
    #[cfg(target_os = "linux")]
    let parent = root.join("compositions");
    #[cfg(target_os = "macos")]
    let parent = root.join("Developer/Phoenix");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&parent)
        .unwrap();
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let db_path = root.join("single-journey.db");
    let db = phoenix_db::Database::open_migrated_for_test(db_path.to_str().unwrap())
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let db = db.with_qualification_composition_parent(&parent).unwrap();
    #[cfg(target_os = "macos")]
    let db = db.with_disposable_mac_managed_project_home(&root).unwrap();
    let history_product = seed_disposable_history(&db, &root).await;
    let provider = std::sync::Arc::new(ManagedJourneyLlm {
        checkout: Some("solo-source".into()),
        ..Default::default()
    });
    let mut state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        provider.clone(),
    );
    state.runtime_env = std::sync::Arc::new(private_explorer_runtime(&root));
    crate::api::federation::gate::enable_test_federation(&mut state);
    state.runtime.start_creation_worker().await.unwrap();
    state.runtime.start_direct_turn_worker().await.unwrap();
    let app = project_fixture_router(&state, workspace, EditTasks::default(), parent.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let mut child = tokio::process::Command::new("node")
        .arg(workspace.join("ui/scripts/managed-single-project-journey.mjs"))
        .current_dir(workspace.join("ui"))
        .env("PHOENIX_PROJECT_BASE_URL", format!("http://{address}"))
        .env(
            "PHOENIX_PROJECT_PASSWORD",
            crate::api::federation::gate::TEST_OWNER_PASSWORD,
        )
        .env("PHOENIX_PROJECT_GIT_ROOT", &source)
        .env("PHOENIX_PROJECT_ALTERNATE_ROOT", &alternate)
        .env(
            "PHOENIX_PROJECT_ORDINARY_HOME",
            root.join("explorer-private-runtime"),
        )
        .env("PHOENIX_HISTORY_PRODUCT", &history_product)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let marker: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(marker["phase"], "single-paused-reloaded");
    println!("{marker}");
    assert!(db
        .get_product_creation_job(marker["requestId"].as_str().unwrap())
        .await
        .unwrap()
        .is_none());
    input.write_all(b"continue\n").await.unwrap();
    line.clear();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let marker: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(marker["phase"], "single-created");
    assert_eq!(marker["identicalRetry"], true);
    assert_eq!(marker["twoLaunches"], true);
    println!("{marker}");
    let mut checkouts = Vec::new();
    let mut checkout_names = Vec::new();
    let mut checkout_identities = Vec::new();
    let mut checkout_custodies = Vec::new();
    let mut runtime_ids = Vec::new();
    for key in ["first", "second"] {
        let request = marker[key]["request_id"].as_str().unwrap();
        let job = db.get_product_creation_job(request).await.unwrap().unwrap();
        let runtime_id = job.published_conversation_id.as_deref().unwrap();
        let handle = state
            .runtime
            .private_project_test_handle(runtime_id)
            .await
            .unwrap();
        let mut phases = handle.state_rx.clone();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
            loop {
                if phases.borrow_and_update().phase == crate::state_machine::ConvState::Idle {
                    break;
                }
                phases.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let destination = db
            .verify_published_managed_project_workspace(request)
            .await
            .unwrap();
        let plan = db.managed_project_plan(request).await.unwrap();
        assert_eq!(plan.roots().len(), 1);
        assert!(plan.shared().is_none());
        let phoenix_db::ManagedProjectRoot::Checkout { source, .. } = &plan.roots()[0] else {
            panic!("single root must be a checkout");
        };
        checkout_names.push(source.file_name().unwrap().to_str().unwrap().to_owned());
        let checkout = std::path::PathBuf::from(destination);
        assert_eq!(checkout.parent(), Some(parent.as_path()));
        assert_eq!(checkout, checkout.canonicalize().unwrap());
        assert!(checkout.join(".git").is_file());
        assert!(!checkout.join(plan.roots()[0].exposure()).exists());
        let roots = db.published_project_browser_roots(request).await.unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].path, checkout);
        let cwd = db.get_conversation(runtime_id).await.unwrap().cwd;
        assert_eq!(std::path::Path::new(&cwd), checkout);
        let metadata = std::fs::symlink_metadata(&checkout).unwrap();
        let identity = format!("{}:{}", metadata.dev(), metadata.ino());
        assert_eq!(roots[0].identity, identity);
        let custody = db
            .parent_first_checkout_custody(request)
            .await
            .unwrap()
            .expect("persisted checkout-root custody");
        let custody_path = std::path::Path::new(&custody.0);
        assert_eq!(custody_path.parent(), checkout.parent());
        assert_ne!(custody_path, checkout.as_path());
        assert_ne!(custody.1, identity);
        let physical = std::fs::symlink_metadata(custody_path).unwrap();
        assert!(physical.is_dir());
        assert_eq!(custody.1, format!("{}:{}", physical.dev(), physical.ino()));
        checkout_custodies.push(custody);
        checkout_identities.push(identity);
        runtime_ids.push(runtime_id.to_owned());
        checkouts.push(checkout);
    }
    assert_ne!(checkouts[0], checkouts[1]);
    let request = marker["second"]["request_id"].as_str().unwrap();
    let displaced = checkouts[1].with_extension("displaced");
    std::fs::rename(&checkouts[1], &displaced).unwrap();
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&checkouts[1])
        .unwrap();
    assert!(db
        .verify_published_managed_project_workspace(request)
        .await
        .is_err());
    assert!(db.published_project_browser_roots(request).await.is_err());
    let second_job = db.get_product_creation_job(request).await.unwrap().unwrap();
    let second_runtime = second_job.published_conversation_id.as_deref().unwrap();
    let rejected_message = uuid::Uuid::new_v4().to_string();
    let rejected = state
        .runtime
        .prepare_managed_followup(second_runtime, request, &rejected_message)
        .await;
    assert!(matches!(rejected, Err(ref error) if error.contains("workspace directory changed")));
    let turns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM durable_turns WHERE conversation_id=?1 AND client_turn_key=?2",
    )
    .bind(second_runtime)
    .bind(&rejected_message)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(turns, 0);
    assert_eq!(std::fs::read_dir(&checkouts[1]).unwrap().count(), 0);
    assert_eq!(
        std::fs::read(displaced.join("original")).unwrap(),
        b"original content"
    );
    std::fs::remove_dir(&checkouts[1]).unwrap();
    std::fs::rename(&displaced, &checkouts[1]).unwrap();
    db.verify_published_managed_project_workspace(request)
        .await
        .unwrap();
    assert!(sqlx::query(
        "UPDATE project_parent_first_preparations SET shared_link_attempted=1 WHERE request_id=?1"
    )
    .bind(request)
    .execute(db.pool())
    .await
    .is_err());
    let checkout = checkouts[1].clone();
    let edit_probe_finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let finished = edit_probe_finished.clone();
    let _edit_probe = crate::runtime::traits::probe_managed_edit_resolution(
        second_runtime.to_owned(),
        Box::new(move || {
            let displaced = checkout.with_extension("edit-displaced");
            std::fs::rename(&checkout, &displaced).unwrap();
            let swap = EditInodeSwap {
                checkout,
                displaced,
            };
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&swap.checkout)
                .unwrap();
            std::fs::write(swap.checkout.join("original"), "original content").unwrap();
            Box::new(move || {
                assert_eq!(
                    std::fs::read(swap.checkout.join("original")).unwrap(),
                    b"original content"
                );
                assert_eq!(
                    std::fs::read(swap.displaced.join("original")).unwrap(),
                    b"original content"
                );
                assert_eq!(std::fs::read_dir(&swap.checkout).unwrap().count(), 1);
                drop(swap);
                finished.store(true, std::sync::atomic::Ordering::Release);
            })
        }),
    );
    let paths = format!(
        "{}\n",
        serde_json::json!({"firstCheckout": checkouts[0], "secondCheckout": checkouts[1]})
    );
    input.write_all(paths.as_bytes()).await.unwrap();
    line.clear();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let warm: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(warm["phase"], "single-warm-followup-and-inode-refusal");
    assert!(edit_probe_finished.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(
        std::fs::read(checkouts[1].join("original")).unwrap(),
        b"original content"
    );
    db.verify_published_managed_project_workspace(request)
        .await
        .unwrap();
    println!("{warm}");
    let edits: i64 =
        sqlx::query_scalar("SELECT count(*) FROM managed_direct_turn_edits WHERE request_id=?1")
            .bind(request)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(edits, 0, "replacement edit must never enter custody");
    let (custody_path, _) = &checkout_custodies[1];
    let custody_path = std::path::PathBuf::from(custody_path);
    let kept_entries = |path: &std::path::Path| -> Vec<_> {
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort_unstable();
        entries
    };
    let before = kept_entries(&custody_path);
    let checkout_before = kept_entries(&checkouts[1]);
    let marker_probe_finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let finished = marker_probe_finished.clone();
    let probe_path = custody_path.clone();
    let _marker_probe = crate::runtime::traits::probe_managed_edit_resolution(
        second_runtime.to_owned(),
        Box::new(move || {
            let marker = GitMarker(probe_path.join(".git"));
            assert!(!marker.0.exists());
            std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&marker.0)
                .unwrap()
                .write_all(b"gitdir: ../fixture-gitdir\n")
                .unwrap();
            Box::new(move || {
                drop(marker);
                finished.store(true, std::sync::atomic::Ordering::Release);
            })
        }),
    );
    input.write_all(b"custody-marker\n").await.unwrap();
    line.clear();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let custody_refusal: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        custody_refusal["phase"],
        "single-custody-marker-edit-refused"
    );
    assert!(marker_probe_finished.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(
        kept_entries(&custody_path),
        before,
        "no new edit or observation evidence"
    );
    assert_eq!(kept_entries(&checkouts[1]), checkout_before);
    assert_eq!(
        std::fs::read(checkouts[1].join("original")).unwrap(),
        b"original content"
    );
    let edits: i64 =
        sqlx::query_scalar("SELECT count(*) FROM managed_direct_turn_edits WHERE request_id=?1")
            .bind(request)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        edits, 0,
        "Git-visible custody must be refused before edit admission"
    );
    for runtime_id in &runtime_ids {
        let handle = state
            .runtime
            .private_project_test_handle(runtime_id)
            .await
            .unwrap();
        let mut phases = handle.state_rx.clone();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
            while phases.borrow_and_update().phase != crate::state_machine::ConvState::Idle {
                phases.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        state
            .runtime
            .evict_runtime(
                runtime_id,
                crate::runtime::EvictionReason::SteeringReconciliation,
            )
            .await;
        phoenix_time::timer::timeout(std::time::Duration::from_secs(60), handle.event_tx.closed())
            .await
            .unwrap();
    }
    state.runtime.external_effect_shutdown().cancel();
    state
        .runtime
        .signal_fatal_local_authority("single_journey_cold_reopen");
    server.abort();
    let _ = server.await;
    drop(state);
    db.pool().close().await;
    drop(db);
    let db = phoenix_db::Database::open_migrated_for_test(db_path.to_str().unwrap())
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let db = db.with_qualification_composition_parent(&parent).unwrap();
    #[cfg(target_os = "macos")]
    let db = db.with_disposable_mac_managed_project_home(&root).unwrap();
    for key in ["first", "second"] {
        let request = marker[key]["request_id"].as_str().unwrap();
        let index = usize::from(key == "second");
        let checkout = &checkouts[index];
        let (custody_path, _) = &checkout_custodies[index];
        let git_marker = std::path::Path::new(custody_path).join(".git");
        std::fs::create_dir(&git_marker).unwrap();
        let refused = db
            .verify_published_managed_project_workspace(request)
            .await
            .unwrap_err();
        std::fs::remove_dir(&git_marker).unwrap();
        assert!(
            refused
                .to_string()
                .contains("checkout custody contains a Git marker"),
            "{refused}"
        );
        assert_eq!(
            db.parent_first_checkout_custody(request)
                .await
                .unwrap()
                .unwrap(),
            checkout_custodies[index]
        );
        let destination = db
            .verify_published_managed_project_workspace(request)
            .await
            .unwrap();
        assert_eq!(std::path::Path::new(&destination), checkout);
        let roots = db.published_project_browser_roots(request).await.unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(&roots[0].path, checkout);
        assert_eq!(
            roots[0].identity,
            checkout_identities[usize::from(key == "second")]
        );
    }
    let mut state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        std::sync::Arc::new(ManagedJourneyLlm {
            checkout: Some(checkout_names[1].clone()),
            ..Default::default()
        }),
    );
    crate::api::federation::gate::enable_test_federation(&mut state);
    state.runtime.start_creation_worker().await.unwrap();
    state.runtime.start_direct_turn_worker().await.unwrap();
    let app = project_fixture_router(&state, workspace, EditTasks::default(), parent);
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    input.write_all(b"cold\n").await.unwrap();
    line.clear();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let cold: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(cold["phase"], "single-cold-followup");
    line.clear();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let disposable: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(disposable["phase"], "single-disposable-member");
    println!("{disposable}");
    let disposable_request = disposable["requestId"].as_str().unwrap();
    let job = db
        .get_product_creation_job(disposable_request)
        .await
        .unwrap()
        .unwrap();
    let product = job.published_product_id.as_ref().unwrap();
    let transcript = job.published_conversation_id.as_deref().unwrap();
    assert_eq!(product.as_str(), disposable["productId"].as_str().unwrap());
    let project_id: String = sqlx::query_scalar("SELECT c.project_id FROM managed_project_members m JOIN product_creation_projects c ON c.request_id=m.request_id JOIN product_creation_jobs j ON j.request_id=m.request_id WHERE m.request_id=?1 AND j.product_conversation_id=?2")
        .bind(disposable_request).bind(product.as_str()).fetch_one(db.pool()).await.unwrap();
    assert_eq!(project_id, disposable["projectId"].as_str().unwrap());
    let disposable_workspace = db
        .verify_published_managed_project_workspace(disposable_request)
        .await
        .unwrap();
    let witness_path = std::path::Path::new(&disposable_workspace).join("history-witness");
    std::fs::write(&witness_path, "same Project workspace retained").unwrap();
    db.add_message(
        "same-project-history-witness",
        transcript,
        &phoenix_db::MessageContent::user("Same Project disposable History witness."),
        None,
        None,
    )
    .await
    .unwrap();
    db.finish_rerunnable_close(product, transcript, "Disposable fixture History")
        .await
        .unwrap();
    input.write_all(b"continue\n").await.unwrap();
    input.shutdown().await.unwrap();
    drop(input);
    let mut remaining = String::new();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_to_string(&mut remaining),
    )
    .await
    .unwrap()
    .unwrap();
    let status = phoenix_time::timer::timeout(std::time::Duration::from_secs(30), child.wait())
        .await
        .expect("single browser did not exit after closing stdout")
        .unwrap();
    println!("{remaining}");
    assert!(
        status.success(),
        "single browser failed: {status}; {remaining}"
    );
    let lifecycle: serde_json::Value = remaining
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value["phase"] == "single-project-edited-archived")
        .expect("single lifecycle witness");
    assert_eq!(lifecycle["historyRetained"], true);
    assert_eq!(
        std::fs::read_to_string(&witness_path).unwrap(),
        "same Project workspace retained"
    );
    let retained: (bool, String, bool) = sqlx::query_as("SELECT p.archived, pc.ordinary_lifecycle, c.archived FROM managed_project_members m JOIN product_creation_projects cp ON cp.request_id=m.request_id JOIN named_projects p ON p.id=cp.project_id JOIN product_creation_jobs j ON j.request_id=m.request_id JOIN product_conversations pc ON pc.id=j.product_conversation_id JOIN conversations c ON c.id=j.published_conversation_id WHERE m.request_id=?1")
        .bind(disposable_request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(retained, (true, "history".to_owned(), true));
    assert!(db
        .get_messages(transcript)
        .await
        .unwrap()
        .iter()
        .any(|message| message.message_id == "same-project-history-witness"));
    assert_eq!(
        std::fs::read_to_string(root.join("disposable-history-workspace/retained")).unwrap(),
        "disposable history workspace"
    );
    for (key, expected) in [("oldRequest", &source), ("newRequest", &alternate)] {
        let captured: Vec<(String, String)> = sqlx::query_as(
            "SELECT kind, location FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal",
        ).bind(lifecycle[key].as_str().unwrap()).fetch_all(db.pool()).await.unwrap();
        assert_eq!(
            captured,
            vec![(
                "git_checkout".into(),
                expected.to_string_lossy().into_owned()
            )]
        );
    }
    server.abort();
}

#[cfg(target_os = "macos")]
fn is_finder_store(path: &std::path::Path) -> bool {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    let mut header = [0; 8];
    metadata.is_file()
        && metadata.nlink() == 1
        && file.read_exact(&mut header).is_ok()
        && &header == b"\0\0\0\x01Bud1"
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assert_managed_recovery_parent(parent: &std::path::Path, mut expected: Vec<std::ffi::OsString>) {
    let mut observed: Vec<_> = std::fs::read_dir(parent)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), entry.file_type().unwrap())
        })
        .collect();
    observed.sort_by(|a, b| a.0.cmp(&b.0));
    expected.sort();
    #[cfg(target_os = "macos")]
    let finder_opt_in = std::env::var("PHOENIX_PROJECT_FINDER_QUALIFY").as_deref() == Ok("1");
    #[cfg(not(target_os = "macos"))]
    let finder_opt_in = false;
    #[cfg(target_os = "macos")]
    let accepted_finder_metadata = finder_opt_in
        && observed.iter().any(|(name, kind)| {
            name == ".DS_Store"
                && !expected.contains(name)
                && kind.is_file()
                && is_finder_store(&parent.join(name))
        });
    #[cfg(not(target_os = "macos"))]
    let accepted_finder_metadata = false;
    let actual: Vec<_> = observed
        .iter()
        .filter(|(name, _)| !(accepted_finder_metadata && name == ".DS_Store"))
        .map(|(name, _)| name.clone())
        .collect();
    let diagnostic: Vec<_> = observed
        .iter()
        .map(|(name, kind)| {
            let label = if kind.is_symlink() {
                "symlink"
            } else if kind.is_dir() {
                "directory"
            } else if kind.is_file() {
                "regular file"
            } else {
                "special file"
            };
            (name, label)
        })
        .collect();
    eprintln!(
        "managed recovery parent: path={parent:?} observed={diagnostic:?} expected={expected:?} \
         finder_opt_in={finder_opt_in} accepted_finder_metadata={accepted_finder_metadata}"
    );
    assert_eq!(actual, expected, "unexpected entries under {parent:?}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_lines)]
async fn managed_edit_journey_restart_recovery() {
    use std::os::unix::fs::MetadataExt;
    let root =
        std::fs::canonicalize(std::env::var_os("PHOENIX_EDIT_JOURNEY_ROOT").unwrap()).unwrap();
    let marker: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("edit-restart.json")).unwrap()).unwrap();
    let conversation = marker["conversation"].as_str().unwrap();
    let checkout = std::path::Path::new(marker["checkout"].as_str().unwrap());
    let retained = std::path::Path::new(marker["retained"].as_str().unwrap());
    let db =
        phoenix_db::Database::open_migrated_for_test(root.join("journey.db").to_str().unwrap())
            .await
            .unwrap();
    #[cfg(target_os = "linux")]
    let db = db
        .with_qualification_composition_parent(&root.join("compositions"))
        .unwrap();
    #[cfg(target_os = "macos")]
    let db = db.with_disposable_mac_managed_project_home(&root).unwrap();
    let request = marker["request"].as_str().unwrap();
    let product = marker["product"].as_str().unwrap();
    let saved_roots: Vec<(String, String)> =
        serde_json::from_value(marker["roots"].clone()).unwrap();
    let roots: Vec<(String, String)> = sqlx::query_as("SELECT kind, location FROM product_creation_project_roots WHERE request_id=?1 ORDER BY ordinal")
        .bind(request).fetch_all(db.pool()).await.unwrap();
    assert_eq!(roots, saved_roots);
    let acceptance: (String, String, String, String, String) = sqlx::query_as("SELECT j.product_conversation_id, j.status, j.published_conversation_id, p.project_id, j.objective FROM product_creation_jobs j JOIN product_creation_projects p ON p.request_id=j.request_id WHERE j.request_id=?1")
        .bind(request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(
        acceptance,
        (
            product.into(),
            "published".into(),
            conversation.into(),
            marker["project"].as_str().unwrap().into(),
            "Analyze the managed Project journey.".into()
        )
    );
    for query in [
        "SELECT count(*) FROM product_creation_jobs WHERE request_id=?1",
        "SELECT count(*) FROM product_creation_projects WHERE request_id=?1",
        "SELECT count(*) FROM managed_project_members WHERE request_id=?1",
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(request)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 1);
    }
    let managed_root = db
        .verify_published_managed_project_workspace(request)
        .await
        .unwrap();
    assert_eq!(managed_root, marker["managed_root"].as_str().unwrap());
    let parent = std::path::Path::new(&managed_root).parent().unwrap();
    assert!(std::path::Path::new(&managed_root).is_dir());
    let reordered = db
        .verify_published_managed_project_workspace(marker["reordered_request"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(reordered, marker["reordered_workspace"].as_str().unwrap());
    assert_ne!(reordered, managed_root);
    assert!(std::path::Path::new(&reordered).is_dir());
    let reordered_path = std::path::Path::new(&reordered);
    assert_eq!(reordered_path.parent(), Some(parent));
    let mut expected: Vec<std::ffi::OsString> =
        serde_json::from_value(marker["initial_parent_entries"].clone()).unwrap();
    expected.extend([
        std::path::Path::new(&managed_root)
            .file_name()
            .unwrap()
            .to_os_string(),
        reordered_path.file_name().unwrap().to_os_string(),
    ]);
    assert_managed_recovery_parent(parent, expected);
    eprintln!("managed journey: fresh-process acceptance, captured roots and workspace verified");
    let provider = std::sync::Arc::new(ManagedJourneyLlm {
        expected_read: "second sentinel",
        ..Default::default()
    });
    let mut state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        provider.clone(),
    );
    crate::api::federation::gate::enable_test_federation(&mut state);
    state.runtime.start_direct_turn_worker().await.unwrap();
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    #[cfg(target_os = "linux")]
    let parent = root.join("compositions");
    #[cfg(target_os = "macos")]
    let parent = root.join("Developer/Phoenix");
    let app = project_fixture_router(&state, workspace, EditTasks::default(), parent);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let observation = reqwest::Client::new()
        .get(format!(
            "http://{address}/api/product-conversations/creation/{request}"
        ))
        .bearer_auth(crate::api::federation::gate::TEST_OWNER_PASSWORD)
        .send()
        .await
        .unwrap();
    assert_eq!(observation.status(), reqwest::StatusCode::OK);
    let observation: serde_json::Value = observation.json().await.unwrap();
    assert_eq!(observation["kind"], "published");
    assert_eq!(observation["request_id"], request);
    assert_eq!(observation["product_conversation_id"], product);
    let url =
        format!("http://{address}/api/managed-projects/conversations/{conversation}/edit-recovery");
    assert_eq!(
        reqwest::get(&url).await.unwrap().status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    let response = reqwest::Client::new()
        .get(&url)
        .bearer_auth(crate::api::federation::gate::TEST_OWNER_PASSWORD)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let page: serde_json::Value = response.json().await.unwrap();
    assert_eq!(page["records"].as_array().unwrap().len(), 2);
    assert_eq!(
        page["records"][0]["checkout_path_on_server"],
        marker["first_checkout"]
    );
    assert_eq!(
        page["records"][1]["checkout_path_on_server"],
        marker["checkout"]
    );
    for (record, path) in page["records"]
        .as_array()
        .unwrap()
        .iter()
        .zip([&marker["first_checkout"], &marker["checkout"]])
    {
        let metadata = std::fs::metadata(path.as_str().unwrap()).unwrap();
        assert_eq!(
            record["checkout_device_inode"],
            format!("{}:{}", metadata.dev(), metadata.ino())
        );
        assert_eq!(record["outcome"], "exchanged");
    }
    assert_eq!(page["records"][0]["outcome"], "exchanged");
    let first_retained = std::path::Path::new(
        page["records"][0]["candidate_path_on_server"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(std::fs::read(first_retained).unwrap(), b"first sentinel");
    assert_eq!(
        page["records"][1]["candidate_path_on_server"],
        retained.to_str().unwrap()
    );
    assert_eq!(std::fs::read(retained).unwrap(), b"second sentinel");
    assert_eq!(
        std::fs::read(checkout.join("original")).unwrap(),
        b"edited managed content"
    );
    let custody_workspace = retained.parent().unwrap();
    let moved = custody_workspace.with_extension("recovery-restart-moved");
    assert!(!moved.exists());
    let original_metadata = std::fs::metadata(custody_workspace).unwrap();
    let original_identity = format!("{}:{}", original_metadata.dev(), original_metadata.ino());
    assert_eq!(
        page["records"][0]["workspace_device_inode"],
        original_identity
    );
    std::fs::rename(custody_workspace, &moved).unwrap();
    std::fs::create_dir(custody_workspace).unwrap();
    let replacement_metadata = std::fs::metadata(custody_workspace).unwrap();
    assert_ne!(
        (original_metadata.dev(), original_metadata.ino()),
        (replacement_metadata.dev(), replacement_metadata.ino())
    );
    let moved_response = reqwest::Client::new()
        .get(&url)
        .bearer_auth(crate::api::federation::gate::TEST_OWNER_PASSWORD)
        .send()
        .await
        .unwrap();
    assert_eq!(moved_response.status(), reqwest::StatusCode::OK);
    let moved_page: serde_json::Value = moved_response.json().await.unwrap();
    assert_eq!(moved_page["records"], page["records"]);
    assert!(moved_page["guidance"]
        .as_str()
        .unwrap()
        .contains("If moved or mismatched"));
    assert_eq!(
        std::fs::read(moved.join(retained.file_name().unwrap())).unwrap(),
        b"second sentinel"
    );
    assert_eq!(
        std::fs::read(moved.join(first_retained.file_name().unwrap())).unwrap(),
        b"first sentinel"
    );
    std::fs::remove_dir(custody_workspace).unwrap();
    std::fs::rename(&moved, custody_workspace).unwrap();
    let outcomes: Vec<String> = sqlx::query_scalar(
        "SELECT outcome FROM managed_direct_turn_edits WHERE conversation_id=?1 ORDER BY rowid",
    )
    .bind(conversation)
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(outcomes, ["refused", "exchanged", "exchanged"]);
    assert_eq!(provider.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(db
        .workflow_repository()
        .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
            conversation.to_owned()
        ))
        .await
        .unwrap()
        .is_none());
    server.abort();
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::too_many_lines)]
async fn managed_opening_recovers_across_process_restart() {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::atomic::Ordering;
    let mode = std::env::var("PHOENIX_MANAGED_RESTART_TEST").ok();
    if mode.is_none() {
        let temp = tempfile::tempdir().unwrap();
        for (scenario, modes) in [
            ("locks", &["locks"][..]),
            ("opening", &["stage", "recover"][..]),
            ("owner-stop", &["stage", "stop"][..]),
            (
                "interrupted",
                &["stage", "interrupt", "recover-interrupted"][..],
            ),
        ] {
            let scenario_root = temp.path().join(scenario);
            std::fs::create_dir(&scenario_root).unwrap();
            for child_mode in modes {
                let log_path = scenario_root.join(format!("{child_mode}.log"));
                let log = std::fs::File::create(&log_path).unwrap();
                let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "api::handlers::project_blueprint_browser_fixture::managed_opening_recovers_across_process_restart", "--nocapture"])
                    .env("PHOENIX_MANAGED_RESTART_TEST", child_mode)
                    .env("PHOENIX_MANAGED_RESTART_ROOT", &scenario_root)
                    .env("PHOENIX_MANAGED_PROJECTS", "1")
                    .stdout(log.try_clone().unwrap())
                    .stderr(log)
                    .spawn().unwrap();
                let deadline = phoenix_time::Instant::now()
                    + std::time::Duration::from_secs(if *child_mode == "locks" {
                        600
                    } else {
                        300
                    });
                let status = loop {
                    if let Some(status) = child.try_wait().unwrap() {
                        break status;
                    }
                    if phoenix_time::Instant::now() >= deadline {
                        child.kill().unwrap();
                        child.wait().unwrap();
                        panic!(
                            "{scenario}/{child_mode} timed out: {}",
                            std::fs::read_to_string(&log_path).unwrap()
                        );
                    }
                    // test-timing-allow: try_wait observes child exit; the interval backs off subprocess polling under a deadline.
                    phoenix_time::timer::sleep(std::time::Duration::from_millis(50)).await;
                };
                assert!(
                    status.success(),
                    "{scenario}/{child_mode}: {}",
                    std::fs::read_to_string(&log_path).unwrap()
                );
            }
            assert!(
                scenario_root.join("request").exists(),
                "stage child did not execute"
            );
            assert!(
                scenario_root.join("recovered").exists(),
                "recovery child did not execute"
            );
        }
        return;
    }
    let root = std::path::PathBuf::from(std::env::var_os("PHOENIX_MANAGED_RESTART_ROOT").unwrap());
    let parent = root.join("compositions");
    if matches!(mode.as_deref(), Some("stage" | "locks")) {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&parent)
            .unwrap();
        let mut roots = Vec::new();
        for name in ["first", "second"] {
            let checkout = root.join(name);
            std::fs::create_dir(&checkout).unwrap();
            assert!(phoenix_core::git::test_command(&[])
                .args(["init", "-q", "-b", "main"])
                .arg(&checkout)
                .status()
                .unwrap()
                .success());
            std::fs::write(checkout.join("original"), "original content").unwrap();
            assert!(phoenix_core::git::test_command(&[])
                .args(["add", "original"])
                .current_dir(&checkout)
                .status()
                .unwrap()
                .success());
            assert!(phoenix_core::git::test_command(&[])
                .args([
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "-q",
                    "-m",
                    "initial"
                ])
                .current_dir(&checkout)
                .status()
                .unwrap()
                .success());
            roots.push(ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: checkout.to_str().unwrap().into(),
            });
        }
        let shared = root.join("shared");
        std::fs::create_dir(&shared).unwrap();
        roots.push(ProjectBlueprintRoot {
            kind: ProjectRootKind::Directory,
            location: shared.to_str().unwrap().into(),
        });
        let db =
            phoenix_db::Database::open_migrated_for_test(root.join("restart.db").to_str().unwrap())
                .await
                .unwrap()
                .with_qualification_composition_parent(&parent)
                .unwrap();
        let lock_gate = std::sync::Arc::new(QualificationGate::default());
        let provider = std::sync::Arc::new(ProjectQualificationLlm {
            allow_any_objective: true,
            gate: (mode.as_deref() == Some("locks")).then(|| lock_gate.clone()),
        });
        let state =
            super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(db.clone(), provider);
        let project = uuid::Uuid::new_v4().to_string();
        let request = uuid::Uuid::new_v4().to_string();
        db.insert_project_blueprint(&project, "restart", &roots)
            .await
            .unwrap();
        let blueprint = db.get_project_blueprint(&project).await.unwrap().unwrap();
        let capture =
            crate::project_root_observation::validate_project_capture(&blueprint).unwrap();
        if mode.as_deref() == Some("locks") {
            let mut requests: Vec<String> =
                (0..10).map(|_| uuid::Uuid::new_v4().to_string()).collect();
            requests.sort();
            let mut published = Vec::new();
            for request in &requests {
                let input = crate::api::types::CreateProductConversationRequest {
                    request_id: request.clone(), cwd: project.clone(), model: None, effort: None,
                    objective: "Inspect the restart Project member".into(), llm_language: None,
                    images: Vec::new(), access_plan: None,
                    workspace: phoenix_core::domain::product_creation::ProductCreationWorkspace::ManagedWorktree,
                };
                crate::conversation_actions::accept_managed_project_member(
                    &state.runtime,
                    &project,
                    &input,
                    &roots
                        .iter()
                        .map(|root| {
                            (
                                match root.kind {
                                    ProjectRootKind::GitCheckout => "git_checkout",
                                    ProjectRootKind::Directory => "directory",
                                }
                                .to_string(),
                                root.location.clone(),
                            )
                        })
                        .collect::<Vec<_>>(),
                    Some(&capture),
                )
                .await
                .unwrap();
                crate::runtime::creation_worker::drain_pending_jobs(&state.runtime)
                    .await
                    .unwrap();
                phoenix_db::list_write::query("UPDATE product_creation_jobs SET delivery_retry_at_unix_micros = NULL WHERE request_id = ?1 AND status = 'delivery_pending'")
                    .bind(request).execute(db.pool()).await.unwrap();
                let claim = db
                    .claim_next_product_creation_delivery(
                        "lock-stage",
                        "lock-token",
                        phoenix_time::utc_now(),
                        chrono::Duration::minutes(10),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(claim.job.request_id, *request);
                crate::runtime::creation_worker::publish_managed_without_wake_for_test(
                    &state.runtime,
                    &claim,
                )
                .await
                .unwrap();
                let job = db.get_product_creation_job(request).await.unwrap().unwrap();
                assert_eq!(job.status, "published");
                published.push(job.published_conversation_id.unwrap());
            }
            let mut guards = Vec::new();
            for id in &published[..9] {
                guards.push(state.runtime.lock_message_acceptance(id).await);
            }
            let active =
                std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
            let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
            let mut cursor = String::new();
            state
                .runtime
                .reconcile_managed_opening_wakes(&mut cursor, &active, &slots)
                .await
                .unwrap();
            assert_eq!(cursor, requests[9]);
            phoenix_time::timer::timeout(
                std::time::Duration::from_secs(120),
                lock_gate.entered.notified(),
            )
            .await
            .expect("later opening did not dispatch");
            assert_eq!(lock_gate.calls.load(Ordering::SeqCst), 1);
            for (request, id) in requests[..9].iter().zip(&published[..9]) {
                let counts: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM steering_messages WHERE conversation_id=?1 AND message_id=?2), (SELECT count(*) FROM messages WHERE conversation_id=?1 AND message_id=?2)")
                    .bind(id).bind(request).fetch_one(db.pool()).await.unwrap();
                assert_eq!(counts, (1, 0));
            }
            lock_gate.release.add_permits(1);
            phoenix_time::timer::timeout(std::time::Duration::from_secs(120), async {
                loop {
                    let messages = db.get_messages(&published[9]).await.unwrap();
                    if messages.iter().any(|m| {
                        m.message_type == phoenix_core::domain::db_schema::MessageType::Agent
                    }) {
                        break;
                    }
                    // test-timing-allow: poll asynchronously persisted messages under a liveness bound.
                    phoenix_time::timer::sleep(std::time::Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("later opening did not complete");
            state
                .runtime
                .reconcile_managed_opening_wakes(&mut cursor, &active, &slots)
                .await
                .unwrap();
            assert!(cursor.is_empty());
            drop(guards);
            lock_gate.release.add_permits(9);
            phoenix_time::timer::timeout(std::time::Duration::from_secs(120), async {
                loop {
                    state
                        .runtime
                        .reconcile_managed_opening_wakes(&mut cursor, &active, &slots)
                        .await
                        .unwrap();
                    let mut completed = 0;
                    for id in &published[..9] {
                        let messages = db.get_messages(id).await.unwrap();
                        if messages.iter().any(|m| {
                            m.message_type == phoenix_core::domain::db_schema::MessageType::Agent
                        }) {
                            completed += 1;
                        }
                    }
                    if completed == 9 {
                        break;
                    }
                    // test-timing-allow: poll asynchronously persisted messages under a liveness bound.
                    phoenix_time::timer::sleep(std::time::Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("locked openings were not revisited");
            assert_eq!(lock_gate.calls.load(Ordering::SeqCst), 10);
            std::fs::write(root.join("request"), "locks").unwrap();
            std::fs::write(root.join("recovered"), "locks").unwrap();
            state
                .runtime
                .signal_fatal_local_authority("lock starvation test complete");
            return;
        }
        let input = crate::api::types::CreateProductConversationRequest {
            request_id: request.clone(),
            cwd: project.clone(),
            model: None,
            effort: None,
            objective: "Inspect the restart Project member".into(),
            llm_language: None,
            images: Vec::new(),
            access_plan: None,
            workspace:
                phoenix_core::domain::product_creation::ProductCreationWorkspace::ManagedWorktree,
        };
        crate::conversation_actions::accept_managed_project_member(
            &state.runtime,
            &project,
            &input,
            &roots
                .iter()
                .map(|root| {
                    (
                        match root.kind {
                            ProjectRootKind::GitCheckout => "git_checkout",
                            ProjectRootKind::Directory => "directory",
                        }
                        .to_string(),
                        root.location.clone(),
                    )
                })
                .collect::<Vec<_>>(),
            Some(&capture),
        )
        .await
        .unwrap();
        crate::runtime::creation_worker::drain_pending_jobs(&state.runtime)
            .await
            .unwrap();
        phoenix_db::list_write::query("UPDATE product_creation_jobs SET delivery_retry_at_unix_micros = NULL WHERE request_id = ?1 AND status = 'delivery_pending'")
            .bind(&request).execute(db.pool()).await.unwrap();
        let claim = db
            .claim_next_product_creation_delivery(
                "restart-stage",
                "restart-token",
                phoenix_time::utc_now(),
                chrono::Duration::minutes(10),
            )
            .await
            .unwrap()
            .unwrap();
        crate::runtime::creation_worker::publish_managed_without_wake_for_test(
            &state.runtime,
            &claim,
        )
        .await
        .unwrap();
        let job = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "published");
        let id = job.published_conversation_id.unwrap();
        let counts: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM steering_messages WHERE conversation_id=?1 AND message_id=?2), (SELECT count(*) FROM messages WHERE conversation_id=?1 AND message_id=?2)").bind(&id).bind(&request).fetch_one(db.pool()).await.unwrap();
        assert_eq!(counts, (1, 0));
        let guard = state.runtime.lock_message_acceptance(&id).await;
        let active = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
        for _ in 0..9 {
            let mut cursor = String::new();
            state
                .runtime
                .reconcile_managed_opening_wakes(&mut cursor, &active, &slots)
                .await
                .unwrap();
            assert_eq!(cursor, request);
            assert_eq!(slots.available_permits(), 8);
            assert!(active.lock().unwrap().is_empty());
        }
        drop(guard);
        std::fs::write(root.join("request"), &request).unwrap();
        std::process::exit(0);
    }
    let request = std::fs::read_to_string(root.join("request")).unwrap();
    let db =
        phoenix_db::Database::open_migrated_for_test(root.join("restart.db").to_str().unwrap())
            .await
            .unwrap()
            .with_qualification_composition_parent(&parent)
            .unwrap();
    let mut startup = phoenix_core::startup_phases::StartupTimeline::begin("managed_restart_test");
    db.reset_all_to_idle_observed(&startup.observer())
        .await
        .unwrap();
    let gate = std::sync::Arc::new(QualificationGate::default());
    let provider = std::sync::Arc::new(ProjectQualificationLlm {
        allow_any_objective: true,
        gate: Some(gate.clone()),
    });
    let state = crate::api::AppState::new(
        db.clone(),
        std::sync::Arc::new(phoenix_llm::ModelRegistry::for_test_with_sonnet(provider)),
        crate::platform::PlatformCapability::None {
            details: "test".into(),
        },
        std::sync::Arc::new(phoenix_mcp::McpClientManager::new()),
        None,
        None,
        std::sync::Arc::new(crate::api::deployment::DeploymentConfig::for_tests()),
        std::sync::Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(&root)),
        phoenix_core::domain::instance_identity::PeerTlsTrust::PlatformRoots,
        crate::coordinator_extensions::ExtensionRuntime::new(
            crate::coordinator_extensions::ExtensionSnapshot::empty(),
        ),
        &mut startup,
    )
    .await
    .unwrap();
    if mode.as_deref() == Some("recover-interrupted") {
        let job = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap();
        let id = job.published_conversation_id.unwrap();
        let execution = db
            .product_creation_initial_execution(&request)
            .await
            .unwrap();
        assert!(
            matches!(
                execution,
                phoenix_db::ProductCreationInitialExecution::Failed { .. }
            ),
            "{execution:?}"
        );
        assert!(state
            .runtime
            .private_project_test_handle(&id)
            .await
            .is_none());
        state
            .runtime
            .reconcile_managed_opening_wake(&id, &request)
            .await
            .unwrap();
        assert_eq!(gate.calls.load(Ordering::SeqCst), 0);
        let blocked_state = phoenix_core::domain::db_schema::ConvState::Error {
            message: "nonresumable test error".into(),
            error_kind: phoenix_core::domain::db_schema::ErrorKind::ContentFilter,
            resets_at: None,
        };
        db.update_conversation_state(&id, &blocked_state)
            .await
            .unwrap();
        let blocked = crate::send_chat_service::SendChatApplicationService::new(
            db.clone(),
            state.runtime.clone(),
        )
        .send(crate::send_chat_service::SendChatRequest {
            conversation_id: id.clone(),
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: "Blocked nonresumable message".into(),
            message_id: "managed-nonresumable".into(),
            images: vec![],
            files: vec![],
            user_agent: None,
            expansion_policy: crate::send_chat_service::MessageExpansionPolicy::LiteralText,
        })
        .await;
        assert!(
            matches!(
                blocked,
                Err(crate::send_chat_service::SendChatServiceError::Internal(ref message))
                    if message == "private Project runtime requires unsupported startup recovery"
            ),
            "unexpected nonresumable result: {blocked:?}"
        );
        assert_eq!(gate.calls.load(Ordering::SeqCst), 0);
        assert!(!db
            .get_messages(&id)
            .await
            .unwrap()
            .iter()
            .any(|message| message.message_id == "managed-nonresumable"));
        let accepted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM durable_turns WHERE conversation_id = ?1 AND client_turn_key = ?2")
            .bind(&id).bind("managed-nonresumable").fetch_one(db.pool()).await.unwrap();
        let queued: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM steering_messages WHERE conversation_id = ?1 AND message_id = ?2",
        )
        .bind(&id)
        .bind("managed-nonresumable")
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!((accepted, queued), (0, 0));
        let resumable_state = phoenix_core::domain::db_schema::ConvState::Error {
            message: "settled resumable test error".into(),
            error_kind: phoenix_core::domain::db_schema::ErrorKind::Network,
            resets_at: None,
        };
        db.update_conversation_state(&id, &resumable_state)
            .await
            .unwrap();
        let outcome = crate::send_chat_service::SendChatApplicationService::new(
            db.clone(),
            state.runtime.clone(),
        )
        .send(crate::send_chat_service::SendChatRequest {
            conversation_id: id.clone(),
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: "Fresh message after interruption".into(),
            message_id: "managed-after-interruption".into(),
            images: vec![],
            files: vec![],
            user_agent: None,
            expansion_policy: crate::send_chat_service::MessageExpansionPolicy::LiteralText,
        })
        .await
        .unwrap();
        assert!(matches!(
            outcome,
            crate::send_chat_service::SendChatOutcome::Delivered
        ));
        phoenix_time::timer::timeout(std::time::Duration::from_secs(120), gate.entered.notified())
            .await
            .expect("fresh managed follow-up entered provider");
        assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
        std::fs::write(
            root.join("recovered"),
            "interrupted settled and fresh follow-up delivered",
        )
        .unwrap();
        state
            .runtime
            .signal_fatal_local_authority("restart interruption test complete");
        return;
    }
    phoenix_time::timer::timeout(std::time::Duration::from_secs(120), gate.entered.notified())
        .await
        .expect("restart did not dispatch opening");
    if mode.as_deref() == Some("interrupt") {
        assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
        let id = db
            .get_product_creation_job(&request)
            .await
            .unwrap()
            .unwrap()
            .published_conversation_id
            .unwrap();
        let outcome = crate::send_chat_service::SendChatApplicationService::new(
            db.clone(),
            state.runtime.clone(),
        )
        .send(crate::send_chat_service::SendChatRequest {
            conversation_id: id.clone(),
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: "Fresh message while the opening obligation is outstanding".into(),
            message_id: "managed-during-opening".into(),
            images: vec![],
            files: vec![],
            user_agent: None,
            expansion_policy: crate::send_chat_service::MessageExpansionPolicy::LiteralText,
        })
        .await;
        assert!(matches!(
            outcome,
            Err(_) | Ok(crate::send_chat_service::SendChatOutcome::Rejected { .. })
        ));
        assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
        assert!(!db
            .get_messages(&id)
            .await
            .unwrap()
            .iter()
            .any(|message| message.message_id == "managed-during-opening"));
        let accepted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM durable_turns WHERE conversation_id = ?1 AND client_turn_key = ?2")
            .bind(&id).bind("managed-during-opening").fetch_one(db.pool()).await.unwrap();
        let queued: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM steering_messages WHERE conversation_id = ?1 AND message_id = ?2",
        )
        .bind(&id)
        .bind("managed-during-opening")
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!((accepted, queued), (0, 0));
        std::process::exit(0);
    }
    let job = db
        .get_product_creation_job(&request)
        .await
        .unwrap()
        .unwrap();
    let id = job.published_conversation_id.unwrap();
    if mode.as_deref() == Some("stop") {
        let occurrence = |value: &str| {
            super::parse_stop_occurrence(
                serde_json::json!({"expected_occurrence": value})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap()
        };
        let observed = state
            .runtime
            .live_conversation_state(&id)
            .await
            .unwrap()
            .stop
            .unwrap()
            .wire_value();
        assert!(matches!(
            super::cancel_conversation_inner(
                state.clone(),
                id.clone(),
                None,
                Some(occurrence(&observed)),
            )
            .await,
            Err(super::AppError::Forbidden(_))
        ));
        let shared = root.join("shared");
        let displaced_shared = root.join("shared-displaced");
        assert!(!db
            .is_settled_product_creation_opening_tail(&id, &request)
            .await
            .unwrap());
        std::fs::rename(&shared, &displaced_shared).unwrap();
        let stopped = super::cancel_conversation_inner(
            state.clone(),
            id.clone(),
            Some(crate::api::auth::OwnerIngress::CredentialVerified),
            Some(occurrence(&observed)),
        )
        .await
        .unwrap();
        assert!(!stopped.0.no_op);
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(120),
            gate.provider_dropped.notified(),
        )
        .await
        .expect("opening provider cancelled");
        std::fs::rename(&displaced_shared, &shared).unwrap();
        let handle = state
            .runtime
            .private_project_test_handle(&id)
            .await
            .unwrap();
        let mut phases = handle.state_rx.clone();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(120), async {
            while phases.borrow().phase != crate::state_machine::ConvState::Idle {
                phases.changed().await.unwrap();
            }
        })
        .await
        .expect("opening cancellation settled");
        assert!(db.has_committed_steering_turn(&id).await.unwrap());
        assert!(db
            .is_settled_product_creation_opening_tail(&id, &request)
            .await
            .unwrap());
        assert!(!db
            .is_settled_product_creation_opening_tail(&id, "different-request")
            .await
            .unwrap());
        let outcome = crate::send_chat_service::SendChatApplicationService::new(
            db.clone(),
            state.runtime.clone(),
        )
        .send(crate::send_chat_service::SendChatRequest {
            conversation_id: id.clone(),
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: "Follow-up after stopping opening".into(),
            message_id: "managed-stop-followup".into(),
            images: vec![],
            files: vec![],
            user_agent: None,
            expansion_policy: crate::send_chat_service::MessageExpansionPolicy::LiteralText,
        })
        .await
        .unwrap();
        assert!(matches!(
            outcome,
            crate::send_chat_service::SendChatOutcome::Delivered
        ));
        phoenix_time::timer::timeout(std::time::Duration::from_secs(120), gate.entered.notified())
            .await
            .expect("follow-up provider entered");
        assert!(!db
            .is_settled_product_creation_opening_tail(&id, &request)
            .await
            .unwrap());
        let successor = state
            .runtime
            .live_conversation_state(&id)
            .await
            .unwrap()
            .stop
            .unwrap()
            .wire_value();
        assert_ne!(observed, successor);
        let outdated_cancel = super::cancel_conversation_inner(
            state.clone(),
            id.clone(),
            Some(crate::api::auth::OwnerIngress::CredentialVerified),
            Some(occurrence(&observed)),
        )
        .await
        .unwrap();
        assert!(
            outdated_cancel.0.no_op,
            "stale Stop must not cancel the successor"
        );
        assert!(
            phoenix_time::timer::timeout(
                std::time::Duration::ZERO,
                gate.provider_dropped.notified(),
            )
            .await
            .is_err(),
            "stale Stop dropped the successor provider"
        );
        let stopped = super::cancel_conversation_inner(
            state.clone(),
            id.clone(),
            Some(crate::api::auth::OwnerIngress::CredentialVerified),
            Some(occurrence(&successor)),
        )
        .await
        .unwrap();
        assert!(!stopped.0.no_op);
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(120),
            gate.provider_dropped.notified(),
        )
        .await
        .expect("follow-up provider cancelled");
        std::fs::write(root.join("recovered"), "owner stop verified").unwrap();
        state
            .runtime
            .signal_fatal_local_authority("owner stop test complete");
        return;
    }
    let handle = state
        .runtime
        .private_project_test_handle(&id)
        .await
        .expect("managed runtime");
    let mut phases = handle.state_rx.clone();
    let (first, second) = tokio::join!(
        state.runtime.reconcile_managed_opening_wake(&id, &request),
        state.runtime.reconcile_managed_opening_wake(&id, &request),
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    gate.release.add_permits(1);
    let messages = phoenix_time::timer::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let phase = phases.borrow_and_update().phase.clone();
            let messages = db.get_messages(&id).await.unwrap();
            if phase == crate::state_machine::ConvState::Idle
                && messages
                    .iter()
                    .any(|m| m.message_type == phoenix_core::domain::db_schema::MessageType::Agent)
            {
                break messages;
            }
            phases.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.message_id == request
                && m.message_type == phoenix_core::domain::db_schema::MessageType::User)
            .count(),
        1
    );
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.message_type == phoenix_core::domain::db_schema::MessageType::Agent)
            .count(),
        1
    );
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    assert!(serde_json::to_string(&messages)
        .unwrap()
        .contains("I've analyzed the situation and here's what I found."));
    let acceptance_guard = state.runtime.lock_message_acceptance(&id).await;
    let counts_before: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM messages WHERE conversation_id=?1),
                (SELECT COUNT(*) FROM steering_messages WHERE conversation_id=?1),
                (SELECT COUNT(*) FROM steering_acceptance_receipts WHERE conversation_id=?1),
                (SELECT COUNT(*) FROM durable_turns WHERE conversation_id=?1),
                (SELECT COUNT(*) FROM workflow_attempts a JOIN durable_turns t ON t.workflow_id=a.workflow_id WHERE t.conversation_id=?1),
                (SELECT delivery_attempt_count FROM product_creation_jobs WHERE request_id=?2)",
    ).bind(&id).bind(&request).fetch_one(db.pool()).await.unwrap();
    state
        .runtime
        .reconcile_managed_opening_wake_under_test_lock(&id, &request, &acceptance_guard)
        .await
        .unwrap();
    let counts_after: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM messages WHERE conversation_id=?1),
                (SELECT COUNT(*) FROM steering_messages WHERE conversation_id=?1),
                (SELECT COUNT(*) FROM steering_acceptance_receipts WHERE conversation_id=?1),
                (SELECT COUNT(*) FROM durable_turns WHERE conversation_id=?1),
                (SELECT COUNT(*) FROM workflow_attempts a JOIN durable_turns t ON t.workflow_id=a.workflow_id WHERE t.conversation_id=?1),
                (SELECT delivery_attempt_count FROM product_creation_jobs WHERE request_id=?2)",
    ).bind(&id).bind(&request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(
        counts_before, counts_after,
        "redundant wake changed persisted counts"
    );
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    std::fs::write(root.join("recovered"), "ok").unwrap();
    state
        .runtime
        .signal_fatal_local_authority("restart test complete");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn assert_supplied_database_guards(
    db: &phoenix_db::Database,
    request: &str,
    two: bool,
    destination: &std::path::Path,
) {
    let binding: (i64, Option<String>) = sqlx::query_as("SELECT count(*), max(destination) FROM valid_project_workspace_bindings WHERE request_id=?1")
        .bind(request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(binding, (1, Some(destination.to_str().unwrap().to_owned())));
    let root_error = sqlx::query("UPDATE product_creation_project_roots SET location='/substituted' WHERE request_id=?1 AND ordinal=0")
        .bind(request).execute(db.pool()).await.unwrap_err().to_string();
    assert!(
        root_error.contains("preserve supplied roots"),
        "{root_error}"
    );
    if two {
        let link_error = sqlx::query("UPDATE project_supplied_links SET link_identity='substituted' WHERE request_id=?1 AND ordinal=0")
            .bind(request).execute(db.pool()).await.unwrap_err().to_string();
        assert!(
            link_error.contains("preserve supplied links"),
            "{link_error}"
        );
    }
    let owner_error = sqlx::query("INSERT INTO project_unowned_preparations(request_id,destination,parent_identity,generation,worker_id,claim_token) VALUES (?1,'/incompatible-owner','x',1,'other','other')")
        .bind(request).execute(db.pool()).await.unwrap_err().to_string();
    assert!(
        owner_error.contains("conflicting supplied preparation"),
        "{owner_error}"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assert_supplied_composition(
    destination: &std::path::Path,
    first: &std::path::Path,
    second: &std::path::Path,
    shared: &std::path::Path,
) {
    for (name, source) in [
        ("0-direct", first),
        ("1-direct", second),
        ("2-shared", shared),
    ] {
        assert_eq!(
            std::fs::canonicalize(destination.join(name)).unwrap(),
            std::fs::canonicalize(source).unwrap()
        );
    }
    assert_eq!(
        std::fs::read_to_string(destination.join("0-direct/original")).unwrap(),
        "first sentinel"
    );
    assert_eq!(
        std::fs::read_to_string(destination.join("1-direct/original")).unwrap(),
        "second sentinel"
    );
    assert_eq!(
        std::fs::read_to_string(destination.join("2-shared/live")).unwrap(),
        "live shared content"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(clippy::too_many_lines)]
async fn supplied_project_browser_journey(two: bool) {
    use std::os::unix::fs::DirBuilderExt;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
    let temp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let first = root.join("first");
    let second = root.join("second");
    let shared = root.join("shared");
    let parent = if cfg!(target_os = "macos") {
        root.join("Developer/Phoenix")
    } else {
        root.join("compositions")
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&parent)
        .unwrap();
    std::fs::create_dir(&shared).unwrap();
    for (path, dirty) in [
        (
            &first,
            if two {
                "first sentinel"
            } else {
                "original content"
            },
        ),
        (&second, "second sentinel"),
    ] {
        std::fs::create_dir(path).unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["add", "original"],
            vec![
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-q",
                "-m",
                "initial",
            ],
        ] {
            if args[0] == "add" {
                std::fs::write(path.join("original"), "committed baseline").unwrap();
            }
            assert!(phoenix_core::git::test_command(&[])
                .args(args)
                .current_dir(path)
                .status()
                .unwrap()
                .success());
        }
        std::fs::write(path.join("original"), dirty).unwrap();
        std::fs::write(path.join("existing-untracked"), "existing untracked data").unwrap();
    }
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let db_path = root.join("supplied.db");
    let db = phoenix_db::Database::open_migrated_for_test(db_path.to_str().unwrap())
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let db = db.with_qualification_composition_parent(&parent).unwrap();
    #[cfg(target_os = "macos")]
    let db = db.with_disposable_mac_managed_project_home(&root).unwrap();
    let provider = std::sync::Arc::new(ManagedJourneyLlm {
        expected_read: if two {
            "second sentinel"
        } else {
            "original content"
        },
        checkout: (!two).then(|| "first".to_owned()),
        supplied: true,
        ..Default::default()
    });
    let mut state =
        super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(db.clone(), provider);
    state.runtime_env = std::sync::Arc::new(private_explorer_runtime(&root));
    crate::api::federation::gate::enable_test_federation(&mut state);
    state.runtime.start_creation_worker().await.unwrap();
    state.runtime.start_direct_turn_worker().await.unwrap();
    let app = project_fixture_router(&state, workspace, EditTasks::default(), parent.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let mut command = tokio::process::Command::new("node");
    command
        .arg(workspace.join("ui/scripts/supplied-project-journey.mjs"))
        .current_dir(workspace.join("ui"))
        .env("PHOENIX_PROJECT_BASE_URL", format!("http://{address}"))
        .env(
            "PHOENIX_PROJECT_PASSWORD",
            crate::api::federation::gate::TEST_OWNER_PASSWORD,
        )
        .env("PHOENIX_PROJECT_GIT_ROOT", &first)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .kill_on_drop(true);
    if two {
        command
            .env("PHOENIX_PROJECT_GIT_ROOT_TWO", &second)
            .env("PHOENIX_PROJECT_SHARED_ROOT", &shared);
    }
    let mut child = command.spawn().unwrap();
    let mut output = tokio::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let marker: serde_json::Value =
        serde_json::from_str(&line).expect("supplied first response marker");
    assert_eq!(marker["phase"], "supplied-first-response");
    println!("{marker}");
    let request = marker["requestId"].as_str().unwrap();
    let job = db.get_product_creation_job(request).await.unwrap().unwrap();
    let (members, policy, managed_reservations): (i64, String, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM managed_project_members WHERE request_id=?1), (SELECT git_policy FROM product_creation_projects WHERE request_id=?1), (SELECT count(*) FROM product_creation_resource_reservations WHERE request_id=?1)")
        .bind(request).fetch_one(db.pool()).await.unwrap();
    assert_eq!(
        (members, policy.as_str(), managed_reservations),
        (1, "direct", 0)
    );
    let runtime_id = job.published_conversation_id.unwrap();
    let destination = db
        .verify_published_direct_project_workspace(request)
        .await
        .unwrap();
    assert_supplied_database_guards(&db, request, two, std::path::Path::new(&destination)).await;
    if two {
        assert_supplied_composition(std::path::Path::new(&destination), &first, &second, &shared);
    }
    let handle = state
        .runtime
        .private_project_test_handle(&runtime_id)
        .await
        .unwrap();
    let mut phases = handle.state_rx.clone();
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), async {
        loop {
            if phases.borrow_and_update().phase == crate::state_machine::ConvState::Idle {
                break;
            }
            phases.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let displaced = first.with_extension("displaced");
    std::fs::rename(&first, &displaced).unwrap();
    std::fs::create_dir(&first).unwrap();
    assert!(
        db.verify_published_direct_project_workspace(request)
            .await
            .is_err(),
        "replaced original must not rebind"
    );
    std::fs::remove_dir(&first).unwrap();
    std::fs::rename(&displaced, &first).unwrap();
    assert_eq!(
        db.verify_published_direct_project_workspace(request)
            .await
            .unwrap(),
        destination
    );
    state
        .runtime
        .evict_runtime(
            &runtime_id,
            crate::runtime::EvictionReason::SteeringReconciliation,
        )
        .await;
    phoenix_time::timer::timeout(std::time::Duration::from_secs(60), handle.event_tx.closed())
        .await
        .unwrap();
    drop(handle);
    state.runtime.external_effect_shutdown().cancel();
    state
        .runtime
        .signal_fatal_local_authority("supplied_journey_cold_reopen");
    server.abort();
    let _ = server.await;
    drop(state);
    db.pool().close().await;
    drop(db);
    let db = phoenix_db::Database::open_migrated_for_test(db_path.to_str().unwrap())
        .await
        .unwrap();
    #[cfg(target_os = "linux")]
    let db = db.with_qualification_composition_parent(&parent).unwrap();
    #[cfg(target_os = "macos")]
    let db = db.with_disposable_mac_managed_project_home(&root).unwrap();
    assert_eq!(
        db.verify_published_direct_project_workspace(request)
            .await
            .unwrap(),
        destination
    );
    assert_supplied_database_guards(&db, request, two, std::path::Path::new(&destination)).await;
    if two {
        assert_supplied_composition(std::path::Path::new(&destination), &first, &second, &shared);
    }
    let provider = std::sync::Arc::new(ManagedJourneyLlm {
        expected_read: if two {
            "second sentinel"
        } else {
            "original content"
        },
        checkout: (!two).then(|| "first".to_owned()),
        supplied: true,
        ..Default::default()
    });
    let mut state =
        super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(db.clone(), provider);
    state.runtime_env = std::sync::Arc::new(private_explorer_runtime(&root));
    crate::api::federation::gate::enable_test_federation(&mut state);
    state.runtime.start_creation_worker().await.unwrap();
    state.runtime.start_direct_turn_worker().await.unwrap();
    let app = project_fixture_router(&state, workspace, EditTasks::default(), parent);
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let handoff = serde_json::json!({"workspaceCwd": destination});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{handoff}\n").as_bytes())
        .await
        .unwrap();
    let mut remaining = String::new();
    phoenix_time::timer::timeout(
        std::time::Duration::from_secs(180),
        output.read_to_string(&mut remaining),
    )
    .await
    .unwrap()
    .unwrap();
    let status = child.wait().await.unwrap();
    assert!(
        status.success(),
        "supplied browser failed: {status}; {remaining}"
    );
    let restarted_browser = remaining
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|marker| marker["phase"] == "supplied-restarted-browser-files")
        .expect("supplied post-restart browser files marker");
    assert_eq!(restarted_browser["shape"], if two { 2 } else { 1 });
    assert_eq!(restarted_browser["liveShared"], two);
    assert!(
        remaining.contains("supplied-restarted-tools"),
        "{remaining}"
    );
    state.runtime.external_effect_shutdown().cancel();
    let recovery_roots = vec![phoenix_db::ProjectBlueprintRoot {
        kind: phoenix_db::ProjectRootKind::GitCheckout,
        location: first.to_string_lossy().into_owned(),
    }];
    db.insert_project_blueprint("recovery-control", "Recovery control", &recovery_roots)
        .await
        .unwrap();
    let blueprint = db
        .get_project_blueprint("recovery-control")
        .await
        .unwrap()
        .unwrap();
    let capture =
        phoenix_db::project_root_observation::validate_project_capture(&blueprint).unwrap();
    let expected = vec![(
        "git_checkout".to_owned(),
        first.to_string_lossy().into_owned(),
    )];
    let intent = phoenix_db::ProductCreationIntent {
        cwd: first.to_string_lossy().into_owned(),
        objective: "preserve this objective".into(),
        origin: phoenix_db::ProductCreationOrigin::UserApi,
        model: None,
        effort: None,
        access_plan: None,
        workspace: phoenix_db::ProductCreationWorkspace::UseThisCheckout,
        llm_language: phoenix_core::llm_language::LlmLanguage::default(),
        images: Vec::new(),
    };
    db.accept_managed_project_member_classified(
        "cancelled-direct-control",
        "recovery-control",
        &expected,
        Some(&capture),
        |_| Ok(intent),
    )
    .await
    .established()
    .unwrap()
    .unwrap();
    assert!(db
        .cancel_product_creation("cancelled-direct-control", phoenix_time::utc_now())
        .await
        .unwrap());
    let recovery_state = super::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db.clone(),
        std::sync::Arc::new(ManagedJourneyLlm::default()),
    );
    let association = super::get_creation_managed_association(
        axum::extract::State(recovery_state),
        axum::extract::Path("cancelled-direct-control".to_owned()),
    )
    .await
    .unwrap();
    assert_eq!(association.0["destination"], "managed");
    assert_eq!(
        db.get_product_creation_job("cancelled-direct-control")
            .await
            .unwrap()
            .unwrap()
            .intent
            .objective,
        "preserve this objective"
    );
    println!("{remaining}");
    let files_url = format!("http://{address}/api/managed-projects/members/{runtime_id}/files");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let roots = || {
        client
            .get(&files_url)
            .bearer_auth(crate::api::federation::gate::TEST_OWNER_PASSWORD)
            .send()
    };
    assert_eq!(roots().await.unwrap().status(), reqwest::StatusCode::OK);
    if two {
        // This database belongs only to the disposable fixture. Do not invoke operational Close.
        let updated = sqlx::query(
            "UPDATE work_scopes SET lifecycle='retired', retired_at=?1, updated_at=?1, retired_reason='browser fixture'
             WHERE id=(SELECT work_scope_id FROM conversations WHERE id=?2) AND lifecycle='active'",
        )
        .bind(phoenix_time::utc_now().to_rfc3339())
        .bind(&runtime_id)
        .execute(db.pool())
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1);
    } else {
        state
            .runtime
            .signal_fatal_local_authority("project_browser_fixture");
        assert!(state.runtime.local_authority_is_closed());
    }
    assert_eq!(
        roots().await.unwrap().status(),
        reqwest::StatusCode::NOT_FOUND
    );
    state.runtime.external_effect_shutdown().cancel();
    server.abort();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "project_paused_settlement_browser.rs"]
mod project_paused_settlement_browser;

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod checkout_inspection {
    use super::{ProjectBlueprintRoot, ProjectQualificationLlm, ProjectRootKind};
    use crate::send_chat_service::{
        MessageExpansionPolicy, SendChatApplicationService, SendChatOutcome, SendChatRequest,
    };
    use phoenix_core::domain::db_schema::{InputOrigin, MessageContent};
    use phoenix_core::domain::llm_types::{ContentBlock, MessageRole, Usage};
    use phoenix_core::domain::product_creation::ProductCreationWorkspace;
    use phoenix_db::Database;
    use serde_json::{json, Value};
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, MetadataExt},
        path::{Path, PathBuf},
        sync::Arc,
        time::Duration,
    };

    const FIRST: &str = "pub const CHECKOUT: &str = \"first\";\n";
    const SECOND: &str = "pub const CHECKOUT: &str = \"second\";\n\n";
    const OBJECTIVE: &str = "Open the captured checkouts for inspection.";
    const OPENED: &str = "I've analyzed the situation and here's what I found.";
    const INSPECT: &str = "List and read the explicitly selected Project checkouts: ";
    const COMPLETE: &str = "Inspection finished; unsafe targets were refused.";
    const LEGACY_COMPLETE: &str = "Legacy read finished; checkout inspection was unavailable.";
    const OUTSIDE: &str = "content outside the captured checkouts";
    const MANAGED_FIRST: &str = "pub const CHECKOUT: &str = \"managed first\";\n";

    #[derive(Clone, Copy)]
    enum Shape {
        Single,
        Multi,
    }

    impl Shape {
        fn label(self) -> &'static str {
            match self {
                Self::Single => "single",
                Self::Multi => "multi",
            }
        }

        fn names(self) -> &'static [&'static str] {
            match self {
                Self::Single => &["first"],
                Self::Multi => &["first", "second"],
            }
        }
    }

    enum Expected {
        Children(&'static [&'static str]),
        Text(&'static str),
        Refused,
    }

    struct InspectionLlm {
        shape: Shape,
        workspace: ProductCreationWorkspace,
        available: bool,
    }

    impl InspectionLlm {
        fn steps(&self) -> Vec<(&'static str, Value, Expected)> {
            let list = |checkout: &str, directory: &str| {
                (
                    "managed_list",
                    json!({"checkout": checkout, "directory": directory}),
                )
            };
            let read = |checkout: &str, name: &str| {
                ("managed_read", json!({"checkout": checkout, "name": name}))
            };
            let step = |(name, input), expected| (name, input, expected);
            let mut steps = Vec::new();
            if self.available {
                if matches!(self.shape, Shape::Multi) {
                    steps.extend([
                        step(
                            list("second", ""),
                            Expected::Children(&["second-root", "src"]),
                        ),
                        step(list("second", "src"), Expected::Children(&["lib.rs"])),
                        step(read("second", "src/lib.rs"), Expected::Text(SECOND)),
                        step(read("second", "second-root"), Expected::Text("second-root")),
                        step(list("second", "../first"), Expected::Refused),
                    ]);
                }
                let first = match self.workspace {
                    ProductCreationWorkspace::ManagedWorktree => MANAGED_FIRST,
                    ProductCreationWorkspace::UseThisCheckout => FIRST,
                };
                steps.extend([
                    step(
                        list("first", ""),
                        Expected::Children(&["first-root", "src"]),
                    ),
                    step(list("first", "src"), Expected::Children(&["lib.rs"])),
                    step(read("first", "src/lib.rs"), Expected::Text(first)),
                ]);
            } else {
                steps.extend([
                    step(list("first", ""), Expected::Refused),
                    step(read("first", "src/lib.rs"), Expected::Refused),
                ]);
            }
            steps.extend([
                step(read("first", "first-root"), Expected::Text("first-root")),
                step(read("unknown", "first-root"), Expected::Refused),
                ("managed_list", json!({"directory": ""}), Expected::Refused),
                step(list("unknown", ""), Expected::Refused),
                step(list("shared", ""), Expected::Refused),
                step(read("first", ".git/config"), Expected::Refused),
                step(list("first", "../"), Expected::Refused),
                step(read("first", "src/escape"), Expected::Refused),
                step(read("first", "src/.private"), Expected::Refused),
            ]);
            steps
        }
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for InspectionLlm {
        #[allow(clippy::too_many_lines)]
        async fn complete(
            &self,
            request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            let start = request
                .messages
                .iter()
                .rposition(|message| {
                    message.role == MessageRole::User
                        && message
                            .content
                            .iter()
                            .any(|block| matches!(block, ContentBlock::Text { .. }))
                })
                .expect("user turn");
            let turn = &request.messages[start..];
            let objective = turn[0]
                .content
                .iter()
                .find_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .unwrap();
            let Some(phase) = objective.strip_prefix(INSPECT) else {
                assert_eq!(objective, OBJECTIVE);
                assert!(request.tool_availability.declarations().is_empty());
                return phoenix_llm::LlmService::complete(
                    &ProjectQualificationLlm {
                        allow_any_objective: true,
                        gate: None,
                    },
                    request,
                )
                .await;
            };
            let expected_names =
                format!("Available checkout names: {}.", json!(self.shape.names()));
            for (name, path) in [("managed_list", "directory"), ("managed_read", "name")] {
                let tool = request
                    .tool_availability
                    .declarations()
                    .iter()
                    .find(|tool| tool.name == name);
                if !self.available && name == "managed_list" {
                    assert!(tool.is_none(), "unsupported listing was advertised");
                    continue;
                }
                let tool = tool.unwrap_or_else(|| panic!("missing {name}"));
                assert!(
                    tool.description.contains(&expected_names),
                    "{}",
                    tool.description
                );
                if !self.available {
                    assert!(tool.description.contains("root-level"));
                }
                assert_eq!(tool.input_schema["required"], json!(["checkout", path]));
            }
            let steps = self.steps();
            let use_id = |index| format!("inspect-{phase}-{index}");
            let mut completed = 0;
            for block in turn.iter().flat_map(|message| &message.content) {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    is_error,
                    content,
                    ..
                } = block
                {
                    let (name, input, expected) = &steps[completed];
                    assert_eq!(tool_use_id, &use_id(completed));
                    match expected {
                        Expected::Children(expected) => {
                            assert!(!*is_error, "{name} {input}: {content}");
                            let entries: Vec<Value> = serde_json::from_str(content).unwrap();
                            let mut names: Vec<_> = entries
                                .iter()
                                .map(|entry| entry["name"].as_str().unwrap())
                                .collect();
                            names.sort_unstable();
                            assert_eq!(names.as_slice(), *expected, "{name} {input}");
                        }
                        Expected::Text(expected) => {
                            assert!(!*is_error, "{name} {input}: {content}");
                            assert_eq!(content, *expected, "{name} {input}");
                        }
                        Expected::Refused => {
                            assert!(*is_error, "{name} {input} succeeded: {content}");
                            assert!(!content.contains(OUTSIDE), "refusal leaked outside content");
                        }
                    }
                    completed += 1;
                }
            }
            let (block, end_turn) = if let Some((name, input, _)) = steps.get(completed) {
                (
                    ContentBlock::ToolUse {
                        id: use_id(completed),
                        name: (*name).into(),
                        input: input.clone(),
                    },
                    false,
                )
            } else {
                (
                    ContentBlock::Text {
                        text: if self.available {
                            COMPLETE
                        } else {
                            LEGACY_COMPLETE
                        }
                        .into(),
                    },
                    true,
                )
            };
            Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![block],
                end_turn,
                Usage::default(),
            ))
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5-5"
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct PublishedLayout {
        checkouts: Vec<PathBuf>,
        custody: PathBuf,
    }

    async fn published_layout(
        db: &Database,
        request: &str,
        workspace: ProductCreationWorkspace,
        sources: &[PathBuf],
        legacy_wrapper: bool,
    ) -> PublishedLayout {
        let parent = db.project_custody_parent().unwrap();
        match workspace {
            ProductCreationWorkspace::ManagedWorktree => {
                let destination = PathBuf::from(
                    db.verify_published_managed_project_workspace(request)
                        .await
                        .unwrap(),
                );
                assert_eq!(destination.parent(), Some(parent));
                let plan = db.managed_project_plan(request).await.unwrap();
                let checkouts: Vec<_> = plan
                    .roots()
                    .iter()
                    .filter_map(|entry| {
                        let phoenix_db::ManagedProjectRoot::Checkout { .. } = entry else {
                            return None;
                        };
                        Some(if sources.len() == 1 && !legacy_wrapper {
                            assert!(!destination.join(entry.exposure()).exists());
                            destination.clone()
                        } else {
                            destination.join(entry.exposure())
                        })
                    })
                    .collect();
                assert_eq!(checkouts.len(), sources.len());
                let browser = db.published_project_browser_roots(request).await.unwrap();
                for ((checkout, source), exposed) in checkouts
                    .iter()
                    .zip(sources)
                    .zip(browser.iter().filter(|root| root.git_checkout))
                {
                    assert_eq!(&exposed.path, checkout);
                    assert!(checkout.is_dir());
                    assert_ne!(checkout.canonicalize().unwrap(), *source);
                }
                let custody = if sources.len() == 1 && !legacy_wrapper {
                    let (path, identity) = db
                        .parent_first_checkout_custody(request)
                        .await
                        .unwrap()
                        .expect("persisted checkout-root custody");
                    let path = PathBuf::from(path);
                    assert_eq!(path.parent(), destination.parent());
                    assert_ne!(path, destination);
                    let physical = fs::symlink_metadata(&path).unwrap();
                    assert!(physical.is_dir());
                    assert_eq!(identity, format!("{}:{}", physical.dev(), physical.ino()));
                    assert_ne!(
                        identity,
                        browser
                            .iter()
                            .find(|root| root.git_checkout)
                            .unwrap()
                            .identity
                    );
                    path
                } else {
                    assert_eq!(
                        db.parent_first_checkout_custody(request).await.unwrap(),
                        None
                    );
                    destination
                };
                PublishedLayout { checkouts, custody }
            }
            ProductCreationWorkspace::UseThisCheckout => {
                let destination = PathBuf::from(
                    db.verify_published_direct_project_workspace(request)
                        .await
                        .unwrap(),
                );
                let checkouts: Vec<_> = db
                    .supplied_project_tool_roots(request)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|(_, path, _)| PathBuf::from(path))
                    .collect();
                assert_eq!(checkouts.as_slice(), sources);
                let (custody, _) = db.supplied_project_effect_custody(request).await.unwrap();
                let custody = PathBuf::from(custody);
                assert_eq!(custody.parent(), Some(parent));
                if let [single] = sources {
                    assert_eq!(&destination, single);
                    assert_ne!(custody, destination);
                } else {
                    assert_eq!(custody, destination);
                }
                PublishedLayout { checkouts, custody }
            }
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct CheckoutSnapshot {
        head: Vec<u8>,
        index: Vec<u8>,
        status: Vec<u8>,
        inspected_text: Vec<u8>,
    }

    fn checkout_snapshot(path: &Path) -> CheckoutSnapshot {
        let git_dir = git(path, &["rev-parse", "--absolute-git-dir"]);
        let git_dir = Path::new(std::str::from_utf8(&git_dir).unwrap().trim_end());
        CheckoutSnapshot {
            head: git(path, &["rev-parse", "HEAD"]),
            index: fs::read(git_dir.join("index")).unwrap(),
            status: git(path, &["status", "--porcelain"]),
            inspected_text: fs::read(path.join("src/lib.rs")).unwrap(),
        }
    }

    fn custody_entries(path: &Path) -> Vec<std::ffi::OsString> {
        let mut entries: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort_unstable();
        entries
    }

    async fn open_db(root: &Path) -> Database {
        let db = Database::open_migrated_for_test(root.join("inspection.db").to_str().unwrap())
            .await
            .unwrap();
        #[cfg(target_os = "linux")]
        let db = db
            .with_qualification_composition_parent(&root.join("compositions"))
            .unwrap();
        #[cfg(target_os = "macos")]
        let db = db.with_disposable_mac_managed_project_home(root).unwrap();
        db
    }

    fn git(path: &Path, args: &[&str]) -> Vec<u8> {
        let result = phoenix_core::git::test_command(&[])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(args)
            .current_dir(path)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        result.stdout
    }

    async fn wait_for_publication(db: &Database, request: &str) -> String {
        let published = phoenix_time::timer::timeout(Duration::from_secs(120), async {
            loop {
                let job = db.get_product_creation_job(request).await.unwrap().unwrap();
                match job.status.as_str() {
                    "published" => break job.published_conversation_id.unwrap(),
                    "failed" | "delivery_failed" | "cancelled" => {
                        panic!("checkout inspection Project did not publish: {job:?}")
                    }
                    _ => {}
                }
                // test-timing-allow: polling observes durable publication under a deadline.
                phoenix_time::timer::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        let Ok(id) = published else {
            let job = db.get_product_creation_job(request).await.unwrap();
            panic!("checkout inspection Project publication timed out: {job:?}");
        };
        id
    }

    async fn wait_for_reply(
        runtime: &crate::runtime::RuntimeManager,
        db: &Database,
        id: &str,
        reply: &str,
        count: usize,
    ) {
        phoenix_time::timer::timeout(Duration::from_secs(60), async {
            loop {
                let replies = db.get_messages(id).await.unwrap().into_iter().filter(|message| {
                    matches!(&message.content, MessageContent::Agent(blocks)
                        if matches!(blocks.as_slice(), [ContentBlock::Text { text }] if text == reply))
                }).count();
                let active = db.workflow_repository().load_active_runtime_turn(
                    &phoenix_workflow::ConversationAuthority(id.into()),
                ).await.unwrap();
                if replies == count && active.is_none() && runtime.private_project_test_handle(id).await.is_some_and(|handle| {
                    handle.state_rx.borrow().phase == crate::state_machine::ConvState::Idle
                }) {
                    break;
                }
                // test-timing-allow: polling observes durable turn settlement under a deadline.
                phoenix_time::timer::sleep(Duration::from_millis(25)).await;
            }
        }).await.unwrap_or_else(|_| panic!("conversation {id} did not settle reply {count}: {reply}"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn ordinary_turns_inspect_managed_and_supplied_checkouts_after_cold_reopen() {
        run_cases(
            "ordinary_turns_inspect_managed_and_supplied_checkouts_after_cold_reopen",
            Shape::Multi,
        )
        .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn ordinary_turns_inspect_single_managed_and_supplied_checkouts_after_cold_reopen() {
        run_cases(
            "ordinary_turns_inspect_single_managed_and_supplied_checkouts_after_cold_reopen",
            Shape::Single,
        )
        .await;
    }

    async fn run_cases(test_name: &str, shape: Shape) {
        use crate::tools::managed_project_files::inspect;

        let Some(completed) = std::env::var_os("PHOENIX_CHECKOUT_INSPECTION_CHILD") else {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let marker = root.join("completed");
            let prefix = module_path!().split_once("::").unwrap().1;
            let test = format!("{prefix}::{test_name}");
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &test, "--nocapture"])
                .env("PHOENIX_CHECKOUT_INSPECTION_CHILD", &marker)
                .env("PHOENIX_MANAGED_PROJECTS", "1")
                .env("HOME", &root)
                .env_remove("CODEX_HOME")
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("PHOENIX_STATE_DIR")
                .env_remove("PHOENIX_DATA_DIR")
                .env_remove("PHOENIX_DB_PATH")
                .env("PHOENIX_TMP_DIR", root.join("tmp"))
                .env_remove("PHOENIX_LOG_FILE")
                .env_remove("PHOENIX_FATAL_LOG_FILE")
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let status = phoenix_time::timer::timeout(Duration::from_secs(600), child.wait())
                .await
                .expect("checkout inspection subprocess timed out")
                .unwrap();
            assert!(
                status.success(),
                "checkout inspection subprocess failed: {status}"
            );
            let outcome = fs::read_to_string(marker)
                .expect("checkout inspection subprocess did not complete both modes");
            match outcome.as_str() {
                "inspected" => println!(
                    "CHECKOUT_INSPECTION_COMPLETE shape={} modes=managed,supplied phases=warm,cold",
                    shape.label()
                ),
                "legacy-only" => println!(
                    "CHECKOUT_INSPECTION_UNAVAILABLE shape={} legacy=verified",
                    shape.label()
                ),
                _ => panic!("unknown checkout inspection outcome: {outcome}"),
            }
            if std::env::var_os("PHOENIX_REQUIRE_CHECKOUT_INSPECTION").is_some() {
                assert_eq!(outcome, "inspected", "kernel checkout inspection required");
            }
            return;
        };
        assert!(crate::runtime::managed_projects_enabled());
        let available = inspect::available();
        inspect_project(
            shape,
            ProductCreationWorkspace::ManagedWorktree,
            available,
            false,
        )
        .await;
        inspect_project(
            shape,
            ProductCreationWorkspace::UseThisCheckout,
            available,
            false,
        )
        .await;
        if matches!(shape, Shape::Single) {
            inspect_project(
                shape,
                ProductCreationWorkspace::ManagedWorktree,
                available,
                true,
            )
            .await;
            println!("MANAGED_LEGACY_WRAPPER_COMPLETE phases=warm,cold");
        }
        fs::write(
            completed,
            if available {
                "inspected"
            } else {
                "legacy-only"
            },
        )
        .unwrap();
    }

    #[allow(clippy::too_many_lines)]
    async fn inspect_project(
        shape: Shape,
        workspace: ProductCreationWorkspace,
        available: bool,
        legacy_wrapper: bool,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        #[cfg(target_os = "linux")]
        let parent = root.join("compositions");
        #[cfg(target_os = "macos")]
        let parent = root.join("Developer");
        fs::DirBuilder::new().mode(0o700).create(parent).unwrap();
        let outside = root.join("outside");
        fs::write(&outside, OUTSIDE).unwrap();
        let checkouts = [
            (root.join("first"), "first-root", FIRST),
            (root.join("second"), "second-root", SECOND),
        ];
        let checkouts = &checkouts[..shape.names().len()];
        let mut roots = Vec::new();
        let mut snapshots = Vec::new();
        for (path, marker, text) in checkouts {
            fs::create_dir_all(path.join("src")).unwrap();
            git(path, &["init", "-q", "-b", "main"]);
            fs::write(path.join("src/lib.rs"), text).unwrap();
            fs::write(path.join("src/.private"), "private file").unwrap();
            fs::write(path.join(marker), marker).unwrap();
            std::os::unix::fs::symlink(&outside, path.join("src/escape")).unwrap();
            git(path, &["add", "--all"]);
            git(
                path,
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "-qm",
                    "initial",
                ],
            );
            let snapshot = checkout_snapshot(path);
            assert!(snapshot.status.is_empty());
            snapshots.push(snapshot);
            roots.push(ProjectBlueprintRoot {
                kind: ProjectRootKind::GitCheckout,
                location: path.to_str().unwrap().into(),
            });
        }
        let shared = root.join("shared");
        let shared_marker = shared.join("private-to-shared-root");
        if matches!(shape, Shape::Multi) {
            fs::create_dir(&shared).unwrap();
            fs::write(&shared_marker, b"shared").unwrap();
            roots.push(ProjectBlueprintRoot {
                kind: ProjectRootKind::Directory,
                location: shared.to_str().unwrap().into(),
            });
        }
        let project = uuid::Uuid::new_v4().to_string();
        let request = uuid::Uuid::new_v4().to_string();
        let sources: Vec<_> = checkouts.iter().map(|(path, _, _)| path.clone()).collect();
        let mut member = None;
        let mut layout_before = None;
        for (phase, replies) in [("warm", 1), ("cold", 2)] {
            let db = open_db(&root).await;
            let state =
                crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
                    db.clone(),
                    Arc::new(InspectionLlm {
                        shape,
                        workspace,
                        available,
                    }),
                );
            state.runtime.start_direct_turn_worker().await.unwrap();
            if member.is_none() {
                let historical_preparation = legacy_wrapper.then(|| {
                    db.qualification_pause_parent_first(
                        &request,
                        phoenix_db::ParentFirstTestPoint::BeforeDirectoryAdmission,
                    )
                });
                state.runtime.start_creation_worker().await.unwrap();
                db.insert_project_blueprint(&project, "Checkout inspection", &roots)
                    .await
                    .unwrap();
                let blueprint = db.get_project_blueprint(&project).await.unwrap().unwrap();
                let capture =
                    crate::project_root_observation::validate_project_capture(&blueprint).unwrap();
                let input = crate::api::types::CreateProductConversationRequest {
                    request_id: request.clone(),
                    cwd: project.clone(),
                    model: None,
                    effort: None,
                    objective: OBJECTIVE.into(),
                    llm_language: None,
                    images: vec![],
                    access_plan: None,
                    workspace,
                };
                let expected_roots: Vec<_> = roots
                    .iter()
                    .map(|entry| {
                        let kind = match entry.kind {
                            ProjectRootKind::GitCheckout => "git_checkout",
                            ProjectRootKind::Directory => "directory",
                        };
                        (kind.into(), entry.location.clone())
                    })
                    .collect();
                crate::conversation_actions::accept_managed_project_member(
                    &state.runtime,
                    &project,
                    &input,
                    &expected_roots,
                    Some(&capture),
                )
                .await
                .unwrap();
                if let Some((reached, resume)) = historical_preparation {
                    phoenix_time::timer::timeout(Duration::from_secs(60), reached)
                        .await
                        .unwrap()
                        .unwrap();
                    let parent = db.project_custody_parent().unwrap();
                    let product: String = sqlx::query_scalar("SELECT product_conversation_id FROM product_creation_jobs WHERE request_id=?1")
                        .bind(&request).fetch_one(db.pool()).await.unwrap();
                    let destination = parent.join(product);
                    fs::DirBuilder::new()
                        .mode(0o700)
                        .create(&destination)
                        .unwrap();
                    let identity = |path: &Path| {
                        let metadata = fs::symlink_metadata(path).unwrap();
                        assert!(metadata.is_dir());
                        format!("{}:{}", metadata.dev(), metadata.ino())
                    };
                    // Use the pre-layout INSERT shape so SQLite supplies the migrated default.
                    let inserted = sqlx::query("INSERT INTO project_parent_first_preparations(request_id,destination,parent_identity,directory_identity,generation,worker_id,claim_token) SELECT request_id,?2,?3,?4,claim_generation,claim_worker_id,claim_token FROM product_creation_jobs WHERE request_id=?1 AND status='claimed'")
                        .bind(&request).bind(destination.to_str().unwrap()).bind(identity(parent))
                        .bind(identity(&destination)).execute(db.pool()).await.unwrap();
                    assert_eq!(inserted.rows_affected(), 1);
                    resume.send(()).unwrap();
                }
                let id = wait_for_publication(&db, &request).await;
                let job = db
                    .get_product_creation_job(&request)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(job.intent.workspace, workspace);
                wait_for_reply(&state.runtime, &db, &id, OPENED, 1).await;
                member = Some(id);
            }
            let id = member.as_deref().unwrap();
            let layout = published_layout(&db, &request, workspace, &sources, legacy_wrapper).await;
            let observed = || {
                let snapshots: Vec<_> = layout
                    .checkouts
                    .iter()
                    .map(|path| checkout_snapshot(path))
                    .collect();
                let physical = fs::symlink_metadata(&layout.custody).unwrap();
                (
                    snapshots,
                    (physical.dev(), physical.ino()),
                    custody_entries(&layout.custody),
                )
            };
            if phase == "warm" && workspace == ProductCreationWorkspace::ManagedWorktree {
                fs::write(layout.checkouts[0].join("src/lib.rs"), MANAGED_FIRST).unwrap();
            }
            let before = layout_before.get_or_insert_with(|| {
                (layout.checkouts.clone(), layout.custody.clone(), observed())
            });
            assert_eq!(layout.checkouts, before.0);
            assert_eq!(layout.custody, before.1);
            assert_eq!(
                observed(),
                before.2,
                "checkout or custody changed across reopen"
            );
            let service = SendChatApplicationService::new(db.clone(), state.runtime.clone());
            let sent = service
                .send(SendChatRequest {
                    conversation_id: id.into(),
                    origin: InputOrigin::UserApi,
                    text: format!("{INSPECT}{phase}"),
                    message_id: uuid::Uuid::new_v4().to_string(),
                    images: vec![],
                    files: vec![],
                    user_agent: None,
                    expansion_policy: MessageExpansionPolicy::LiteralText,
                })
                .await
                .unwrap();
            assert_eq!(sent, SendChatOutcome::Delivered);
            let reply = if available { COMPLETE } else { LEGACY_COMPLETE };
            wait_for_reply(&state.runtime, &db, id, reply, replies).await;
            assert_eq!(
                observed(),
                before.2,
                "inspection changed checkout or custody"
            );
            let admitted_writes: i64 = sqlx::query_scalar(
                "SELECT (SELECT count(*) FROM managed_direct_turn_file_effects WHERE request_id=?1) \
                    + (SELECT count(*) FROM managed_direct_turn_edits WHERE request_id=?1)",
            )
            .bind(&request)
            .fetch_one(db.pool())
            .await
            .unwrap();
            assert_eq!(admitted_writes, 0);
            drop(service);
            let handle = state.runtime.private_project_test_handle(id).await.unwrap();
            state
                .runtime
                .evict_runtime(id, crate::runtime::EvictionReason::SteeringReconciliation)
                .await;
            phoenix_time::timer::timeout(Duration::from_secs(60), handle.event_tx.closed())
                .await
                .expect("checkout inspection runtime did not stop");
            drop(handle);
            state.runtime.external_effect_shutdown().cancel();
            state
                .runtime
                .signal_fatal_local_authority("checkout_inspection_cold_reopen");
            drop(state);
            phoenix_time::timer::timeout(Duration::from_secs(60), db.pool().close())
                .await
                .expect("checkout inspection database did not close");
        }
        for (path, snapshot) in sources.iter().zip(snapshots) {
            assert_eq!(checkout_snapshot(path), snapshot);
        }
        if matches!(shape, Shape::Multi) {
            assert_eq!(fs::read(shared_marker).unwrap(), b"shared");
        }
        assert_eq!(fs::read_to_string(outside).unwrap(), OUTSIDE);
    }
}
