#![allow(clippy::wildcard_enum_match_arm)]
//! HTTP request handlers
//!
//! REQ-API-001 through REQ-API-010

mod exact_reads;
mod managed_projects;
mod recorded_router;
pub(crate) use recorded_router::RecordedRouter;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod mcp_broker_tests;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod mcp_ready_reauthorization_tests;
#[cfg(test)]
mod unavailable_database_tests;

use super::assets::{
    get_index_response, serve_favicon, serve_root_asset, serve_service_worker, serve_static,
    PUBLIC_ROOT_ASSETS,
};
use super::chains::{archive_chain_handler, get_chain, stream_chain, submit_chain_question};
use super::event_presentation::{enrich_messages, EventPresentations};
use super::git_handlers::{
    create_pr_auto_fix_context, get_active_pr_diff, get_conversation_diff,
    get_conversation_git_status, get_conversation_pr_status, list_git_branches, pin_associated_pr,
    resume_associated_pr_inference,
};
use super::global_read;
use super::lifecycle_handlers::{
    abandon_task, approve_task, mark_merged, reject_task, task_feedback,
};
use super::product_conversations::{
    close_product_conversation, get_product_conversation, list_product_conversation_creations,
    list_product_conversations, regenerate_product_conversation_name, rename_product_conversation,
};
use super::sse::{sse_stream, SseInitTrace};
use super::types::{
    AcceptedMessageDisposition, AcceptedMessageReconciliation, AccessPlanStatusApi,
    AttachmentUploadResponse, CancelResponse, ChatRequest, ChatResponse, CodeSearchEntry,
    CodeSearchQuery, CodeSearchResponse, ConflictErrorResponse, ConnectivityCheckResponse,
    ContinueConversationRequest, ContinueConversationResponse, ConversationListResponse,
    ConversationMessageRangeResponse, ConversationMessageSliceResponse,
    ConversationMessagesAroundResponse, ConversationResponse, ConversationRouteResponse,
    ConversationSearchQuery, ConversationSearchResponse, ConversationWithMessagesResponse,
    CreateConversationRequest, CreateProductConversationRequest, CredentialStatusApi,
    DirectoryEntry, ErrorResponse, ExpansionErrorResponse, FileEntry, FileSearchEntry,
    FileSearchQuery, FileSearchResponse, FileViewerKind, ListDirectoryResponse, ListFilesResponse,
    ModelsResponse, NotificationSettingsRequest, ProductConversationCreateAcceptedResponse,
    ProductConversationRouteResponse, ProjectFileSearchQuery, ProjectSkillsQuery,
    ProjectTasksQuery, ReadFileResponse, RecentManagementRootSuggestion,
    RecentManagementRootSuggestionsResponse, ReconcileAcceptedMessagesRequest,
    ReconcileAcceptedMessagesResponse, SkillEntry, SkillsResponse, SuccessResponse,
    SystemPromptResponse, TaskCountQuery, TaskCountResponse, TaskEntry, TasksResponse,
    UpgradeModelRequest, ValidateCwdResponse,
};
use super::AppState;
use crate::api::terminal_ws::{terminal_ws_global_handler, terminal_ws_handler};
use crate::db::{ConversationUsage, DbError, ImageData, NotificationSettings, RetrievalRequest};
use crate::runtime::SseEvent;
use crate::state_machine::{ConvState, Event};

use super::browser_view::browser_view_ws_handler;

use axum::{
    extract::{DefaultBodyLimit, MatchedPath, Multipart, Path, Query, State},
    http::StatusCode,
    middleware,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use chrono::Datelike;
use chrono::Timelike;
use futures::future::BoxFuture;
use phoenix_time::{Duration, SystemTime};
use rand::seq::IndexedRandom;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tower_http::trace::TraceLayer;
use tracing::Instrument;

async fn trajectory_export_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if let Err(error) = require_configured_owner_for_transcript(&state, &id).await {
        return error.into_response();
    }
    match crate::analytics::trajectory_export(&state.db, &id).await {
        Ok(payload) => Json(payload).into_response(),
        Err(e) => {
            tracing::error!(error = %e, conv_id = %id, "trajectory export projection failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "analytics export failed").into_response()
        }
    }
}

/// Long-lived connection routes (SSE, WebSocket). Their `TraceLayer` span
/// lives until the response *body* ends, so it measures connection lifetime,
/// not request latency — exporting it would skew latency percentiles and hold
/// the span unexported until disconnect. `make_span_with` names these spans
/// "http.stream", which the `OTel` layer in `logging.rs` drops from export; the
/// stdout/file access log keeps them.
const STREAMING_ROUTES: &[&str] = &[
    "/api/conversations/{id}/stream",
    "/api/conversation-reads/stream",
    "/api/chains/{rootId}/stream",
    "/api/product-conversations/events",
    "/api/share/{token}/events",
    "/api/conversations/{id}/terminal",
    "/api/terminal/global",
    "/api/conversations/{id}/browser-view",
];

const MAX_REMOTE_QUERY_REQUEST_BODY_BYTES: usize = 100 * 1024;

const MCP_STATUS_PATH: &str = "/api/mcp/status";
const MCP_SAVED_DESKTOP_GRANT_PATH: &str =
    "/api/mcp/servers/{name}/saved-desktop-grant/{kind}/{grant}";
const MCP_OAUTH_RECEIPT_PATH: &str = "/api/mcp/oauth/receipt/{id}";
const MCP_READY_RETURN_PATH: &str = "/api/mcp/servers/{name}/reauthorize/result";

async fn peer_fallback_auth(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    if request.uri().path().starts_with("/api/private/projects/") {
        next.run(request).await
    } else {
        super::auth::peer_auth_middleware(State(state), request, next).await
    }
}

/// Create the API router
#[allow(clippy::too_many_lines)] // one flat route table
pub fn create_router(state: AppState) -> Router {
    create_router_with_inventory(state).0
}

#[allow(clippy::too_many_lines)]
pub(crate) fn create_router_with_inventory(
    state: AppState,
) -> (Router, recorded_router::RouteInventory) {
    // The SPA client routes (`/`, `/new`, `/c/:slug`, …) are registered below
    // from `spa_routes::SPA_ROUTES` — the single source of truth shared with the
    // auth exemption (`auth::is_exempt_path`) so the two cannot drift. Adding a
    // React route means adding one entry there, not here.
    let mut router = recorded_router::RecordedRouter::new()
        .route("/service-worker.js", get(serve_service_worker))
        .route("/phoenix.svg", get(serve_favicon));
    for asset in PUBLIC_ROOT_ASSETS {
        router = router.route(asset.path, get(serve_root_asset));
    }

    let router = router
        // Static assets (embedded or filesystem fallback)
        .merge(crate::api::product_conversations::automatic_continuation_routes())
        .merge(super::goal_commands::routes())
        .merge(super::ember_recap::routes())
        .merge(exact_reads::routes())
        .merge(managed_projects::routes())
        .route("/assets/{*path}", get(serve_static))
        // Preview: serves files from absolute paths so relative references work
        .route("/preview/{*filepath}", get(serve_preview_file))
        .route(
            "/api/markdown/static-svg",
            post(super::markdown_svg::validate_static_svg)
                .layer(DefaultBodyLimit::max(phoenix_svg::MAX_BYTES)),
        )
        // Conversation listing (REQ-API-001)
        .route("/api/conversations", get(list_conversations))
        .route("/api/conversations/search", get(search_conversations))
        .route(
            "/api/product-conversations",
            get(list_product_conversations),
        )
        .route(
            "/api/product-conversations/events",
            get(stream_aggregate_events),
        )
        .route(
            "/api/product-conversations/creation",
            get(list_product_conversation_creations),
        )
        .route(
            "/api/product-conversations/{reference}",
            get(get_product_conversation),
        )
        .route(
            "/api/product-conversations/{reference}/title",
            axum::routing::patch(rename_product_conversation),
        )
        .route(
            "/api/product-conversations/{reference}/read",
            post(super::product_conversations::mark_product_conversation_read),
        )
        .route(
            "/api/product-conversations/{reference}/unread",
            post(super::product_conversations::mark_product_conversation_unread),
        )
        .route(
            "/api/product-conversations/{reference}/regenerate-name",
            post(regenerate_product_conversation_name),
        )
        .route(
            "/api/product-conversations/{reference}/close",
            axum::routing::post(close_product_conversation),
        )
        .route(
            "/api/product-conversations/{reference}/route",
            get(get_product_conversation_route),
        )
        .route(
            "/api/global/coordinator",
            get(get_existing_coordinator).post(ensure_coordinator),
        )
        .route(
            "/api/global/coordinator/language",
            get(get_coordinator_language).put(update_coordinator_language),
        )
        .route(
            "/api/global/coordinator/route/{conversation}",
            get(resolve_coordinator_route),
        )
        .route("/api/global/resolve", post(global_read::resolve_reference))
        .route(
            "/api/conversations/archived",
            get(list_archived_conversations),
        )
        // Conversation creation (REQ-API-002)
        .route("/api/conversations/new", post(create_conversation))
        .route(
            "/api/conversations/{id}/svg-artifacts/{artifact_id}",
            get(super::svg_artifacts::image),
        )
        .route(
            "/api/conversations/{id}/svg-artifacts/{artifact_id}/source",
            get(super::svg_artifacts::source),
        )
        .route(
            "/api/conversations/{id}/svg-artifacts/{artifact_id}/download",
            get(super::svg_artifacts::download),
        )
        .route(
            "/api/product-conversations/new",
            post(create_product_conversation).layer(DefaultBodyLimit::max(
                MAX_MULTIPART_BODY_BYTES + 8 * 1024 * 1024,
            )),
        )
        .route(
            "/api/product-conversations/creation/{request_id}/managed-association",
            get(get_creation_managed_association),
        )
        .route(
            "/api/product-conversations/creation/{request_id}/cancel",
            post(cancel_product_conversation_creation),
        )
        .route(
            "/api/product-conversations/creation/{request_id}/retry-delivery",
            post(retry_product_conversation_delivery),
        )
        .route(
            "/api/product-conversations/creation/{request_id}",
            get(get_product_conversation_creation).delete(delete_product_conversation_creation),
        )
        .route(
            "/api/recent-management-root-suggestions",
            get(list_recent_management_roots),
        )
        .route(
            "/api/conversations/new/with-attachments",
            post(create_conversation_with_attachments)
                .layer(DefaultBodyLimit::max(MAX_MULTIPART_BODY_BYTES)),
        )
        // Conversation retrieval (REQ-API-003)
        .route("/api/conversations/{id}", get(get_conversation))
        .route(
            "/api/conversations/{id}/browser-session",
            delete(stop_conversation_browser_session),
        )
        .route("/api/conversations/{id}/slug", get(get_conversation_slug))
        .route("/api/conversations/{id}/route", get(get_conversation_route))
        .route(
            "/api/conversations/{id}/last-direct-turn-cancellation",
            get(get_last_direct_turn_cancellation),
        )
        .route(
            "/api/conversations/{id}/messages/latest",
            get(get_conversation_messages_latest),
        )
        .route(
            "/api/conversations/{id}/messages/reconcile",
            post(reconcile_accepted_messages),
        )
        .route(
            "/api/conversations/{id}/messages",
            get(get_conversation_messages),
        )
        .route(
            "/api/conversations/{id}/messages/range",
            get(get_conversation_message_range),
        )
        .route(
            "/api/conversations/{id}/messages/around/{sequence}",
            get(get_conversation_messages_around),
        )
        // SSE streaming (REQ-API-005)
        .route("/api/conversations/{id}/stream", get(stream_conversation))
        .route(
            "/api/telemetry/conversation-view",
            post(super::view_journey::report).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route(
            "/api/telemetry/conversation-open",
            post(report_conversation_open),
        )
        .route(
            "/api/telemetry/product-conversation-open",
            post(report_product_conversation_open),
        )
        // Terminal WebSocket (REQ-TERM-001 through REQ-TERM-014)
        .route("/api/conversations/{id}/terminal", get(terminal_ws_handler))
        // Global terminal WebSocket — singleton scope, unbound to any
        // conversation (REQ-TERM-WS-001). Surfaced on /new.
        .route("/api/terminal/global", get(terminal_ws_global_handler))
        // Live browser view WebSocket (REQ-BT-018)
        .route(
            "/api/conversations/{id}/browser-view",
            get(browser_view_ws_handler),
        )
        // User actions (REQ-API-004)
        .route(
            "/api/conversations/{id}/chat",
            post(send_chat).layer(DefaultBodyLimit::max(MAX_MULTIPART_BODY_BYTES)),
        )
        .route(
            "/api/conversations/{id}/attachments",
            post(upload_conversation_attachments)
                .layer(DefaultBodyLimit::max(MAX_MULTIPART_BODY_BYTES)),
        )
        .route(
            "/api/conversations/{id}/cancel",
            post(cancel_conversation_route),
        )
        // Steering queue management (task 01001)
        .route(
            "/api/conversations/{id}/steering-queue/{message_id}",
            delete(cancel_steering_message),
        )
        .route(
            "/api/conversations/{id}/trigger-continuation",
            post(trigger_continuation),
        )
        .route(
            "/api/conversations/{id}/handoff-review",
            post(review_continuation_handoff),
        )
        .route(
            "/api/conversations/{id}/handoff-candidates",
            get(list_continuation_handoff_candidates),
        )
        // Context continuation worktree transfer (REQ-BED-030)
        .route(
            "/api/conversations/{id}/continue",
            post(continue_conversation),
        )
        .route(
            "/api/conversations/{id}/retry-continuation-opening",
            post(retry_continuation_opening),
        )
        // Task approval (REQ-BED-028)
        .route("/api/conversations/{id}/approve-task", post(approve_task))
        .route("/api/conversations/{id}/reject-task", post(reject_task))
        .route("/api/conversations/{id}/task-feedback", post(task_feedback))
        // User question response (REQ-AUQ-003)
        .route("/api/conversations/{id}/respond", post(respond_to_question))
        .route(
            "/api/conversations/{id}/dismiss-question",
            post(dismiss_question),
        )
        // Error dismissal: Error -> Idle (server-authoritative)
        .route("/api/conversations/{id}/dismiss-error", post(dismiss_error))
        // Task abandon (REQ-PROJ-010)
        .route("/api/conversations/{id}/abandon-task", post(abandon_task))
        // Mark as merged (REQ-PROJ-026)
        .route("/api/conversations/{id}/mark-merged", post(mark_merged))
        // Lifecycle (REQ-API-006). Archive closes into History; delete only
        // discards a creation that never finished.
        .route(
            "/api/conversations/{id}/archive",
            post(archive_conversation),
        )
        .route(
            "/api/conversations/{id}/delete",
            post(discard_unfinished_creation),
        )
        // Token usage (Phase 4)
        .route(
            "/api/conversations/{id}/usage",
            get(get_conversation_usage_handler),
        )
        // System prompt inspection
        .route(
            "/api/conversations/{id}/system-prompt",
            get(get_system_prompt),
        )
        // Slug resolution (REQ-API-007)
        .route("/api/conversations/by-slug/{slug}", get(get_by_slug))
        .route(
            "/api/conversations/by-slug/{slug}/route",
            get(get_by_slug_route),
        )
        // Phoenix Chains v1 (REQ-CHN-003 / 004 / 005 / 007)
        // Work-scope observability inventory (read-projection over the
        // bash/tmux/browser registries). `:scope_key` is a
        // `ResourceScopeKey::stable_key()` value.
        .route(
            "/api/work-scope/{scope_key}/inventory",
            get(get_work_scope_inventory),
        )
        .route("/api/work-scope/{scope_key}/load", get(get_work_scope_load))
        .route("/api/work-scopes/load", get(get_all_work_scope_load))
        .route(
            "/api/work-scope/{scope_key}/browser-session",
            delete(stop_work_scope_browser_session),
        )
        // Process inspector: per-handle drill-down (identity/state, output
        // delta, live resource sample). `:scope_key` is a
        // `ResourceScopeKey::stable_key()`; `:handle_id` names a bash handle in that
        // scope. See `specs/process-inspector/` REQ-PINSP-005.
        .route("/api/bash/{handle_id}/inspect", get(inspect_bash_handle))
        .route(
            "/api/coordinator/bash/live",
            get(list_live_coordinator_bash_handles),
        )
        .route(
            "/api/coordinator/watches",
            get(list_active_coordinator_watches),
        )
        .route(
            "/api/coordinator/questions",
            get(super::coordinator_questions::list),
        )
        .route(
            "/api/coordinator/questions/{request_id}/answer",
            post(super::coordinator_questions::answer),
        )
        .route(
            "/api/coordinator/questions/{request_id}/dismiss",
            post(super::coordinator_questions::dismiss),
        )
        .route(
            "/api/coordinator/bash/{handle_id}/stop",
            post(stop_live_coordinator_bash_handle),
        )
        .route("/api/chains/{rootId}", get(get_chain))
        .route("/api/chains/{rootId}/qa", post(submit_chain_question))
        .route("/api/chains/{rootId}/stream", get(stream_chain))
        .route("/api/chains/{rootId}/archive", post(archive_chain_handler))
        // Directory browser (REQ-API-008)
        .route("/api/validate-cwd", get(validate_cwd))
        .route("/api/list-directory", get(list_directory))
        // File browser API (REQ-PF-001 through REQ-PF-004)
        .route("/api/files/list", get(list_files))
        .route("/api/files/read", get(read_file))
        .route("/api/files/reveal", post(super::local_reveal::reveal_path))
        .route(
            "/api/conversations/{id}/files/search",
            get(search_conversation_files),
        )
        .route(
            "/api/conversations/{id}/code/search",
            get(search_conversation_code),
        )
        // Directory-scoped file search for the new-conversation composer,
        // before a conversation exists to hang the per-conversation route off
        // of (REQ-IR-004).
        .route("/api/files/search", get(search_project_files))
        // Skill discovery for autocomplete (REQ-IR-005)
        .route(
            "/api/conversations/{id}/skills",
            get(list_conversation_skills),
        )
        // Directory-scoped skill discovery for the new-conversation composer
        // (REQ-IR-005).
        .route("/api/skills", get(list_project_skills))
        // Task listing
        .route(
            "/api/conversations/{id}/tasks",
            get(list_conversation_tasks),
        )
        .route(
            "/api/conversations/{id}/tasks/count",
            get(get_conversation_task_count),
        )
        // Projects (REQ-PROJ-014)
        .route("/api/projects", get(list_projects))
        // Model info (REQ-API-009)
        .route("/api/models", get(list_models))
        .route(super::dictation::PATH, super::dictation::route())
        .route(
            "/api/access-plans/{plan}/connectivity-check",
            post(check_plan_connectivity),
        )
        // Interactive credential helper (REQ-CREDHELPER-003)
        .route("/api/credential-helper/run", get(run_credential_helper))
        .route(
            "/api/credential-helper/invalidate",
            post(invalidate_credential),
        )
        .route(
            "/api/conversations/{id}/upgrade-model",
            post(upgrade_conversation_model),
        )
        // Per-conversation worktree diff and PR state
        .route("/api/conversations/{id}/diff", get(get_conversation_diff))
        .route(
            "/api/conversations/{id}/git-status",
            get(get_conversation_git_status),
        )
        .route(
            "/api/conversations/{id}/active-pr/diff",
            get(get_active_pr_diff),
        )
        .route(
            "/api/conversations/{id}/pr-status",
            get(get_conversation_pr_status),
        )
        .route(
            "/api/conversations/{id}/associated-pr/pin",
            post(pin_associated_pr),
        )
        .route(
            "/api/conversations/{id}/associated-pr/resume-inference",
            post(resume_associated_pr_inference),
        )
        .route(
            "/api/conversations/{id}/pr-auto-fix-context",
            post(create_pr_auto_fix_context),
        )
        // Project task files available before a conversation exists
        .route("/api/tasks", get(list_project_tasks))
        // Git utilities
        .route("/api/git/branches", get(list_git_branches))
        .route(
            "/api/discovery/services",
            get(super::discovery::list_services),
        )
        // Environment info
        .route("/api/env", get(get_env))
        // MCP management
        .route(
            "/api/slack-gateway",
            get(crate::slack_gateway::http::get).put(crate::slack_gateway::http::put),
        )
        .route(
            "/api/slack-gateway/requests/{id}/source",
            get(crate::slack_gateway::http::source),
        )
        .route(
            "/api/slack-gateway/capabilities",
            get(crate::slack_gateway::http::capabilities),
        )
        .route(
            "/api/slack-gateway/inspect",
            post(crate::slack_gateway::http::inspect),
        )
        .route(MCP_STATUS_PATH, get(mcp_status))
        .route(
            MCP_SAVED_DESKTOP_GRANT_PATH,
            delete(remove_mcp_desktop_grant),
        )
        .route("/api/mcp/reload", post(reload_mcp))
        .route("/api/mcp/servers/{name}/disable", post(disable_mcp_server))
        .route("/api/mcp/servers/{name}/enable", post(enable_mcp_server))
        .route(
            "/api/mcp/servers/{name}/reauthorize",
            post(reauthorize_mcp_server),
        )
        .route(MCP_READY_RETURN_PATH, get(mcp_ready_reauthorization_result))
        .route("/api/mcp/oauth/callback", get(mcp_oauth_callback))
        .route(MCP_OAUTH_RECEIPT_PATH, get(mcp_oauth_receipt))
        .route(
            "/api/conversations/{id}/reminders",
            get(super::reminders::list),
        )
        .route(
            "/api/conversations/{id}/reminders/overview",
            get(super::reminders::overview),
        )
        .route(
            "/api/conversations/{id}/reminders/{reminder_id}/cancel",
            post(super::reminders::cancel),
        )
        .route(
            "/api/conversations/{id}/reminders/{reminder_id}/reschedule",
            post(super::reminders::reschedule),
        )
        .route("/api/reminders/due", get(super::reminders::due_feed))
        // Notification settings (REQ-NOTIF-006, REQ-NOTIF-009)
        .route(
            "/api/settings/notifications",
            get(get_notification_settings).put(update_notification_settings),
        )
        // Global default LLM language. Read at conversation-create time and
        // pinned onto the new row; chain continuations inherit from the
        // parent rather than re-reading this default.
        .route(
            "/api/settings/llm-language",
            get(get_llm_language_setting).put(update_llm_language_setting),
        )
        // Version
        .route("/version", get(get_version))
        .route("/api/version", get(get_version_json))
        // About this deployment diagnostics
        .route("/api/deployment", get(super::deployment::deployment_info))
        .route(
            "/api/deployment/observations",
            get(super::deployment_observations::deployment_observations),
        )
        .route("/api/deployment/retrieval", get(retrieval_status))
        .route(
            "/api/about/resources",
            get(super::deployment::about_resources),
        )
        .route(
            "/api/deployment/disk",
            get(super::deployment::deployment_disk),
        )
        .route(
            "/api/deployment/sqlite-workload",
            get(super::deployment::sqlite_workload_report),
        )
        // Published production release updates (REQ-RU-001 through REQ-RU-010)
        .route(
            "/api/release-updates",
            get(super::release_updates::snapshot),
        )
        .route(
            "/api/release-updates/transaction",
            get(super::release_updates::transaction_status),
        )
        .route(
            "/api/release-updates/approve",
            post(super::release_updates::approve),
        )
        // Usage analytics (read-only)
        .route("/api/usage", get(super::usage::usage_overview))
        .route(
            "/api/analytics/conversation/{id}/trajectory-export",
            get(trajectory_export_handler),
        )
        .route(
            "/api/usage/conversation/{id}",
            get(super::usage::usage_conversation_detail),
        )
        // Auth endpoints (REQ-AUTH-002, REQ-AUTH-003)
        .route("/api/auth/status", get(super::auth::auth_status))
        .route("/api/auth/login", post(super::auth::auth_login))
        .route(
            "/api/federation/subscriptions/notifications",
            get(super::federation::subscriptions::owner_notifications),
        )
        .route(
            "/api/federation/subscriptions",
            get(super::federation::subscriptions::owner_list),
        )
        .route(
            "/api/federation/subscriptions/create",
            post(super::federation::subscriptions::owner_create).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/subscriptions/sync-once",
            post(super::federation::subscriptions::owner_sync).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/subscriptions/unsubscribe",
            post(super::federation::subscriptions::owner_unsubscribe).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/enrollments",
            post(super::federation::issue_enrollment),
        )
        .route(
            "/api/federation/peers/import",
            post(super::federation::import_peer_connection),
        )
        .route(
            "/api/federation/enrollments/{caller_instance_id}/revoke",
            post(super::federation::revoke_enrollment),
        )
        // Codex / ChatGPT OAuth login (task 27104). PKCE+loopback and OpenAI's
        // custom device-code flow, both writing Phoenix's own
        // ~/.phoenix-ide/codex-auth.json (NOT Codex CLI's ~/.codex/auth.json —
        // see api/codex_login.rs module docs).
        .route(
            "/api/codex/login/preflight",
            get(super::codex_login::login_preflight),
        )
        .route("/api/codex/quota", get(super::codex_login::codex_quota))
        .route(
            "/api/codex/rate-limit-resets",
            get(super::codex_login::codex_rate_limit_resets),
        )
        .route(
            "/api/codex/rate-limit-resets/consume",
            post(super::codex_login::codex_rate_limit_reset_consume),
        )
        .route(
            "/api/codex/login/pkce/start",
            post(super::codex_login::pkce_start),
        )
        .route(
            "/api/codex/login/pkce/{id}/manual",
            post(super::codex_login::pkce_manual),
        )
        .route(
            "/api/codex/login/pkce/{id}/status",
            get(super::codex_login::pkce_status),
        )
        .route(
            "/api/codex/login/pkce/{id}/cancel",
            post(super::codex_login::pkce_cancel),
        )
        .route(
            "/api/codex/login/device/start",
            post(super::codex_login::device_start),
        )
        .route(
            "/api/codex/login/device/{id}/status",
            get(super::codex_login::device_status),
        )
        .route(
            "/api/codex/login/device/{id}/cancel",
            post(super::codex_login::device_cancel),
        )
        .route(
            "/api/codex/login/signout",
            post(super::codex_login::signout),
        )
        // Share mode (REQ-AUTH-004 through REQ-AUTH-008)
        .route(
            "/share/c/{slug}",
            get(create_or_redirect_share).head(|| async { StatusCode::METHOD_NOT_ALLOWED }),
        )
        .route("/s/{token}", get(serve_share_page))
        .route(
            "/api/share/{token}/conversation",
            get(get_shared_conversation),
        )
        .route("/api/share/{token}/events", get(shared_sse_stream))
        .route(
            "/api/share/{token}/svg-artifacts/{artifact_id}",
            get(super::share_svg_artifacts::image),
        )
        .route(
            "/api/share/{token}/svg-artifacts/{artifact_id}/source",
            get(super::share_svg_artifacts::source),
        )
        .route(
            "/api/share/{token}/svg-artifacts/{artifact_id}/download",
            get(super::share_svg_artifacts::download),
        );

    // Register every SPA client route to serve the index.html shell, from the
    // single source of truth. These must be added before the auth layer below
    // so the middleware (which exempts them via the same SPA_ROUTES) wraps them.
    let peer_router = recorded_router::RecordedRouter::new()
        .route(
            "/api/federation/peer/subscriptions/create",
            post(super::federation::subscriptions::create).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/subscriptions/replay",
            post(super::federation::subscriptions::replay).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/subscriptions/authorize",
            post(super::federation::subscriptions::authorize).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/subscriptions/v2/create",
            post(super::federation::subscriptions::create_v2).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/subscriptions/v2/replay",
            post(super::federation::subscriptions::replay_v2).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/subscriptions/v2/authorize",
            post(super::federation::subscriptions::authorize_v2).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/subscriptions/unsubscribe",
            post(super::federation::subscriptions::unsubscribe).layer(DefaultBodyLimit::max(
                super::federation::subscriptions::REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/native-create-options",
            post(super::federation::native_create_options).layer(DefaultBodyLimit::max(
                super::federation::NATIVE_CREATE_OPTIONS_REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/native-rename-options",
            post(super::federation::native_rename_options).layer(DefaultBodyLimit::max(
                super::federation::NATIVE_RENAME_OPTIONS_REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/native-create",
            post(super::federation::native_create).layer(DefaultBodyLimit::max(
                super::federation::NATIVE_CREATE_REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/native-create-status",
            post(super::federation::native_create_status).layer(DefaultBodyLimit::max(
                super::federation::NATIVE_CREATE_STATUS_REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/native-rename",
            post(super::federation::native_rename).layer(DefaultBodyLimit::max(
                super::federation::NATIVE_RENAME_REQUEST_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/query-database",
            post(super::federation::query_database)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            "/api/federation/peer/read-conversation",
            post(super::federation::read_conversation)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            "/api/federation/peer/continue-conversation",
            post(super::federation::continue_conversation)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            "/api/federation/peer/read-automatic-continuation",
            post(super::federation::read_automatic_continuation)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            "/api/federation/peer/set-automatic-continuation",
            post(super::federation::set_automatic_continuation)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            "/api/federation/peer/prepare-goal",
            post(super::federation::prepare_goal)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            "/api/federation/peer/apply-goal",
            post(super::federation::apply_goal)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            "/api/federation/peer/read-goal",
            post(super::federation::read_goal)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            "/api/federation/peer/send-conversation-message",
            post(super::federation::send_conversation_message).layer(DefaultBodyLimit::max(
                super::federation::MAX_REMOTE_SEND_REQUEST_BODY_BYTES,
            )),
        )
        .route(
            "/api/federation/peer/resolve-reference",
            post(super::federation::resolve_reference)
                .layer(DefaultBodyLimit::max(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES)),
        )
        .route(
            super::federation::task_proposals::INSPECT_ROUTE,
            post(super::federation::task_proposals::inspect).layer(DefaultBodyLimit::max(
                super::federation::task_proposals::INSPECT_REQUEST_BYTES,
            )),
        )
        .route(
            super::federation::question_answers::ANSWER_ROUTE,
            post(super::federation::question_answers::answer).layer(DefaultBodyLimit::max(
                super::federation::question_answers::ANSWER_REQUEST_BYTES,
            )),
        )
        .route(
            super::federation::task_proposals::DECIDE_ROUTE,
            post(super::federation::task_proposals::decide).layer(DefaultBodyLimit::max(
                super::federation::task_proposals::DECIDE_REQUEST_BYTES,
            )),
        );
    let (peer_router, peer_layer) = peer_router.into_parts();
    let peer_router = peer_router
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            super::auth::peer_auth_middleware,
        ))
        .fallback({
            use axum::handler::Handler as _;
            (|| async { StatusCode::NOT_FOUND }).layer(middleware::from_fn_with_state(
                state.clone(),
                peer_fallback_auth,
            ))
        });

    let (router, owner_layer) = super::spa_routes::SPA_ROUTES
        .iter()
        .fold(router, |router, route| {
            router.route(route.pattern(), get(serve_spa))
        })
        .into_parts();
    let inventory = recorded_router::RouteInventory {
        owner_layer,
        peer_layer,
    };

    let router = router
        .merge(peer_router)
        // Auth middleware — runs before all route handlers (REQ-AUTH-001)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            super::auth::auth_middleware,
        ))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            mcp_review_response,
        ))
        .route_layer(middleware::from_fn(
            |request: axum::extract::Request, next: middleware::Next| {
                phoenix_db::operation("http_request", next.run(request))
            },
        ))
        // HTTP access log + Datadog tracing: applied via `route_layer` so it
        // runs AFTER routing, making axum's `MatchedPath` (the route template,
        // e.g. `/api/conversations/:id/stream`) available in `make_span_with`.
        //
        // The `otel.kind = "server"` field is read by the tracing-opentelemetry
        // bridge to set SpanKind::Server, which the datadog-opentelemetry
        // exporter maps to type=web. The `http.request.method` and `http.route`
        // fields are mapped to OTel HTTP semantic conventions, which the
        // exporter uses to set the operation name to "http.server.request" and
        // the resource to "METHOD /template". The `http.response.status_code`
        // field is declared as Empty in the span and recorded in on_response so
        // it appears as meta.http.status_code. For 5xx responses, the OTel span
        // status is set to ERROR so Datadog counts them in error-rate metrics.
        //
        // The raw `path` field is intentionally omitted from the span to avoid
        // exporting sensitive URL segments (share tokens, file paths) to
        // Datadog. The `http.route` template is sufficient for endpoint
        // grouping; the `method` field is retained for local log output. For
        // unmatched/fallback routes where MatchedPath is not available,
        // `http.route` is set to "unmatched" to avoid leaking raw paths.
        //
        // Health check endpoint (/version) uses Span::none() to suppress it
        // from both logging and OTel export entirely. The on_response callback
        // checks for Span::none() via id().is_none() before emitting the access
        // log event.
        .route_layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &axum::http::Request<_>| {
                    let path = request.uri().path();
                    if path == "/version" {
                        // Suppress health-check spans entirely — no log output,
                        // no OTel export.
                        tracing::Span::none()
                    } else {
                        // MatchedPath is the route template (e.g.
                        // /api/conversations/:id/stream), available because
                        // route_layer runs after routing. For unmatched/fallback
                        // routes where MatchedPath is not available, use
                        // "unmatched" to avoid leaking raw paths that may
                        // contain tokens or file paths.
                        let route = request
                            .extensions()
                            .get::<MatchedPath>()
                            .map_or_else(|| "unmatched".to_string(), |m| m.as_str().to_string());
                        if STREAMING_ROUTES.contains(&route.as_str()) {
                            tracing::info_span!(
                                "http.stream",
                                otel.kind = "server",
                                method = %request.method(),
                                "http.request.method" = %request.method(),
                                "http.route" = %route,
                                "http.response.status_code" = tracing::field::Empty,
                                "otel.status_code" = tracing::field::Empty,
                            )
                        } else {
                            tracing::info_span!(
                                target: "phoenix_ide::otel",
                                "http",
                                otel.kind = "server",
                                method = %request.method(),
                                "http.request.method" = %request.method(),
                                "http.route" = %route,
                                "http.response.status_code" = tracing::field::Empty,
                                "otel.status_code" = tracing::field::Empty,
                            )
                        }
                    }
                })
                .on_response(
                    |response: &axum::http::Response<_>,
                     latency: std::time::Duration,
                     span: &tracing::Span| {
                        // Skip access-log event for suppressed spans (e.g.
                        // /version health checks that use Span::none()).
                        if span.id().is_none() {
                            return;
                        }
                        let status = response.status().as_u16();
                        // Record status code as a span attribute so the Datadog
                        // exporter maps it to meta.http.status_code.
                        span.record("http.response.status_code", status);
                        // Mark 5xx responses as errors so Datadog counts them
                        // in APM error-rate metrics.
                        if status >= 500 {
                            span.record("otel.status_code", "ERROR");
                        }
                        tracing::info!(
                            parent: span,
                            status = status,
                            latency_ms = u64::try_from(latency.as_millis()).unwrap_or(u64::MAX),
                        );
                    },
                )
                .on_request(tower_http::trace::DefaultOnRequest::new().level(tracing::Level::DEBUG))
                .on_failure(
                    tower_http::trace::DefaultOnFailure::new().level(tracing::Level::ERROR),
                ),
        )
        .with_state(state);
    (router, inventory)
}

// ============================================================
// Message Transformation
// ============================================================

/// Render a message to its API `Value` shape by going through
/// [`crate::api::wire::EnrichedMessage`].
///
/// Production paths — both SSE and REST — carry the typed `EnrichedMessage`
/// and let serde serialize it once at the response boundary. This helper
/// exists only for the legacy `json!()` gold-standard reference in
/// `src/api/sse.rs`, which builds events as `Value` to byte-for-byte
/// cross-check the typed wire path.
#[cfg(test)]
pub(crate) fn enrich_message_for_api(msg: &crate::db::Message) -> Value {
    let enriched = super::wire::EnrichedMessage::from(msg);
    serde_json::to_value(&enriched).unwrap_or(Value::Null)
}

/// Build an `EnrichedConversation` with derived display fields.
///
/// Note: `seed_parent_slug` is left as `None` here. Call sites that need to
/// render the seed breadcrumb (single-conversation fetch, SSE init) should
/// use [`enrich_conversation_with_seed`] instead to resolve the parent slug.
fn enrich_conversation<C: Clone>(
    conv: &crate::db::Conversation<C>,
) -> crate::runtime::EnrichedConversation<C> {
    crate::runtime::EnrichedConversation {
        chat_input_mode: None,
        conv_mode_label: conv.conv_mode.label().to_string(),
        branch_name: conv.conv_mode.branch_name().map(String::from),
        worktree_path: conv
            .conv_mode
            .worktree_path()
            .filter(|s| !s.is_empty() && !s.starts_with("__LEGACY"))
            .map(String::from),
        base_branch: conv
            .conv_mode
            .base_branch()
            .filter(|s| !s.is_empty() && !s.starts_with("__LEGACY"))
            .map(String::from),
        task_title: conv.conv_mode.task_title().map(String::from),
        // REQ-TERM-002 / REQ-TERM-017: surface the server-user's $SHELL so
        // the frontend can tailor the OSC 133 enablement snippet. The PTY
        // spawn path reads `$SHELL` from the same env, so this matches what
        // the user's shell will actually be.
        shell: std::env::var("SHELL").ok(),
        // REQ-SEED-*: surface the home directory so the UI can spawn a seeded
        // conversation scoped to it (e.g. for shell integration setup).
        home_dir: Some(
            phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()
                .home()
                .to_string_lossy()
                .into_owned(),
        ),
        seed_parent_slug: None,
        parent_conversation_slug: None,
        // Default to `false`; callers that have access to `AppState` set
        // this from the manager's `HashMap` via
        // `enrich_conversation_with_seed`.
        browser_session_active: false,
        // Stateless default. Both SSE init *and* the list-endpoint
        // serializer route through `enrich_conversation_with_runtime`,
        // which overwrites this with `TmuxRegistry::binary_available()`
        // — so consumers of `EnrichedConversation` never observe the
        // `false` default for a real conversation. The list path is
        // required because the 5s `listConversations` poll's
        // `upsertSnapshot` would otherwise regress an SSE-set `true`
        // back to `false` whenever a newer row landed.
        terminal_uses_tmux: false,
        // Resolved from the same inputs as `browser_session_active`'s
        // lookup (conversation id + worktree path). Computable without
        // AppState, so every enrich path emits the correct key.
        work_scope_key: conversation_resource_scope(conv).stable_key(),
        creation_prompt: None,
        creation_error: None,
        cached_pr: None,
        access_plan: None,
        inner: crate::runtime::PresentationConversation(conv.clone()),
    }
}

/// Build an `EnrichedConversation` and resolve `seed_parent_slug` (REQ-SEED-003).
///
/// If the conversation has a seed parent and the parent still exists, the
/// parent's slug is set so the UI can render a clickable breadcrumb. If the
/// parent has been deleted the slug stays `None` and the UI renders unlinked
/// text per REQ-SEED-003.
async fn chat_input_mode(
    state: &AppState,
    conversation_id: &str,
    mapped: bool,
) -> crate::runtime::ChatInputMode {
    if mapped {
        #[cfg(unix)]
        {
            match state.runtime.managed_member_request(conversation_id).await {
                Ok(Some(_)) => crate::runtime::ChatInputMode::ManagedLiteralText,
                Ok(None) => crate::runtime::ChatInputMode::Unavailable,
                Err(error) => {
                    tracing::warn!(conversation_id = %conversation_id, %error, "managed chat input classification failed");
                    crate::runtime::ChatInputMode::Unavailable
                }
            }
        }
        #[cfg(not(unix))]
        {
            crate::runtime::ChatInputMode::Unavailable
        }
    } else {
        crate::runtime::ChatInputMode::Standard
    }
}

async fn classify_chat_input(
    state: &AppState,
    conversation_id: &str,
) -> crate::runtime::ChatInputMode {
    match state
        .db
        .conversation_has_project_mapping(conversation_id)
        .await
    {
        Ok(mapped) => chat_input_mode(state, conversation_id, mapped).await,
        Err(error) => {
            tracing::warn!(%conversation_id, %error, "chat input classification failed");
            crate::runtime::ChatInputMode::Unavailable
        }
    }
}

async fn enrich_conversation_with_seed(
    state: &AppState,
    conv: &crate::db::Conversation,
    include_cached_pr: bool,
) -> Result<crate::runtime::EnrichedConversation, AppError> {
    let mut enriched = enrich_conversation_with_runtime(state, conv);
    let mapped = state.db.conversation_has_project_mapping(&conv.id).await?;
    enriched.chat_input_mode = Some(chat_input_mode(state, &conv.id, mapped).await);
    let named = named_coordinator_name(state, conv).await?.is_some();
    if named {
        enriched.work_scope_key =
            crate::work_scope::ResourceScopeKey::Unattached(conv.id.clone()).stable_key();
        enriched.terminal_uses_tmux = false;
    }
    enriched.access_plan = state
        .runtime
        .db()
        .get_conversation_access_plan(&conv.id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if named {
        return Ok(enriched);
    }
    if include_cached_pr {
        enriched.cached_pr = cached_pr_summary_for_conversation(state, conv).await?;
    }
    if let Some(parent_id) = conv.seed_parent_id.as_deref() {
        if let Ok(parent) = state.runtime.db().get_conversation(parent_id).await {
            enriched.seed_parent_slug = parent.slug;
        }
    }
    // Resolve the sub-agent parent slug for the breadcrumb, same as the seed
    // parent above. Sub-agents set `parent_conversation_id` (not
    // `seed_parent_id`), so the two breadcrumbs are mutually exclusive.
    if let Some(parent_id) = conv.parent_conversation_id.as_deref() {
        if let Ok(parent) = state.runtime.db().get_conversation(parent_id).await {
            enriched.parent_conversation_slug = parent.slug;
        }
    }
    if mapped {
        return Ok(enriched);
    }
    // Reflect current `BrowserSessionManager` state at hydration. The single
    // source of truth is the manager's `HashMap`; the SSE
    // `BrowserSessionState` event keeps the client in sync after this point.
    // Sessions are keyed by `ResourceScopeKey` (REQ-BROWSER-WS-001), so a
    // continuation of a worktree-backed conversation sees `true` here as
    // soon as its predecessor's session is live.
    let resolved = crate::resource_authority::resolve_resource_authority(state.runtime.db(), conv)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?;
    enriched.browser_session_active = state
        .runtime
        .browser_sessions()
        .is_active_for_actor(&resolved.scope, &resolved.actor)
        .await;
    Ok(enriched)
}

/// Build an `EnrichedConversation` and apply runtime-derived fields that are
/// process-wide and synchronously readable. Used by both the AppState-aware
/// `enrich_conversation_with_seed` and the list-endpoint serializer
/// `conversation_to_json` so the same fields land in every wire payload.
///
/// Without this routing, list endpoints (which used to call the stateless
/// `enrich_conversation` directly) would emit `terminal_uses_tmux: false`
/// for every row. The 5s `listConversations` poll then upserted those rows
/// into the conversation atom's `Conversation` slot via
/// `RoutedStore.upsertSnapshot`, clobbering the `true` value previously set
/// by `sse_init` — and the terminal-selection composer label silently
/// regressed from `From tmux pane main:1.0` to `From terminal` for ~5s
/// windows. Codex review on PR #92.
fn enrich_conversation_with_runtime<C: Clone>(
    state: &AppState,
    conv: &crate::db::Conversation<C>,
) -> crate::runtime::EnrichedConversation<C> {
    let mut enriched = enrich_conversation(conv);
    enriched.terminal_uses_tmux = state.runtime.tmux_registry().binary_available();
    enriched
}

/// Compute the full `presentation_mode` for a conversation, including the
/// `ContextExhausted` + `continued_in_conv_id` check.
///
/// - `ContextExhausted` with a continuation → `"done"` (read-only, continued elsewhere)
/// - `ContextExhausted` without a continuation → `"needs_action"` (user must act)
/// - All other states → delegate to `ConvState::presentation_mode()`
fn conv_presentation_mode(conv: &crate::db::Conversation) -> &'static str {
    state_presentation_mode(&conv.state, conv.continued_in_conv_id.is_some())
}

fn state_presentation_mode(state: &ConvState, continued: bool) -> &'static str {
    match state {
        ConvState::ContextExhausted { .. } if continued => "done",
        ConvState::ContextExhausted { .. } => "needs_action",
        state => state.presentation_mode(),
    }
}

fn conversation_resource_scope<C>(
    conv: &crate::db::Conversation<C>,
) -> crate::work_scope::ResourceScopeKey {
    match conv.attached_work_scope_id.clone() {
        Some(scope) => crate::work_scope::ResourceScopeKey::Work(scope),
        None if conv.runtime_role == crate::work_scope::RuntimeRole::Coordinator => {
            crate::work_scope::ResourceScopeKey::Coordinator
        }
        None if conv.runtime_role == crate::work_scope::RuntimeRole::SubAgent => {
            crate::work_scope::ResourceScopeKey::Unattached(conv.id.clone())
        }
        None => panic!("ordinary persisted conversation is missing its work scope"),
    }
}

pub(crate) fn sidebar_cached_pr_summary(
    pr: &crate::db::WorkScopePrAssociation,
) -> crate::runtime::CachedPrSummary {
    crate::runtime::CachedPrSummary {
        number: pr.pr_number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        display_state: pr.display_state.clone(),
        base: pr.base.clone(),
        head: pr.head.clone(),
        feedback_status: pr.feedback_status,
    }
}

async fn cached_pr_summary_for_conversation(
    state: &AppState,
    conv: &crate::db::Conversation,
) -> Result<Option<crate::runtime::CachedPrSummary>, AppError> {
    let Some(scope) = conv.attached_work_scope_id.as_ref() else {
        return Ok(None);
    };
    Ok(state
        .runtime
        .db()
        .primary_work_scope_pr_association(scope)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map(|pr| sidebar_cached_pr_summary(&pr)))
}

async fn cached_pr_summaries_for_conversations(
    state: &AppState,
    conversations: &[phoenix_db::ListedConversation],
) -> Result<HashMap<String, crate::runtime::CachedPrSummary>, AppError> {
    let scopes: Vec<_> = conversations
        .iter()
        .filter_map(|row| row.attached_work_scope_id.clone())
        .collect();
    let associations = state
        .runtime
        .db()
        .primary_work_scope_pr_associations(&scopes)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(associations
        .into_iter()
        .map(|(key, pr)| (key, sidebar_cached_pr_summary(&pr)))
        .collect())
}

async fn get_existing_coordinator(
    State(state): State<AppState>,
) -> Result<Json<ConversationResponse>, AppError> {
    let conversation_id = state
        .db
        .coordinator_conversation_id()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(|| AppError::NotFound("Coordinator has not been created".to_string()))?;
    let conversation = state
        .db
        .get_conversation(&conversation_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(ConversationResponse {
        conversation: conversation_to_json(&state, &conversation, None).await,
    }))
}

#[derive(Serialize)]
struct CoordinatorRouteResponse {
    coordinator_id: Option<String>,
}

async fn resolve_coordinator_route(
    State(state): State<AppState>,
    Path(conversation): Path<String>,
) -> Result<Json<CoordinatorRouteResponse>, AppError> {
    let Some(coordinator_id) = state
        .db
        .coordinator_conversation_id()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
    else {
        return Ok(Json(CoordinatorRouteResponse {
            coordinator_id: None,
        }));
    };
    let root_id = state
        .db
        .chain_root_of(&coordinator_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .unwrap_or_else(|| coordinator_id.clone());
    let members = state
        .db
        .chain_members_forward(&root_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let matched = if members.iter().any(|id| id == &conversation) {
        true
    } else {
        match state.db.get_conversation_by_slug(&conversation).await {
            Ok(candidate) => members.iter().any(|id| id == &candidate.id),
            Err(DbError::ConversationNotFound(_)) => false,
            Err(error) => return Err(AppError::Internal(error.to_string())),
        }
    };
    Ok(Json(CoordinatorRouteResponse {
        coordinator_id: matched.then_some(root_id),
    }))
}

async fn ensure_coordinator(
    State(state): State<AppState>,
) -> Result<Json<ConversationResponse>, AppError> {
    let llm_language = state
        .db
        .get_default_llm_language()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let existed = state
        .db
        .coordinator_conversation_id()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .is_some();
    let conversation = state
        .db
        .get_or_create_coordinator(Some(&state.llm_registry.default_model_id()), llm_language)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    // A new Coordinator pins the advertised default; an existing unpinned one
    // keeps the legacy rule applied at its first runtime build.
    let default_plan = conversation
        .model
        .as_deref()
        .filter(|_| !existed)
        .and_then(|model| state.llm_registry.default_plan_for(model));
    if let Some(plan) = default_plan {
        state
            .db
            .pin_conversation_access_plan_if_unset(&conversation.id, plan.as_str())
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
    }
    Ok(Json(ConversationResponse {
        conversation: conversation_to_json(&state, &conversation, None).await,
    }))
}

async fn listed_conversation_to_json(
    state: &AppState,
    conv: &phoenix_db::ListedConversation,
    access_plan: Option<String>,
    cached_pr: Option<&crate::runtime::CachedPrSummary>,
    mapped: Option<bool>,
) -> Value {
    let (presentation_mode, requires_action) = match &conv.state {
        phoenix_db::ListedConvState::ContinuedContextExhausted => ("done", false),
        phoenix_db::ListedConvState::Read(read) => {
            let continued = conv.continued_in_conv_id.is_some();
            (
                state_presentation_mode(read, continued),
                state_requires_action(read, continued),
            )
        }
    };
    let mut enriched = enrich_conversation_with_runtime(state, conv);
    enriched.chat_input_mode = Some(match mapped {
        Some(mapped) => chat_input_mode(state, &conv.id, mapped).await,
        None => crate::runtime::ChatInputMode::Unavailable,
    });
    enriched.access_plan = access_plan;
    enriched_conversation_json(enriched, presentation_mode, requires_action, cached_pr)
}

/// Serialize a conversation to JSON with `presentation_mode` included.
///
/// Used by endpoints that return `serde_json::Value` (conversation list, etc.).
/// `presentation_mode` is injected here (not on `EnrichedConversation`) so REST
/// clients still receive it while the typed struct stays clean. Routes through
/// `enrich_conversation_with_runtime` so process-wide fields (`terminal_uses_tmux`)
/// land in every list response — see that helper's comment for the bug it fixes.
async fn conversation_to_json(
    state: &AppState,
    conv: &crate::db::Conversation,
    cached_pr: Option<&crate::runtime::CachedPrSummary>,
) -> Value {
    let mut enriched = enrich_conversation_with_runtime(state, conv);
    enriched.chat_input_mode = Some(classify_chat_input(state, &conv.id).await);
    enriched.access_plan = match state
        .runtime
        .db()
        .get_conversation_access_plan(&conv.id)
        .await
    {
        Ok(plan) => plan,
        Err(error) => {
            tracing::warn!(conv_id = %conv.id, %error, "could not read the conversation's access plan");
            None
        }
    };
    enriched_conversation_json(
        enriched,
        conv_presentation_mode(conv),
        conv_requires_action(conv),
        cached_pr,
    )
}

fn enriched_conversation_json<C: crate::runtime::PublicState>(
    enriched: crate::runtime::EnrichedConversation<C>,
    presentation_mode: &str,
    requires_action: bool,
    cached_pr: Option<&crate::runtime::CachedPrSummary>,
) -> Value {
    let mut val = serde_json::to_value(enriched).unwrap_or(Value::Null);
    if let Value::Object(ref mut map) = val {
        map.insert(
            "presentation_mode".to_string(),
            Value::String(presentation_mode.to_string()),
        );
        map.insert("requires_action".to_string(), Value::Bool(requires_action));
        if let Some(pr) = cached_pr {
            map.insert(
                "cached_pr".to_string(),
                serde_json::to_value(pr).unwrap_or(Value::Null),
            );
        }
    }
    val
}

async fn inject_creation_job_state_fields(
    state: &AppState,
    conv: &crate::db::Conversation,
    val: &mut Value,
) {
    if !matches!(
        conv.state,
        ConvState::Provisioning { .. }
            | ConvState::CreationFailed { .. }
            | ConvState::CreationCancelled { .. }
    ) {
        return;
    }
    let Ok(Some(job)) = state
        .runtime
        .db()
        .get_conversation_creation_job_for_conversation(&conv.id)
        .await
    else {
        return;
    };
    let Value::Object(map) = val else {
        return;
    };
    let Some(Value::Object(state_obj)) = map.get_mut("state") else {
        return;
    };
    let file_count = state
        .runtime
        .db()
        .get_conversation_creation_job_files(&job.id)
        .await
        .map(|files| files.len())
        .unwrap_or(0);
    let image_count = state
        .runtime
        .db()
        .get_conversation_creation_job_images(&job.id)
        .await
        .map(|images| images.len())
        .unwrap_or(0);
    state_obj.insert(
        "prompt".to_string(),
        Value::String(creation_intent_display_text(
            &job.intent,
            image_count,
            file_count,
        )),
    );
    if let Some(error) = job.error {
        state_obj.insert("message".to_string(), Value::String(error));
    }
}

fn creation_intent_display_text(
    intent: &crate::db::ConversationCreationIntent,
    image_count: usize,
    file_count: usize,
) -> String {
    let mut parts = Vec::new();
    let text = intent.text.trim();
    if !text.is_empty() {
        parts.push(text.to_string());
    }
    if image_count > 0 {
        parts.push(format!(
            "{} image attachment{}",
            image_count,
            if image_count == 1 { "" } else { "s" }
        ));
    }
    if file_count > 0 {
        parts.push(format!(
            "{} file attachment{}",
            file_count,
            if file_count == 1 { "" } else { "s" }
        ));
    }
    parts.join("\n")
}

/// Like [`conversation_to_json`] but also resolves `seed_parent_slug` via the
/// database so the frontend can render the seed breadcrumb (REQ-SEED-003).
/// Prefer this on single-conversation endpoints; the list endpoints stay
/// synchronous because they don't render breadcrumbs.
async fn conversation_to_json_with_seed(
    state: &AppState,
    conv: &crate::db::Conversation,
    include_cached_pr: bool,
) -> Result<Value, AppError> {
    let enriched = enrich_conversation_with_seed(state, conv, include_cached_pr).await?;
    let mut val = serde_json::to_value(&enriched).unwrap_or(Value::Null);
    if let Value::Object(ref mut map) = val {
        map.insert(
            "presentation_mode".to_string(),
            Value::String(conv_presentation_mode(conv).to_string()),
        );
        map.insert(
            "requires_action".to_string(),
            Value::Bool(conv_requires_action(conv)),
        );
        if let Some(pr) = enriched.cached_pr.clone() {
            map.insert(
                "cached_pr".to_string(),
                serde_json::to_value(pr).unwrap_or(Value::Null),
            );
        }
    }
    inject_creation_job_state_fields(state, conv, &mut val).await;
    Ok(val)
}

fn conv_requires_action(conv: &crate::db::Conversation) -> bool {
    state_requires_action(&conv.state, conv.continued_in_conv_id.is_some())
}

fn state_requires_action(state: &ConvState, continued: bool) -> bool {
    match state {
        ConvState::ContextExhausted { .. } => !continued,
        state => matches!(
            state.display_state(),
            crate::state_machine::state::DisplayState::AwaitingApproval
        ),
    }
}

// ============================================================
// SPA Handler
// ============================================================

/// Serve the SPA index.html for all client-side routes
async fn serve_spa() -> impl IntoResponse {
    match get_index_response() {
        Some(response) => response,
        None => (
            StatusCode::NOT_FOUND,
            Html(
                "<h1>404 - UI not found. Build with: corepack pnpm --dir ui run build</h1>"
                    .to_string(),
            ),
        )
            .into_response(),
    }
}

// ============================================================
// Conversation Listing (REQ-API-001)
// ============================================================

async fn listed_project_mappings(
    state: &AppState,
    ids: &[&str],
) -> Option<std::collections::HashSet<String>> {
    let ids = serde_json::to_string(ids).ok()?;
    let result = sqlx::query_scalar::<_, String>(
        "SELECT c.id FROM conversations c JOIN work_scopes s ON s.id = c.work_scope_id \
         WHERE s.project_mapping_request_id IS NOT NULL AND c.id IN (SELECT value FROM json_each(?1))",
    )
    .bind(ids)
    .fetch_all(state.db.pool())
    .await;
    match result {
        Ok(ids) => Some(ids.into_iter().collect()),
        Err(error) => {
            tracing::warn!(%error, "listed chat input classification failed");
            None
        }
    }
}

async fn list_conversations(
    State(state): State<AppState>,
) -> Result<Json<ConversationListResponse>, AppError> {
    let conversations = state.runtime.db().list_conversations().await?;

    let cached_prs = cached_pr_summaries_for_conversations(&state, &conversations).await?;
    let ids: Vec<&str> = conversations.iter().map(|row| row.id.as_str()).collect();
    let access_plans = state.runtime.db().pinned_access_plans(&ids).await?;
    let mappings = listed_project_mappings(&state, &ids).await;
    let mut json_convs = Vec::with_capacity(conversations.len());
    for row in &conversations {
        let scope_key = conversation_resource_scope(row).stable_key();
        json_convs.push(
            listed_conversation_to_json(
                &state,
                row,
                access_plans.get(&row.id).cloned(),
                cached_prs.get(&scope_key),
                mappings.as_ref().map(|mapped| mapped.contains(&row.id)),
            )
            .await,
        );
    }

    Ok(Json(ConversationListResponse {
        conversations: json_convs,
    }))
}

async fn list_archived_conversations(
    State(state): State<AppState>,
) -> Result<Json<ConversationListResponse>, AppError> {
    let conversations = state.runtime.db().list_archived_conversations().await?;

    let cached_prs = cached_pr_summaries_for_conversations(&state, &conversations).await?;
    let ids: Vec<&str> = conversations.iter().map(|row| row.id.as_str()).collect();
    let access_plans = state.runtime.db().pinned_access_plans(&ids).await?;
    let mappings = listed_project_mappings(&state, &ids).await;
    let mut json_convs = Vec::with_capacity(conversations.len());
    for row in &conversations {
        let scope_key = conversation_resource_scope(row).stable_key();
        json_convs.push(
            listed_conversation_to_json(
                &state,
                row,
                access_plans.get(&row.id).cloned(),
                cached_prs.get(&scope_key),
                mappings.as_ref().map(|mapped| mapped.contains(&row.id)),
            )
            .await,
        );
    }

    Ok(Json(ConversationListResponse {
        conversations: json_convs,
    }))
}

const DEFAULT_CONVERSATION_SEARCH_LIMIT: usize = 10;
const MAX_CONVERSATION_SEARCH_LIMIT: usize = 20;

fn clamp_conversation_search_limit(limit: Option<usize>) -> usize {
    limit
        .unwrap_or(DEFAULT_CONVERSATION_SEARCH_LIMIT)
        .clamp(1, MAX_CONVERSATION_SEARCH_LIMIT)
}

async fn retrieval_status(
    State(state): State<AppState>,
) -> Json<phoenix_db::retrieval::ReconciliationStatus> {
    Json(state.message_retriever.reconciliation_status())
}

fn require_retrieval_ready(
    status: phoenix_db::retrieval::ReconciliationStatus,
) -> Result<(), AppError> {
    if let Some(message) = status.unavailable_message() {
        let error_type = if matches!(
            status,
            phoenix_db::retrieval::ReconciliationStatus::Failed { .. }
        ) {
            "conversation_search_failed"
        } else {
            "conversation_search_warming"
        };
        return Err(AppError::TypedBadRequest {
            message: message.to_string(),
            error_type: error_type.to_string(),
        });
    }
    Ok(())
}

async fn search_conversations(
    State(state): State<AppState>,
    Query(query): Query<ConversationSearchQuery>,
) -> Result<Json<ConversationSearchResponse>, AppError> {
    let q = query.q.trim();
    if q.is_empty() {
        return Ok(Json(ConversationSearchResponse { hits: Vec::new() }));
    }
    require_retrieval_ready(state.message_retriever.reconciliation_status())?;
    let limit = clamp_conversation_search_limit(query.limit);
    let hits = state
        .message_retriever
        .retrieve(RetrievalRequest::palette_conversation_search(q, limit))
        .await
        .map_err(|e| AppError::Internal(format!("search failed: {e}")))?;
    let eligible_ids = state
        .db
        .list_conversation_search_ids()
        .await
        .map_err(|e| AppError::Internal(format!("search freshness scope failed: {e}")))?;
    let fresh = state
        .message_retriever
        .is_fresh_for(&eligible_ids)
        .await
        .map_err(|e| AppError::Internal(format!("search freshness check failed: {e}")))?;
    if !fresh {
        return Err(AppError::TypedBadRequest {
            message: "the global message index is catching up; try the search again".to_string(),
            error_type: "conversation_search_warming".to_string(),
        });
    }
    let conversation_ids: Vec<String> =
        hits.iter().map(|hit| hit.conversation_id.clone()).collect();
    let metadata = state
        .db
        .get_conversation_search_metadata(&conversation_ids)
        .await
        .map_err(|e| AppError::Internal(format!("search metadata lookup failed: {e}")))?;
    let message_ids: Vec<String> = hits.iter().map(|hit| hit.message_id.clone()).collect();
    let visible_message_ids = state
        .db
        .visible_retrieval_message_ids(&message_ids)
        .await
        .map_err(|e| AppError::Internal(format!("search visibility lookup failed: {e}")))?;
    let current_generations = state
        .db
        .conversation_transcript_generations(&conversation_ids)
        .await
        .map_err(|e| AppError::Internal(format!("search generation lookup failed: {e}")))?;
    let hits = hits
        .into_iter()
        .filter_map(|hit| {
            if !visible_message_ids.contains(&hit.message_id) {
                tracing::debug!(
                    conversation_id = %hit.conversation_id,
                    message_id = %hit.message_id,
                    "conversation search hit omitted because its source message is hidden"
                );
                return None;
            }
            if current_generations.get(&hit.conversation_id)
                != Some(&(hit.transcript_generation, hit.message_count))
            {
                tracing::debug!(
                    conversation_id = %hit.conversation_id,
                    message_id = %hit.message_id,
                    "conversation search hit omitted because its transcript changed"
                );
                return None;
            }
            if let Some(metadata) = metadata.get(&hit.conversation_id) {
                Some(super::types::ConversationSearchHit {
                    conversation_id: hit.conversation_id,
                    slug: metadata.slug.clone(),
                    archived: metadata.archived,
                    message_id: hit.message_id,
                    message_type: hit.message_type.to_string(),
                    created_at: hit.created_at.to_rfc3339(),
                    snippet: hit.snippet,
                    score: hit.score,
                })
            } else {
                tracing::warn!(
                    conversation_id = %hit.conversation_id,
                    message_id = %hit.message_id,
                    "conversation search hit omitted because conversation metadata was missing"
                );
                None
            }
        })
        .collect();
    Ok(Json(ConversationSearchResponse { hits }))
}

// ============================================================
// Notification Settings (REQ-NOTIF-006, REQ-NOTIF-009)
// ============================================================

async fn get_notification_settings(
    State(state): State<AppState>,
) -> Result<Json<NotificationSettings>, AppError> {
    let settings = state
        .db
        .get_notification_settings()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(settings))
}

async fn update_notification_settings(
    State(state): State<AppState>,
    Json(req): Json<NotificationSettingsRequest>,
) -> Result<Json<NotificationSettings>, AppError> {
    let settings: NotificationSettings = req.into();
    state
        .db
        .set_notification_settings(&settings)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(settings))
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct LlmLanguageSettingResponse {
    /// Current global default language for new conversations.
    language: String,
    /// All values the client may choose between.
    available: Vec<String>,
    /// Metadata and prompt templates for every built-in language.
    languages: Vec<crate::llm_language::LlmLanguageCatalogEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct LlmLanguageSettingRequest {
    language: String,
}

async fn get_coordinator_language(
    State(state): State<AppState>,
) -> Result<Json<LlmLanguageSettingResponse>, AppError> {
    let id = state
        .db
        .coordinator_conversation_id()
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
        .ok_or_else(|| AppError::NotFound("Coordinator has not been created".into()))?;
    let conversation = state
        .db
        .get_conversation(&id)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?;
    Ok(Json(llm_language_setting_response(
        conversation.llm_language,
    )))
}

// REQ-LL-003
async fn update_coordinator_language(
    State(state): State<AppState>,
    Json(req): Json<LlmLanguageSettingRequest>,
) -> Result<Json<LlmLanguageSettingResponse>, AppError> {
    let language = crate::llm_language::LlmLanguage::parse(&req.language)
        .ok_or_else(|| AppError::BadRequest("Unknown Ember language".into()))?;
    let id = state
        .db
        .coordinator_conversation_id()
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
        .ok_or_else(|| AppError::NotFound("Coordinator has not been created".into()))?;
    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission = admission.lock().await;
    if !state
        .runtime
        .change_idle_coordinator_language(&id, language)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
    {
        return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
            "Ember must be idle to change language. Wait for it to finish starting or working, or stop it, then try again.",
            "coordinator_language_busy",
        ))));
    }
    Ok(Json(llm_language_setting_response(language)))
}

fn llm_language_setting_response(
    lang: crate::llm_language::LlmLanguage,
) -> LlmLanguageSettingResponse {
    LlmLanguageSettingResponse {
        language: lang.as_str().to_string(),
        available: crate::llm_language::LlmLanguage::ALL
            .iter()
            .map(|l| l.as_str().to_string())
            .collect(),
        languages: crate::llm_language::language_catalog(),
    }
}

async fn get_llm_language_setting(
    State(state): State<AppState>,
) -> Result<Json<LlmLanguageSettingResponse>, AppError> {
    let lang = state
        .db
        .get_default_llm_language()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(llm_language_setting_response(lang)))
}

async fn update_llm_language_setting(
    State(state): State<AppState>,
    Json(req): Json<LlmLanguageSettingRequest>,
) -> Result<Json<LlmLanguageSettingResponse>, AppError> {
    let lang = crate::llm_language::LlmLanguage::parse(&req.language).ok_or_else(|| {
        let allowed: Vec<&str> = crate::llm_language::LlmLanguage::ALL
            .iter()
            .map(|l| l.as_str())
            .collect();
        AppError::BadRequest(format!(
            "invalid `language` field: {:?} (allowed: {})",
            req.language,
            allowed.join(", "),
        ))
    })?;
    state
        .db
        .set_default_llm_language(lang)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(llm_language_setting_response(lang)))
}

// ============================================================
// Projects (REQ-PROJ-014)
// ============================================================

async fn list_projects(State(state): State<AppState>) -> Result<Json<Value>, AppError> {
    let projects = state
        .db
        .list_projects()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    Ok(Json(
        serde_json::to_value(projects).unwrap_or(Value::Array(vec![])),
    ))
}

const MAX_ATTACHMENT_SIZE_BYTES: usize = 10 * 1024 * 1024;
const MAX_TOTAL_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
const MAX_MULTIPART_BODY_BYTES: usize = 30 * 1024 * 1024;
const MAX_ATTACHMENTS_PER_MESSAGE: usize = 10;
const ATTACHMENT_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn attachment_root() -> PathBuf {
    phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect().attachments_dir()
}

async fn referenced_attachment_paths(db: &crate::db::Database) -> Result<HashSet<PathBuf>, String> {
    let file_rows = sqlx::query(
        "SELECT stored_path FROM message_files
         UNION
         SELECT stored_path FROM steering_message_files
         UNION
         SELECT f.stored_path
         FROM durable_turn_submitted_files f
         JOIN durable_turns t ON t.turn_id = f.turn_id
         WHERE t.terminal_kind IS NULL AND t.canonical_message_id IS NULL
         UNION
         SELECT f.stored_path
         FROM durable_turn_delivery_files f
         JOIN durable_turns t ON t.turn_id = f.turn_id
         WHERE t.terminal_kind IS NULL AND t.canonical_message_id IS NULL
         UNION
         SELECT f.stored_path
         FROM conversation_creation_job_files f
         JOIN conversation_creation_jobs j ON j.id = f.job_id
         WHERE j.status IN ('accepted', 'claimed', 'retry_scheduled', 'cancelling', 'cancelled', 'deletion_pending', 'failed')",
    )
    .fetch_all(db.pool())
    .await
    .map_err(|e| format!("failed to read attachment references: {e}"))?;

    let mut paths = HashSet::new();
    for row in file_rows {
        if let Ok(stored_path) = row.try_get::<String, _>("stored_path") {
            paths.insert(PathBuf::from(stored_path));
        }
    }
    Ok(paths)
}

fn discover_expired_attachment_candidates_blocking(
    root: &std::path::Path,
    cutoff: SystemTime,
    referenced: &HashSet<PathBuf>,
    candidates: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    if !root.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if metadata.is_dir() {
            discover_expired_attachment_candidates_blocking(&path, cutoff, referenced, candidates)?;
        } else if metadata.modified().is_ok_and(|modified| modified < cutoff)
            && !referenced.contains(&path)
        {
            candidates.push(path);
        }
    }
    Ok(())
}

async fn cleanup_expired_attachments(
    db: &crate::db::Database,
    runtime: &crate::runtime::RuntimeManager,
) {
    let root = attachment_root();
    let referenced = match referenced_attachment_paths(db).await {
        Ok(paths) => paths,
        Err(e) => {
            tracing::warn!(error = %e, "failed to read attachment references; skipping TTL attachment sweep");
            return;
        }
    };
    let cutoff = SystemTime::now()
        .checked_sub(ATTACHMENT_TTL)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let discovery = tokio::task::spawn_blocking(move || {
        let mut candidates = Vec::new();
        discover_expired_attachment_candidates_blocking(
            &root,
            cutoff,
            &referenced,
            &mut candidates,
        )?;
        Ok::<_, std::io::Error>(candidates)
    })
    .await;
    let candidates = match discovery {
        Ok(Ok(candidates)) => candidates,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "failed to discover expired attachments");
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, "attachment discovery task failed");
            return;
        }
    };
    for path in candidates {
        let Ok(_admitted) = runtime.acquire_local_authority_pass() else {
            return;
        };
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "failed to delete expired attachment");
            }
        }
    }
}

pub(super) fn start_attachment_cleanup_task(
    db: crate::db::Database,
    runtime: Arc<crate::runtime::RuntimeManager>,
) {
    tokio::spawn(async move {
        loop {
            cleanup_expired_attachments(&db, &runtime).await;
            if runtime.fatal_local_authority_is_latched() {
                return;
            }
            phoenix_time::timer::sleep(Duration::from_secs(24 * 60 * 60)).await;
        }
    });
}

async fn delete_conversation_attachments_at_root(root: PathBuf, conversation_id: &str) {
    let path = root.join(conversation_id);
    match tokio::fs::remove_dir_all(&path).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(conversation_id, path = %path.display(), error = %e, "failed to delete conversation attachments");
        }
    }
}

async fn delete_conversation_attachments(conversation_id: &str) {
    delete_conversation_attachments_at_root(attachment_root(), conversation_id).await;
}

async fn delete_files(paths: &[String]) {
    for path in paths {
        match tokio::fs::remove_file(path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(path, error = %e, "failed to delete uploaded attachment after rejected create request");
            }
        }
    }
}

fn sanitize_attachment_name(name: &str) -> String {
    let basename = FsPath::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment");
    let sanitized: String = basename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches('.').trim_matches('_');
    if trimmed.is_empty() {
        "attachment".to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn validate_attachment_file(name: &str, media_type: &str, size: usize) -> Result<(), AppError> {
    if size == 0 {
        return Err(AppError::BadRequest(format!(
            "Attachment '{name}' is empty"
        )));
    }
    if size > MAX_ATTACHMENT_SIZE_BYTES {
        return Err(AppError::BadRequest(format!(
            "Attachment '{name}' exceeds the 10 MB per-file limit"
        )));
    }
    if media_type.starts_with("image/") {
        return Err(AppError::BadRequest(
            "Image files must use the image attachment channel".to_string(),
        ));
    }
    Ok(())
}

pub(crate) async fn validate_submitted_attachments(
    conversation_id: &str,
    files: &[crate::api::types::FileAttachment],
) -> Result<Vec<phoenix_core::domain::db_schema::FileAttachment>, AppError> {
    validate_submitted_attachments_at_root(&attachment_root(), conversation_id, files).await
}

pub(crate) async fn validate_continuation_attachments(
    db: &crate::db::Database,
    conversation_id: &str,
    files: &[crate::api::types::FileAttachment],
) -> Result<Vec<phoenix_core::domain::db_schema::FileAttachment>, AppError> {
    validate_continuation_attachments_at_root(db, &attachment_root(), conversation_id, files).await
}

async fn validate_continuation_attachments_at_root(
    db: &crate::db::Database,
    root: &std::path::Path,
    conversation_id: &str,
    files: &[crate::api::types::FileAttachment],
) -> Result<Vec<phoenix_core::domain::db_schema::FileAttachment>, AppError> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let root_id = db
        .chain_root_of(conversation_id)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
        .ok_or_else(|| AppError::BadRequest("Conversation does not exist".to_string()))?;
    let members = db
        .chain_members_forward(&root_id)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?;
    let current = members
        .iter()
        .position(|member| member == conversation_id)
        .ok_or_else(|| {
            AppError::BadRequest("Conversation is not in its continuation chain".to_string())
        })?;
    validate_submitted_attachments_at_roots(root, &members[..=current], files).await
}

async fn validate_submitted_attachments_at_root(
    root: &std::path::Path,
    conversation_id: &str,
    files: &[crate::api::types::FileAttachment],
) -> Result<Vec<phoenix_core::domain::db_schema::FileAttachment>, AppError> {
    validate_submitted_attachments_at_roots(root, &[conversation_id.to_string()], files).await
}

async fn validate_submitted_attachments_at_roots(
    root: &std::path::Path,
    conversation_ids: &[String],
    files: &[crate::api::types::FileAttachment],
) -> Result<Vec<phoenix_core::domain::db_schema::FileAttachment>, AppError> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    if files.len() > MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(AppError::BadRequest(format!(
            "A message can include at most {MAX_ATTACHMENTS_PER_MESSAGE} files"
        )));
    }
    let mut canonical_dirs = Vec::new();
    for id in conversation_ids {
        match tokio::fs::canonicalize(root.join(id)).await {
            Ok(dir) => canonical_dirs.push(dir),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(AppError::Internal(format!(
                    "Cannot read attachment directory: {error}"
                )));
            }
        }
    }
    if canonical_dirs.is_empty() {
        return Err(AppError::BadRequest(
            "Attachment directory does not exist".to_string(),
        ));
    }
    let mut total_bytes = 0usize;
    let mut validated = Vec::with_capacity(files.len());
    for file in files {
        let size = usize::try_from(file.size_bytes)
            .map_err(|_| AppError::BadRequest("Attachment size is invalid".to_string()))?;
        validate_attachment_file(&file.original_name, &file.media_type, size)?;
        total_bytes = total_bytes.saturating_add(size);
        if total_bytes > MAX_TOTAL_ATTACHMENT_BYTES {
            return Err(AppError::BadRequest(
                "Attachments exceed the 25 MB total limit".to_string(),
            ));
        }
        let path = PathBuf::from(&file.stored_path);
        let canonical_path = tokio::fs::canonicalize(&path).await.map_err(|_| {
            AppError::BadRequest(format!("Attachment '{}' is missing", file.original_name))
        })?;
        if !canonical_dirs
            .iter()
            .any(|dir| canonical_path.starts_with(dir))
        {
            return Err(AppError::BadRequest(format!(
                "Attachment '{}' does not belong to this conversation",
                file.original_name
            )));
        }
        let metadata = tokio::fs::metadata(&canonical_path).await.map_err(|_| {
            AppError::BadRequest(format!("Attachment '{}' is missing", file.original_name))
        })?;
        if !metadata.is_file() || metadata.len() != file.size_bytes {
            return Err(AppError::BadRequest(format!(
                "Attachment '{}' metadata does not match stored file",
                file.original_name
            )));
        }
        validated.push(file.clone().into());
    }
    Ok(validated)
}

async fn make_attachment_dir_private(dir: &std::path::Path) -> Result<(), AppError> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to create attachment directory: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o700);
        tokio::fs::set_permissions(dir, perms).await.map_err(|e| {
            AppError::Internal(format!("Failed to secure attachment directory: {e}"))
        })?;
    }
    Ok(())
}

async fn write_attachment_file_private(
    path: &std::path::Path,
    bytes: &[u8],
) -> Result<(), AppError> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to create attachment: {e}")))?;
    file.write_all(bytes)
        .await
        .map_err(|e| AppError::Internal(format!("Failed to write attachment: {e}")))?;
    // Dropping a tokio File does NOT flush its internal buffer — buffered
    // bytes can land after a subsequent read observes the file (empty reads
    // on slow runners; a size mismatch in validate_attachments racing a
    // fresh upload).
    file.flush()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to flush attachment: {e}")))?;
    Ok(())
}

async fn store_attachment_bytes(
    conversation_id: &str,
    original_name: String,
    media_type: String,
    bytes: axum::body::Bytes,
) -> Result<crate::api::types::FileAttachment, AppError> {
    validate_attachment_file(&original_name, &media_type, bytes.len())?;
    let dir = attachment_root().join(conversation_id);
    make_attachment_dir_private(&dir).await?;
    let filename = format!(
        "{}-{}",
        uuid::Uuid::new_v4(),
        sanitize_attachment_name(&original_name)
    );
    let path = dir.join(filename);
    write_attachment_file_private(&path, &bytes).await?;
    Ok(crate::api::types::FileAttachment {
        original_name,
        media_type,
        size_bytes: bytes.len() as u64,
        stored_path: path.to_string_lossy().into_owned(),
    })
}

struct RawAttachmentPart {
    original_name: String,
    media_type: String,
    bytes: axum::body::Bytes,
}

async fn read_multipart_create_parts(
    mut multipart: Multipart,
) -> Result<(CreateConversationRequest, Vec<RawAttachmentPart>), AppError> {
    let mut metadata: Option<CreateConversationRequest> = None;
    let mut files = Vec::new();
    let mut total_bytes = 0usize;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("Invalid multipart payload: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "metadata" {
            let bytes = field
                .bytes()
                .await
                .map_err(|e| AppError::BadRequest(format!("Invalid metadata part: {e}")))?;
            metadata =
                Some(serde_json::from_slice(&bytes).map_err(|e| {
                    AppError::BadRequest(format!("Invalid metadata JSON part: {e}"))
                })?);
            continue;
        }
        if name != "files" {
            tracing::debug!(part = %name, "ignoring unexpected multipart field");
            continue;
        }
        if files.len() >= MAX_ATTACHMENTS_PER_MESSAGE {
            return Err(AppError::BadRequest(format!(
                "A message can include at most {MAX_ATTACHMENTS_PER_MESSAGE} files"
            )));
        }
        let original_name = field
            .file_name()
            .map_or_else(|| "attachment".to_string(), ToString::to_string);
        let media_type = field.content_type().map_or_else(
            || "application/octet-stream".to_string(),
            ToString::to_string,
        );
        let bytes = field
            .bytes()
            .await
            .map_err(|e| AppError::BadRequest(format!("Invalid file part: {e}")))?;
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_TOTAL_ATTACHMENT_BYTES {
            return Err(AppError::BadRequest(
                "Attachments exceed the 25 MB total limit".to_string(),
            ));
        }
        validate_attachment_file(&original_name, &media_type, bytes.len())?;
        files.push(RawAttachmentPart {
            original_name,
            media_type,
            bytes,
        });
    }

    let metadata = metadata.ok_or_else(|| {
        AppError::BadRequest("Multipart create requires a metadata JSON part".to_string())
    })?;
    Ok((metadata, files))
}

async fn read_multipart_attachments(
    conversation_id: &str,
    mut multipart: Multipart,
) -> Result<
    (
        Option<CreateConversationRequest>,
        Vec<crate::api::types::FileAttachment>,
    ),
    AppError,
> {
    let mut metadata: Option<CreateConversationRequest> = None;
    let mut files = Vec::new();
    let mut total_bytes = 0usize;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("Invalid multipart payload: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "metadata" {
            let bytes = field
                .bytes()
                .await
                .map_err(|e| AppError::BadRequest(format!("Invalid metadata part: {e}")))?;
            metadata =
                Some(serde_json::from_slice(&bytes).map_err(|e| {
                    AppError::BadRequest(format!("Invalid metadata JSON part: {e}"))
                })?);
            continue;
        }

        if name != "files" {
            tracing::debug!(part = %name, "ignoring unexpected multipart field");
            continue;
        }

        if files.len() >= MAX_ATTACHMENTS_PER_MESSAGE {
            return Err(AppError::BadRequest(format!(
                "A message can include at most {MAX_ATTACHMENTS_PER_MESSAGE} files"
            )));
        }
        let original_name = field
            .file_name()
            .map_or_else(|| "attachment".to_string(), ToString::to_string);
        let media_type = field.content_type().map_or_else(
            || "application/octet-stream".to_string(),
            ToString::to_string,
        );
        let bytes = field
            .bytes()
            .await
            .map_err(|e| AppError::BadRequest(format!("Invalid file part: {e}")))?;
        total_bytes = total_bytes.saturating_add(bytes.len());
        if total_bytes > MAX_TOTAL_ATTACHMENT_BYTES {
            return Err(AppError::BadRequest(
                "Attachments exceed the 25 MB total limit".to_string(),
            ));
        }
        files
            .push(store_attachment_bytes(conversation_id, original_name, media_type, bytes).await?);
    }

    Ok((metadata, files))
}

// ============================================================
// Conversation Creation (REQ-API-002)
// ============================================================

async fn cancel_product_conversation_creation(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
) -> Result<Json<SuccessResponse>, AppError> {
    let _authority = state
        .runtime
        .acquire_local_authority_pass()
        .map_err(|()| AppError::Internal("local authority is closed".to_string()))?;
    if !state
        .db
        .cancel_product_creation(&request_id, phoenix_time::utc_now())
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
    {
        return Err(AppError::NotFound(
            "pending product creation not found".to_string(),
        ));
    }
    state.runtime.kick_creation_worker();
    Ok(Json(SuccessResponse { success: true }))
}

async fn retry_product_conversation_delivery(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let _authority = state
        .runtime
        .acquire_local_authority_pass()
        .map_err(|()| AppError::Internal("local authority is closed".to_string()))?;
    let retried = state
        .db
        .retry_failed_product_creation_delivery_with_managed(
            &request_id,
            crate::runtime::managed_projects_enabled(),
        )
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?;
    if !retried {
        return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
            "product creation delivery is not awaiting explicit retry",
            "delivery_not_retryable",
        ))));
    }
    state.runtime.kick_creation_worker();
    Ok(Json(serde_json::json!({ "accepted": true })))
}

async fn get_creation_managed_association(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
) -> Result<Json<Value>, AppError> {
    let (policy, enrolled): (Option<String>, bool) = sqlx::query_as(
        "SELECT p.git_policy, EXISTS(SELECT 1 FROM managed_project_members m WHERE m.request_id=j.request_id) FROM product_creation_jobs j \
         LEFT JOIN product_creation_projects p ON p.request_id = j.request_id \
         WHERE j.request_id = ?1",
    )
    .bind(&request_id)
    .fetch_optional(state.db.pool())
    .await
    .map_err(|error| AppError::Internal(error.to_string()))?
    .ok_or_else(|| AppError::NotFound("product creation request not found".to_string()))?;
    let destination = creation_recovery_destination(
        policy.as_deref(),
        enrolled,
        crate::runtime::managed_projects_enabled(),
    );
    Ok(Json(serde_json::json!({ "destination": destination })))
}

fn creation_recovery_destination(
    policy: Option<&str>,
    enrolled: bool,
    enabled: bool,
) -> &'static str {
    match policy {
        None => "ordinary",
        Some("managed" | "direct") if enrolled && enabled => "managed",
        Some(_) => "unsupported_project",
    }
}

async fn get_product_conversation_creation(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
) -> Result<Json<super::types::ProductConversationCreationStatusResponse>, AppError> {
    let read = state
        .db
        .read_public_product_creation_status(&request_id)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
        .ok_or_else(|| AppError::NotFound("product creation request not found".to_string()))?;
    let job = read.job;
    let route = match read.publication {
        Some(crate::db::ProductCreationPublicationRead::Historical { conversation_id }) => {
            return Ok(Json(
                super::types::ProductConversationCreationStatusResponse::HistoricalPublished {
                    request_id: job.request_id,
                    product_conversation_id: job.product_conversation_id.to_string(),
                    transcript_row_id: conversation_id,
                },
            ));
        }
        Some(crate::db::ProductCreationPublicationRead::Available { aggregate, .. })
            if job.status == "published" =>
        {
            Some(super::product_conversations::canonical_route(&aggregate))
        }
        _ => None,
    };
    let delivery_retryable = if job.status == "delivery_failed" {
        state
            .db
            .product_creation_delivery_retryable_with_managed(
                &request_id,
                crate::runtime::managed_projects_enabled(),
            )
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?
    } else {
        false
    };
    product_creation_status_response(
        job,
        delivery_retryable,
        route,
        read.has_supplied_preparation,
    )
    .map(Json)
}

pub(crate) fn product_creation_status_response(
    job: crate::db::ProductCreationJobRecord,
    delivery_retryable: bool,
    canonical_route: Option<String>,
    has_supplied_preparation: bool,
) -> Result<super::types::ProductConversationCreationStatusResponse, AppError> {
    use super::types::{
        ProductConversationCreationFailureStatus as Failure,
        ProductConversationCreationPendingStatus as Pending,
        ProductConversationCreationStatusResponse as Response,
    };

    let pending = match job.status.as_str() {
        "accepted" => Some(Pending::Accepted),
        "claimed" => Some(Pending::Claimed),
        "retry_scheduled" => Some(Pending::RetryScheduled),
        "cancelling" => Some(Pending::Cancelling),
        "deletion_pending" => Some(Pending::DeletionPending),
        "delivery_pending" => Some(Pending::DeliveryPending),
        _ => None,
    };
    if let Some(status) = pending {
        return Ok(Response::Pending {
            request_id: job.request_id,
            product_conversation_id: job.product_conversation_id.to_string(),
            status,
            provisioning_stage: job.provisioning_stage,
            stage_updated_at: job.stage_updated_at.to_rfc3339(),
            retry_at: job
                .retry_at
                .or(job.delivery_retry_at)
                .map(|at| at.to_rfc3339()),
            allowed_actions: super::product_conversations::creation_allowed_actions_for_job(
                &job.status,
                delivery_retryable,
                has_supplied_preparation,
            ),
        });
    }
    if job.status == "published" {
        let product_id = job.published_product_id.ok_or_else(|| {
            AppError::Internal("published creation missing product identity".to_string())
        })?;
        if product_id != job.product_conversation_id {
            return Err(AppError::Internal(
                "published creation product identity mismatch".to_string(),
            ));
        }
        let transcript_row_id = job.published_conversation_id.ok_or_else(|| {
            AppError::Internal("published creation missing transcript identity".to_string())
        })?;
        return Ok(Response::Published {
            request_id: job.request_id,
            canonical_route: canonical_route.ok_or_else(|| {
                AppError::Internal("published creation missing canonical route".to_string())
            })?,
            product_conversation_id: product_id.to_string(),
            transcript_row_id,
        });
    }
    let allowed_actions = super::product_conversations::creation_allowed_actions_for_job(
        &job.status,
        delivery_retryable,
        has_supplied_preparation,
    );
    if job.status == "cancelled" {
        return Ok(Response::Cancelled {
            request_id: job.request_id,
            product_conversation_id: job.product_conversation_id.to_string(),
            provisioning_stage: job.provisioning_stage,
            stage_updated_at: job.stage_updated_at.to_rfc3339(),
            error: job.last_error,
            allowed_actions,
        });
    }
    let status = match job.status.as_str() {
        "failed" => Failure::Failed,
        "cleanup_ambiguous" => Failure::CleanupAmbiguous,
        "delivery_failed" => Failure::DeliveryFailed,
        other => {
            return Err(AppError::Internal(format!(
                "unknown product creation status: {other}"
            )));
        }
    };
    Ok(Response::Failed {
        request_id: job.request_id,
        product_conversation_id: job.product_conversation_id.to_string(),
        status,
        provisioning_stage: job.provisioning_stage,
        stage_updated_at: job.stage_updated_at.to_rfc3339(),
        error: job.last_error,
        allowed_actions,
    })
}

async fn delete_product_conversation_creation(
    State(state): State<AppState>,
    Path(request_id): Path<String>,
) -> Result<Json<SuccessResponse>, AppError> {
    let _authority = state
        .runtime
        .acquire_local_authority_pass()
        .map_err(|()| AppError::Internal("local authority is closed".to_string()))?;
    if !state
        .db
        .request_product_creation_deletion(&request_id, phoenix_time::utc_now())
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
    {
        if let Some(job) = state
            .db
            .get_product_creation_job(&request_id)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?
        {
            let message = if job.deletion_requested_at.is_some() {
                "Deletion is already in progress or requires manual recovery."
            } else {
                "Deletion is blocked for this creation. Check its current status and recovery details. If a creation or cleanup effect is in progress, retry after it completes; retained Project physical evidence requires manual investigation."
            };
            return Err(AppError::BadRequest(message.to_string()));
        }
        return Err(AppError::NotFound(
            "pending product creation not found".to_string(),
        ));
    }
    state.runtime.kick_creation_worker();
    Ok(Json(SuccessResponse { success: true }))
}

async fn create_product_conversation(
    State(state): State<AppState>,
    Json(req): Json<CreateProductConversationRequest>,
) -> Result<(StatusCode, Json<ProductConversationCreateAcceptedResponse>), AppError> {
    let accepted = crate::conversation_actions::accept_create(
        &state.runtime,
        req,
        crate::conversation_actions::CreateSource::UserApi,
    )
    .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(ProductConversationCreateAcceptedResponse {
            request_id: accepted.request_id,
            product_conversation_id: accepted.product_conversation_id.to_string(),
        }),
    ))
}

#[cfg(test)]
mod product_creation_acceptance_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn recovery_destination_requires_enrollment_and_enabled_projects() {
        assert_eq!(
            creation_recovery_destination(None, false, false),
            "ordinary"
        );
        for policy in ["managed", "direct"] {
            assert_eq!(
                creation_recovery_destination(Some(policy), true, true),
                "managed"
            );
            assert_eq!(
                creation_recovery_destination(Some(policy), false, true),
                "unsupported_project"
            );
            assert_eq!(
                creation_recovery_destination(Some(policy), true, false),
                "unsupported_project"
            );
        }
        assert_eq!(
            creation_recovery_destination(Some("private"), true, true),
            "unsupported_project"
        );
    }

    fn request_body(request_id: &str, cwd: &str) -> Value {
        serde_json::json!({
            "request_id": request_id,
            "cwd": cwd,
            "model": "claude-sonnet-5-5",
            "objective": "inspect the repository"
        })
    }

    async fn post_creation(app: &Router, body: &Value) -> axum::response::Response {
        app.clone()
            .oneshot(
                Request::post("/api/product-conversations/new")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn json_body(response: axum::response::Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn blocked_repository_lock_does_not_delay_acceptance_or_replay() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let repo = tempfile::tempdir().unwrap();
        crate::git_ops::run_git(repo.path(), &["init", "--quiet"]).unwrap();
        let _lock =
            crate::runtime::creation_worker::RepositoryMutationLock::acquire(repo.path()).unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let body = request_body(&request_id, repo.path().to_str().unwrap());
        let app = create_router(state.clone());
        let first = phoenix_time::timer::timeout(
            std::time::Duration::from_secs(2),
            post_creation(&app, &body),
        )
        .await
        .expect("acceptance must not wait for repository provisioning");
        assert_eq!(first.status(), StatusCode::ACCEPTED);
        let receipt = json_body(first).await;
        assert_eq!(receipt["request_id"], request_id);
        assert_eq!(receipt.as_object().unwrap().len(), 2);
        let replay = post_creation(&app, &body).await;
        assert_eq!(replay.status(), StatusCode::ACCEPTED);
        assert_eq!(json_body(replay).await, receipt);
        let job = state
            .db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.status, "accepted");
        assert_eq!(
            receipt["product_conversation_id"],
            job.product_conversation_id.to_string()
        );
        assert!(job.published_conversation_id.is_none());
        let mut conflict = body.clone();
        conflict["objective"] = serde_json::json!("different intent");
        assert_eq!(
            post_creation(&app, &conflict).await.status(),
            StatusCode::CONFLICT
        );
    }

    #[tokio::test]
    async fn refused_creation_delete_is_not_reported_as_missing() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let directory = tempfile::tempdir().unwrap();
        let app = create_router(state.clone());
        let request_id = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            post_creation(
                &app,
                &request_body(&request_id, directory.path().to_str().unwrap())
            )
            .await
            .status(),
            StatusCode::ACCEPTED
        );
        assert!(state
            .db
            .request_product_creation_deletion(&request_id, phoenix_time::utc_now())
            .await
            .unwrap());
        let response = app
            .clone()
            .oneshot(
                Request::delete(format!("/api/product-conversations/creation/{request_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(response)
            .await
            .to_string()
            .contains("Deletion is already in progress"));
        assert!(state
            .db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .is_some());
        let missing = app
            .oneshot(
                Request::delete("/api/product-conversations/creation/missing")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn admitted_cleanup_delete_reports_blocker_without_hiding_creation() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let directory = tempfile::tempdir().unwrap();
        let app = create_router(state.clone());
        let request_id = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            post_creation(
                &app,
                &request_body(&request_id, directory.path().to_str().unwrap())
            )
            .await
            .status(),
            StatusCode::ACCEPTED
        );
        let now = phoenix_time::utc_now();
        let claimed = state
            .db
            .claim_product_creation(
                &request_id,
                "worker",
                "claim",
                now,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(state
            .db
            .reserve_product_creation_resource(
                "admitted-api-reservation",
                &request_id,
                &claimed.claim,
                "/repo",
                "/resource",
                now
            )
            .await
            .unwrap());
        assert!(state
            .db
            .cancel_product_creation(&request_id, now)
            .await
            .unwrap());
        let cleanup = state
            .db
            .claim_next_product_creation_cleanup(
                "cleaner",
                "cleanup",
                now,
                chrono::Duration::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(state
            .db
            .admit_product_creation_cleanup_effect(&cleanup, &cleanup.reservations[0], "effect")
            .await
            .unwrap());
        let response = app
            .oneshot(
                Request::delete(format!("/api/product-conversations/creation/{request_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(json_body(response)
            .await
            .to_string()
            .contains("Deletion is blocked"));
        let retained = state
            .db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.status, "cancelling");
        assert_eq!(retained.claim_generation, cleanup.claim.generation);
        assert!(state
            .db
            .admitted_product_creation_cleanup_evidence(
                &cleanup,
                &cleanup.reservations[0],
                "effect"
            )
            .await
            .unwrap()
            .is_some());
    }

    #[tokio::test]
    async fn replay_preserves_default_language_but_rejects_explicit_language_change() {
        use phoenix_core::llm_language::LlmLanguage;

        for language in [LlmLanguage::Caveman, LlmLanguage::Adhd] {
            let state = hard_delete_cascade_tests::make_test_state().await;
            state.db.set_default_llm_language(language).await.unwrap();
            let directory = tempfile::tempdir().unwrap();
            let app = create_router(state.clone());
            let request_id = uuid::Uuid::new_v4().to_string();
            let body = request_body(&request_id, directory.path().to_str().unwrap());
            let first = post_creation(&app, &body).await;
            assert_eq!(first.status(), StatusCode::ACCEPTED);
            let receipt = json_body(first).await;

            state
                .db
                .set_default_llm_language(LlmLanguage::PhoenixNative)
                .await
                .unwrap();
            let replay = post_creation(&app, &body).await;
            assert_eq!(replay.status(), StatusCode::ACCEPTED);
            assert_eq!(json_body(replay).await, receipt);

            let mut explicit = body;
            explicit["llm_language"] = serde_json::json!(language.as_str());
            let same_language = post_creation(&app, &explicit).await;
            assert_eq!(same_language.status(), StatusCode::ACCEPTED);
            assert_eq!(json_body(same_language).await, receipt);

            explicit["llm_language"] = serde_json::json!("phoenix-native");
            let conflict = post_creation(&app, &explicit).await;
            assert_eq!(conflict.status(), StatusCode::CONFLICT);
            assert_eq!(
                json_body(conflict).await["error_type"],
                "product_creation_request_conflict"
            );
            let job = state
                .db
                .get_product_creation_job(&request_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.intent.llm_language, language);
        }
    }

    #[tokio::test]
    async fn model_is_optional_for_product_creation() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let directory = tempfile::tempdir().unwrap();
        let app = create_router(state.clone());
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut body = request_body(&request_id, directory.path().to_str().unwrap());
        body.as_object_mut().unwrap().remove("model");
        let response = post_creation(&app, &body).await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let job = state
            .db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            job.intent.model,
            Some(state.llm_registry.default_model_id())
        );
    }

    #[tokio::test]
    async fn status_projection_covers_all_durable_states_without_premature_routes() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let directory = tempfile::tempdir().unwrap();
        let app = create_router(state.clone());
        let request_id = uuid::Uuid::new_v4().to_string();
        let response = post_creation(
            &app,
            &request_body(&request_id, directory.path().to_str().unwrap()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let job = state
            .db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .unwrap();
        for (kind, statuses) in [
            (
                "pending",
                &[
                    "accepted",
                    "claimed",
                    "retry_scheduled",
                    "cancelling",
                    "deletion_pending",
                    "delivery_pending",
                ][..],
            ),
            (
                "failed",
                &["failed", "cleanup_ambiguous", "delivery_failed"][..],
            ),
        ] {
            for status in statuses {
                let mut projected_job = job.clone();
                projected_job.status = (*status).to_string();
                projected_job.last_error = Some("provisioning stopped".to_string());
                let retained = serde_json::to_value(
                    product_creation_status_response(projected_job.clone(), false, None, true)
                        .unwrap(),
                )
                .unwrap();
                assert!(!retained["allowed_actions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|action| action == "delete"));
                let projected = serde_json::to_value(
                    product_creation_status_response(projected_job, false, None, false).unwrap(),
                )
                .unwrap();
                assert_eq!(projected["kind"], kind);
                assert_eq!(projected["status"], *status);
                assert_eq!(projected["request_id"], request_id);
                assert_eq!(projected["provisioning_stage"], "validate_intent");
                assert!(projected["stage_updated_at"].as_str().is_some());
                assert!(projected.get("canonical_route").is_none());
                assert!(projected.get("transcript_row_id").is_none());
                let expected_actions: &[&str] = match *status {
                    "accepted" | "claimed" | "retry_scheduled" => &["cancel", "delete"],
                    "cancelling" | "cleanup_ambiguous" => &["delete"],
                    "failed" => &["delete", "start_over"],
                    "delivery_pending" => &["cancel"],
                    "deletion_pending" | "delivery_failed" => &[],
                    _ => unreachable!(),
                };
                assert_eq!(
                    projected["allowed_actions"],
                    serde_json::json!(expected_actions),
                    "{status}"
                );
                if kind == "failed" {
                    assert_eq!(projected["error"], "provisioning stopped");
                }
            }
        }
        let mut retryable = job.clone();
        retryable.status = "delivery_failed".to_string();
        let projected = serde_json::to_value(
            product_creation_status_response(retryable, true, None, false).unwrap(),
        )
        .unwrap();
        assert_eq!(projected["kind"], "failed");
        assert_eq!(projected["status"], "delivery_failed");
        assert_eq!(
            projected["allowed_actions"],
            serde_json::json!(["retry_delivery"])
        );
        assert!(projected.get("canonical_route").is_none());
        assert!(projected.get("transcript_row_id").is_none());
        let mut unknown = job;
        unknown.status = "unknown".to_string();
        assert!(product_creation_status_response(unknown, false, None, false).is_err());
    }

    #[tokio::test]
    async fn exact_request_get_is_pending_or_recovery_and_unknown_is_not_found() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let directory = tempfile::tempdir().unwrap();
        let app = create_router(state.clone());
        let request_id = uuid::Uuid::new_v4().to_string();
        let other_id = uuid::Uuid::new_v4().to_string();
        for id in [&request_id, &other_id] {
            assert_eq!(
                post_creation(&app, &request_body(id, directory.path().to_str().unwrap()))
                    .await
                    .status(),
                StatusCode::ACCEPTED
            );
        }
        let uri = format!("/api/product-conversations/creation/{request_id}");
        let get = |uri: String| {
            app.clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        };
        let response = get(uri.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let pending = json_body(response).await;
        assert_eq!(pending["request_id"], request_id);
        assert_eq!(pending["kind"], "pending");
        assert_eq!(pending["status"], "accepted");
        assert!(pending.get("canonical_route").is_none());
        state
            .db
            .cancel_product_creation(&request_id, phoenix_time::utc_now())
            .await
            .unwrap();
        let cancelling = json_body(get(uri).await.unwrap()).await;
        assert_eq!(cancelling["request_id"], request_id);
        assert_eq!(cancelling["kind"], "pending");
        assert_eq!(cancelling["status"], "cancelling");
        let other = json_body(
            get(format!("/api/product-conversations/creation/{other_id}"))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(other["request_id"], other_id);
        assert_eq!(other["status"], "accepted");
        let job = state
            .db
            .get_product_creation_job(&request_id)
            .await
            .unwrap()
            .unwrap();
        let mut cancelled = job.clone();
        cancelled.status = "cancelled".to_string();
        let recovery = serde_json::to_value(
            product_creation_status_response(cancelled, false, None, false).unwrap(),
        )
        .unwrap();
        assert_eq!(recovery["kind"], "cancelled");
        assert_eq!(
            recovery["allowed_actions"],
            serde_json::json!(["delete", "start_over"])
        );
        assert!(recovery.get("transcript_row_id").is_none());
        let mut published = job;
        published.status = "published".to_string();
        assert!(product_creation_status_response(published.clone(), false, None, false).is_err());
        published.published_product_id = Some(published.product_conversation_id.clone());
        published.published_conversation_id = Some("canonical-transcript".to_string());
        let ready = serde_json::to_value(
            product_creation_status_response(
                published,
                false,
                Some("/c/readable-name".to_string()),
                false,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(ready["kind"], "published");
        assert_eq!(ready["transcript_row_id"], "canonical-transcript");
        assert_eq!(ready["canonical_route"], "/c/readable-name");
        assert_eq!(
            get("/api/product-conversations/creation/unknown-request".to_string())
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }

    mod product_conversation_create_tests {
        use super::*;
        use crate::db::{ContinueOutcome, ProductCreationProvisioningStage as Stage};
        use phoenix_core::domain::db_schema::ConvMode;
        use phoenix_core::domain::sm_state::ConvState;
        use phoenix_core::work_scope::{
            AuthorityKind, EnvironmentContext, RuntimeRole, WorkScopeId,
        };

        async fn get_creation(app: &Router, request_id: &str) -> axum::response::Response {
            app.clone()
                .oneshot(
                    Request::get(format!("/api/product-conversations/creation/{request_id}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
        }

        async fn publish_accepted(state: &AppState, request_id: &str) -> String {
            let job = state
                .db
                .get_product_creation_job(request_id)
                .await
                .unwrap()
                .unwrap();
            let claimed = state
                .db
                .claim_product_creation(
                    request_id,
                    "public-history-fixture",
                    "public-history-claim",
                    phoenix_time::utc_now(),
                    chrono::Duration::minutes(5),
                )
                .await
                .unwrap()
                .unwrap();
            for stage in [
                Stage::ResolveRepository,
                Stage::ResolveStartingPin,
                Stage::MaterializeWorktree,
                Stage::FinalizeAttachments,
                Stage::CommitMetadata,
            ] {
                assert!(state
                    .db
                    .advance_product_creation_provisioning_stage(request_id, &claimed.claim, stage)
                    .await
                    .unwrap());
            }
            let original = format!("published-{request_id}");
            let template = format!("template-{request_id}");
            let mut conversation = state
                .db
                .create_conversation(&template, &template, &job.intent.cwd, true, None, None)
                .await
                .unwrap();
            state.db.delete_conversation(&template).await.unwrap();
            conversation.id = original.clone();
            conversation.slug = Some(original.clone());
            conversation.product_conversation_id = job.product_conversation_id;
            conversation.cwd = job.intent.cwd.clone();
            conversation.model = job.intent.model.clone();
            conversation.effort = job.intent.effort;
            conversation.llm_language = job.intent.llm_language;
            conversation.conv_mode = ConvMode::Direct;
            conversation.runtime_role = RuntimeRole::User;
            conversation.attached_work_scope_id = Some(WorkScopeId::new());
            assert!(state
                .db
                .publish_product_creation_atomically(&crate::db::ProductCreationPublishInput {
                    request_id: request_id.to_string(),
                    claim: claimed.claim.clone(),
                    conversation,
                    authority_kind: AuthorityKind::Work,
                    environment: EnvironmentContext::UnownedCwd {
                        cwd: job.intent.cwd,
                    },
                    git_publication: None,
                })
                .await
                .unwrap());
            complete_delivery(state, request_id, claimed.claim).await;
            original
        }

        async fn complete_delivery(
            state: &AppState,
            request_id: &str,
            claim: crate::db::ProductCreationClaim,
        ) {
            let delivery = crate::db::ClaimedProductCreationJob {
                claim,
                job: state
                    .db
                    .get_product_creation_job(request_id)
                    .await
                    .unwrap()
                    .unwrap(),
            };
            let fingerprint = format!("product-create:{request_id}");
            let entry = phoenix_core::domain::sm_event::SteerEntry {
                text: delivery.job.intent.objective.clone(),
                origin: delivery.job.intent.origin.input_origin(),
                message_id: request_id.to_string(),
                llm_text: None,
                images: Vec::new(),
                files: Vec::new(),
                user_agent: None,
                skill_invocation: None,
            };
            state
                .db
                .append_product_creation_steering_entry(&delivery, &entry, &fingerprint)
                .await
                .unwrap();
            assert!(state
                .db
                .complete_product_creation_delivery(
                    request_id,
                    &delivery.claim,
                    &crate::db::SteeringAcceptanceFingerprint::Exact(fingerprint),
                    &delivery.job.intent.live_intent().unwrap(),
                )
                .await
                .unwrap());
        }

        async fn assert_historical(
            app: &Router,
            request_id: &str,
            product_id: &Value,
            original: &str,
        ) {
            let response = get_creation(app, request_id).await;
            assert_eq!(response.status(), StatusCode::OK);
            let status = json_body(response).await;
            assert_eq!(status["kind"], "historical_published", "{status}");
            assert_eq!(status["request_id"], request_id);
            assert_eq!(&status["product_conversation_id"], product_id);
            assert_eq!(status["transcript_row_id"], original);
            assert!(status.get("canonical_route").is_none(), "{status}");
            assert!(status.get("allowed_actions").is_none(), "{status}");
            assert!(status.get("status").is_none(), "{status}");
            assert_eq!(status.as_object().unwrap().len(), 4, "{status}");
        }

        #[tokio::test]
        async fn public_get_retains_original_historical_creation_with_successor_and_after_last_deletion(
        ) {
            let state = hard_delete_cascade_tests::make_test_state().await;
            let directory = tempfile::tempdir().unwrap();
            let app = create_router(state.clone());
            let request_id = uuid::Uuid::new_v4().to_string();
            let accepted = post_creation(
                &app,
                &request_body(&request_id, directory.path().to_str().unwrap()),
            )
            .await;
            assert_eq!(accepted.status(), StatusCode::ACCEPTED);
            let receipt = json_body(accepted).await;
            let original = publish_accepted(&state, &request_id).await;
            let live_response = get_creation(&app, &request_id).await;
            assert_eq!(live_response.status(), StatusCode::OK);
            let live = json_body(live_response).await;
            assert_eq!(live["kind"], "published", "{live}");
            assert_eq!(live["request_id"], request_id);
            assert_eq!(
                live["product_conversation_id"],
                receipt["product_conversation_id"]
            );
            assert_eq!(live["transcript_row_id"], original);
            assert!(live["canonical_route"].as_str().is_some());
            assert!(live.get("allowed_actions").is_none());

            state
                .db
                .update_conversation_state(
                    &original,
                    &ConvState::ContextExhausted {
                        summary: "exhausted".to_string(),
                    },
                )
                .await
                .unwrap();
            let successor = match state.db.continue_conversation(&original).await.unwrap() {
                ContinueOutcome::Created(successor) => successor,
                other => panic!("expected successor, got {other:?}"),
            };
            assert_eq!(
                successor.product_conversation_id.to_string(),
                receipt["product_conversation_id"]
            );
            state.db.delete_conversation(&original).await.unwrap();
            assert_eq!(
                state.db.get_conversation(&successor.id).await.unwrap().id,
                successor.id
            );
            assert_historical(
                &app,
                &request_id,
                &receipt["product_conversation_id"],
                &original,
            )
            .await;

            state.db.delete_conversation(&successor.id).await.unwrap();
            assert_historical(
                &app,
                &request_id,
                &receipt["product_conversation_id"],
                &original,
            )
            .await;
            assert_eq!(
                get_creation(&app, "never-accepted").await.status(),
                StatusCode::NOT_FOUND
            );
        }
    }
}

async fn list_recent_management_roots(
    State(state): State<AppState>,
) -> Result<Json<RecentManagementRootSuggestionsResponse>, AppError> {
    let suggestions = state
        .db
        .recent_distinct_management_roots(20)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
        .into_iter()
        .filter(|path| std::path::Path::new(path).is_dir())
        .take(20)
        .map(|path| RecentManagementRootSuggestion { path })
        .collect();
    Ok(Json(RecentManagementRootSuggestionsResponse {
        suggestions,
    }))
}

async fn create_conversation(
    State(state): State<AppState>,
    Json(req): Json<CreateConversationRequest>,
) -> Result<Json<ConversationResponse>, AppError> {
    create_conversation_with_id(state, req, Vec::new()).await
}

async fn create_conversation_with_id(
    state: AppState,
    req: CreateConversationRequest,
    raw_files: Vec<RawAttachmentPart>,
) -> Result<Json<ConversationResponse>, AppError> {
    Box::pin(create_conversation_with_id_inner(state, req, raw_files)).await
}

#[allow(clippy::too_many_lines)]
async fn create_conversation_with_id_inner(
    state: AppState,
    mut req: CreateConversationRequest,
    raw_files: Vec<RawAttachmentPart>,
) -> Result<Json<ConversationResponse>, AppError> {
    let _owner = state.runtime.acquire_local_authority_pass().map_err(|()| {
        AppError::Internal("runtime admission closed after fatal local authority loss".to_string())
    })?;
    let id = match req.conversation_id.as_deref() {
        Some(conversation_id) => {
            uuid::Uuid::parse_str(conversation_id).map_err(|_| {
                AppError::BadRequest("conversation_id must be a valid UUID".to_string())
            })?;
            conversation_id.to_string()
        }
        None => uuid::Uuid::new_v4().to_string(),
    };
    // REQ-SEED-001: seeded conversations may be created empty so the UI can
    // hydrate the input area with a draft and let the user review before
    // sending. For unseeded creates the text is still required.
    let is_seeded = req.seed_parent_id.is_some() || req.seed_label.is_some();
    let has_file_content = !req.files.is_empty() || !raw_files.is_empty();
    if !is_seeded && req.text.trim().is_empty() && req.images.is_empty() && !has_file_content {
        return Err(AppError::BadRequest(
            "Message text cannot be empty".to_string(),
        ));
    }

    if req.message_id.trim().is_empty() {
        return Err(AppError::BadRequest(
            "message_id must not be empty".to_string(),
        ));
    }

    if let Ok(conv) = state.runtime.db().get_conversation(&id).await {
        if let Some(existing_job) = state
            .runtime
            .db()
            .get_conversation_creation_job_for_conversation(&id)
            .await
            .ok()
            .flatten()
        {
            let is_same_create =
                existing_job.message_id.as_deref() == Some(req.message_id.as_str());
            if !is_same_create {
                return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                    "conversation_id already belongs to an existing conversation",
                    "conversation_id_exists",
                ))));
            }
            tracing::info!(conversation_id = %id, "Create request hit existing conversation id");
            let mut conversation_json = conversation_to_json(&state, &conv, None).await;
            inject_creation_job_state_fields(&state, &conv, &mut conversation_json).await;
            state.runtime.kick_creation_worker();
            return Ok(Json(ConversationResponse {
                conversation: conversation_json,
            }));
        }
        return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
            "conversation_id already belongs to an existing conversation",
            "conversation_id_exists",
        ))));
    }

    if let Ok(Some(existing_job)) = state
        .runtime
        .db()
        .get_conversation_creation_job_for_message(&req.message_id)
        .await
    {
        if let Ok(conv) = state
            .runtime
            .db()
            .get_conversation(&existing_job.conversation_id)
            .await
        {
            tracing::info!(message_id = %req.message_id, "Create request hit existing creation job message id");
            let mut conversation_json = conversation_to_json(&state, &conv, None).await;
            inject_creation_job_state_fields(&state, &conv, &mut conversation_json).await;
            state.runtime.kick_creation_worker();
            return Ok(Json(ConversationResponse {
                conversation: conversation_json,
            }));
        }
    }

    if state
        .db
        .message_exists(&req.message_id)
        .await
        .unwrap_or(false)
    {
        tracing::info!(
            message_id = %req.message_id,
            "Duplicate create request detected, returning existing conversation"
        );
        if let Ok(msg) = state.db.get_message_by_id(&req.message_id).await {
            if let Ok(conv) = state
                .runtime
                .db()
                .get_conversation(&msg.conversation_id)
                .await
            {
                return Ok(Json(ConversationResponse {
                    conversation: conversation_to_json(&state, &conv, None).await,
                }));
            }
        }
    }

    if let Some(mode) = req.mode.as_deref().filter(|mode| *mode != "direct") {
        return Err(AppError::BadRequest(format!(
            "Mode '{mode}' was removed. Omit it, or start a conversation from New."
        )));
    }

    if state.llm_registry.get(&req.model).is_none() {
        let available = state.llm_registry.available_models().join(", ");
        return Err(AppError::BadRequest(format!(
            "Model '{}' is not available. Available models: {available}",
            req.model
        )));
    }
    let selected_model = req.model.clone();
    let selected_access_plan = match req.access_plan.as_deref() {
        Some(requested) => Some(
            crate::conversation_actions::resolve_requested_access_plan(
                &state.llm_registry,
                &selected_model,
                Some(requested),
            )
            .map_err(AppError::BadRequest)?,
        ),
        None => state.llm_registry.default_plan_for(&selected_model),
    };
    if let Some(effort) = req.effort {
        let supported = match &selected_access_plan {
            Some(plan) => state.llm_registry.supports_effort_for_route(
                &phoenix_llm::RouteId::new(selected_model.clone(), plan.clone()),
                effort,
            ),
            None => state.llm_registry.supports_effort(&selected_model, effort),
        };
        if !supported {
            return Err(AppError::BadRequest(format!(
                "Effort '{effort}' is not supported by model '{selected_model}'"
            )));
        }
    }

    let persisted_prompt_text = req.text.clone();

    let short_id: String = id.chars().take(8).collect();
    let slug = format!("conv-{short_id}");
    let conv_mode = crate::db::ConvMode::Direct;
    let effective_cwd = req.cwd.clone();
    let desired_base_branch = req.base_branch.as_deref();
    let shell_model = selected_model.clone();
    let intent_model = Some(req.model.clone());
    // New conversations are pinned to the current global default LLM language.
    // Once set, this conversation (and all its chain continuations / sub-agents)
    // stays in that language even if the global default later changes.
    //
    // A DB read failure here would silently flip every new conversation back
    // to phoenix-native, hiding a partially-migrated or otherwise unhealthy
    // settings table. Log at warn so operators see it, then fall back —
    // refusing to create the conversation over a *preference* read is too
    // strong a coupling.
    let default_language = match state.runtime.db().get_default_llm_language().await {
        Ok(lang) => lang,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "Failed to read default LLM language from app_settings; falling back to default. \
                 Check that migration 010 ran and app_settings is readable."
            );
            crate::llm_language::LlmLanguage::default()
        }
    };
    let mut stored_file_paths = Vec::new();
    for raw_file in raw_files {
        match store_attachment_bytes(
            &id,
            raw_file.original_name,
            raw_file.media_type,
            raw_file.bytes,
        )
        .await
        {
            Ok(file) => {
                stored_file_paths.push(file.stored_path.clone());
                req.files.push(file);
            }
            Err(e) => {
                delete_files(&stored_file_paths).await;
                return Err(e);
            }
        }
    }
    let validated_files = match validate_submitted_attachments(&id, &req.files).await {
        Ok(files) => files,
        Err(error) => {
            delete_files(&stored_file_paths).await;
            return Err(error);
        }
    };

    let intent = crate::db::ConversationCreationIntent {
        access_plan: selected_access_plan.map(|plan| plan.as_str().to_owned()),
        cwd: effective_cwd.clone(),
        model: intent_model,
        effort: req.effort,
        text: persisted_prompt_text,
        expansion_preflighted: false,
        llm_text: None,
        skill_invocation: None,
        message_id: req.message_id.clone(),
        images: req
            .images
            .iter()
            .cloned()
            .map(|img| ImageData {
                data: img.data,
                media_type: img.media_type,
            })
            .collect(),
        files: validated_files,
        mode: None,
        base_branch: req.base_branch.clone(),
        checkout_ref: req.checkout_ref.clone(),
        seed_parent_id: req.seed_parent_id.clone(),
        seed_label: req.seed_label.clone(),
        approved_task: None,
    };
    let job_id = uuid::Uuid::new_v4().to_string();
    let creation_job = crate::db::InsertConversationCreationJob {
        id: job_id.clone(),
        conversation_id: id.clone(),
        message_id: Some(req.message_id.clone()),
        intent,
    };

    let conversation = match state
        .runtime
        .db()
        .create_conversation_with_creation_job(
            &id,
            &slug,
            &effective_cwd,
            true,
            Some(shell_model.as_str()),
            &conv_mode,
            desired_base_branch,
            req.seed_parent_id.as_deref(),
            req.seed_label.as_deref(),
            default_language,
            &creation_job,
        )
        .await
    {
        Ok(conversation) => conversation,
        Err(crate::db::DbError::Sqlx(sqlx::Error::Database(db_err)))
            if db_err.code().as_deref() == Some("2067") =>
        {
            delete_files(&stored_file_paths).await;
            if let Ok(Some(existing_job)) = state
                .runtime
                .db()
                .get_conversation_creation_job_for_message(&req.message_id)
                .await
            {
                let existing_conversation = state
                    .runtime
                    .db()
                    .get_conversation(&existing_job.conversation_id)
                    .await
                    .map_err(|e| AppError::Internal(e.to_string()))?;
                let mut conversation_json =
                    conversation_to_json(&state, &existing_conversation, None).await;
                inject_creation_job_state_fields(
                    &state,
                    &existing_conversation,
                    &mut conversation_json,
                )
                .await;
                state.runtime.kick_creation_worker();
                return Ok(Json(ConversationResponse {
                    conversation: conversation_json,
                }));
            }
            return Err(AppError::Internal(
                "failed to create conversation shell".to_string(),
            ));
        }
        Err(crate::db::DbError::ConversationAlreadyExists(_)) => {
            delete_files(&stored_file_paths).await;
            let existing_conversation = state
                .runtime
                .db()
                .get_conversation(&id)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            let existing_job = state
                .runtime
                .db()
                .get_conversation_creation_job_for_conversation(&id)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            let is_same_create = existing_job
                .as_ref()
                .and_then(|job| job.message_id.as_deref())
                == Some(req.message_id.as_str());
            if is_same_create {
                let mut conversation_json =
                    conversation_to_json(&state, &existing_conversation, None).await;
                inject_creation_job_state_fields(
                    &state,
                    &existing_conversation,
                    &mut conversation_json,
                )
                .await;
                state.runtime.kick_creation_worker();
                return Ok(Json(ConversationResponse {
                    conversation: conversation_json,
                }));
            }
            return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                "conversation_id already belongs to an existing conversation",
                "conversation_id_exists",
            ))));
        }
        Err(e) => {
            delete_files(&stored_file_paths).await;
            return Err(AppError::Internal(e.to_string()));
        }
    };

    state.runtime.kick_creation_worker();

    let mut conversation_json = conversation_to_json(&state, &conversation, None).await;
    inject_creation_job_state_fields(&state, &conversation, &mut conversation_json).await;
    Ok(Json(ConversationResponse {
        conversation: conversation_json,
    }))
}

#[allow(clippy::too_many_lines)]
async fn create_conversation_with_attachments(
    State(state): State<AppState>,
    multipart: Multipart,
) -> Result<Json<ConversationResponse>, AppError> {
    let (req, raw_files) = read_multipart_create_parts(multipart).await?;
    create_conversation_with_id(state, req, raw_files).await
}

// ============================================================
// Conversation Retrieval (REQ-API-003)
// ============================================================

#[derive(Debug, Deserialize)]
struct GetConversationQuery {
    after_sequence: Option<i64>,
}

#[derive(Debug, Deserialize, Default, Clone)]
struct StreamConversationQuery {
    after_event_sequence: Option<i64>,
    #[allow(dead_code)]
    after_sequence: Option<i64>,
    transcript_generation: Option<i64>,
    open_id: Option<uuid::Uuid>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "outcome", rename_all = "lowercase")]
enum ConversationOpenPhases {
    Connected {
        native_open_ms: Option<f64>,
        init_received_ms: f64,
        handler_ms: f64,
    },
    Error {
        native_open_ms: Option<f64>,
        init_received_ms: Option<f64>,
        #[expect(
            dead_code,
            reason = "presence enforces JSON null during deserialization"
        )]
        handler_ms: MustBeNull,
    },
    Canceled {
        native_open_ms: Option<f64>,
        init_received_ms: Option<f64>,
        #[expect(
            dead_code,
            reason = "presence enforces JSON null during deserialization"
        )]
        handler_ms: MustBeNull,
    },
}

#[derive(Debug, Deserialize)]
struct MustBeNull;

impl ConversationOpenPhases {
    fn values(&self) -> (&'static str, Option<f64>, Option<f64>, Option<f64>) {
        match self {
            Self::Connected {
                native_open_ms,
                init_received_ms,
                handler_ms,
            } => (
                "connected",
                *native_open_ms,
                Some(*init_received_ms),
                Some(*handler_ms),
            ),
            Self::Error {
                native_open_ms,
                init_received_ms,
                handler_ms: _,
            } => ("error", *native_open_ms, *init_received_ms, None),
            Self::Canceled {
                native_open_ms,
                init_received_ms,
                handler_ms: _,
            } => ("canceled", *native_open_ms, *init_received_ms, None),
        }
    }
}

#[derive(Debug, Deserialize)]
enum NetworkEffectiveType {
    #[serde(rename = "slow-2g")]
    Slow2g,
    #[serde(rename = "2g")]
    TwoG,
    #[serde(rename = "3g")]
    ThreeG,
    #[serde(rename = "4g")]
    FourG,
}

impl NetworkEffectiveType {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Slow2g => "slow-2g",
            Self::TwoG => "2g",
            Self::ThreeG => "3g",
            Self::FourG => "4g",
        }
    }
}

#[derive(Debug, Deserialize)]
struct ConversationOpenTelemetry {
    open_id: uuid::Uuid,
    #[serde(flatten)]
    phases: ConversationOpenPhases,
    total_ms: f64,
    retry_attempt: u32,
    visible: bool,
    effective_type: Option<NetworkEffectiveType>,
}

impl ConversationOpenTelemetry {
    fn has_valid_bounds(&self) -> bool {
        const MAX_DURATION_MS: f64 = 300_000.0;
        const MAX_RETRY_ATTEMPT: u32 = 10_000;
        let valid_duration =
            |value: f64| value.is_finite() && (0.0..=MAX_DURATION_MS).contains(&value);
        let (_, native_open_ms, init_received_ms, handler_ms) = self.phases.values();
        let phase_order_valid = match &self.phases {
            ConversationOpenPhases::Connected {
                init_received_ms,
                handler_ms,
                ..
            } => {
                *init_received_ms <= self.total_ms
                    && native_open_ms.is_none_or(|value| value <= *init_received_ms)
                    && (*init_received_ms + *handler_ms - self.total_ms).abs() <= 0.2
            }
            ConversationOpenPhases::Error {
                init_received_ms, ..
            }
            | ConversationOpenPhases::Canceled {
                init_received_ms, ..
            } => init_received_ms.is_none_or(|init| {
                init <= self.total_ms && native_open_ms.is_none_or(|native| native <= init)
            }),
        };
        native_open_ms.is_none_or(|value| valid_duration(value) && value <= self.total_ms)
            && init_received_ms.is_none_or(valid_duration)
            && handler_ms.is_none_or(valid_duration)
            && valid_duration(self.total_ms)
            && self.retry_attempt <= MAX_RETRY_ATTEMPT
            && phase_order_valid
    }
}

#[cfg(test)]
mod conversation_open_telemetry_tests {
    use super::ConversationOpenTelemetry;

    #[test]
    fn product_conversation_open_requires_bounded_ordered_phases() {
        let valid = serde_json::json!({
            "open_id": "550e8400-e29b-41d4-a716-446655440000",
            "snapshot_received_ms": 10.0,
            "store_ready_ms": 12.0,
            "first_paint_ms": 16.0,
            "total_ms": 17.0,
            "visible": true
        });
        assert!(
            serde_json::from_value::<super::ProductConversationOpenTelemetry>(valid.clone())
                .unwrap()
                .has_valid_bounds()
        );
        let mut hidden = valid.clone();
        hidden["first_paint_ms"] = serde_json::Value::Null;
        hidden["visible"] = serde_json::json!(false);
        assert!(
            serde_json::from_value::<super::ProductConversationOpenTelemetry>(hidden)
                .unwrap()
                .has_valid_bounds()
        );
        for (field, value) in [
            ("store_ready_ms", serde_json::json!(9.0)),
            ("first_paint_ms", serde_json::json!(11.0)),
            ("total_ms", serde_json::json!(15.0)),
            ("total_ms", serde_json::json!(11.0)),
            ("visible", serde_json::json!(false)),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(
                !serde_json::from_value::<super::ProductConversationOpenTelemetry>(invalid)
                    .unwrap()
                    .has_valid_bounds()
            );
        }
    }

    #[test]
    fn rejects_unknown_network_effective_types() {
        let report = r#"{
            "open_id":"550e8400-e29b-41d4-a716-446655440000",
            "outcome":"connected",
            "native_open_ms":1.0,
            "init_received_ms":2.0,
            "handler_ms":1.0,
            "total_ms":3.0,
            "retry_attempt":0,
            "visible":true,
            "effective_type":"content-bearing-value"
        }"#;
        assert!(serde_json::from_str::<ConversationOpenTelemetry>(report).is_err());
    }

    #[test]
    fn connected_requires_completed_phase_timings() {
        let report = serde_json::json!({
            "open_id": "550e8400-e29b-41d4-a716-446655440000",
            "outcome": "connected",
            "native_open_ms": 1.0,
            "init_received_ms": null,
            "handler_ms": null,
            "total_ms": 3.0,
            "retry_attempt": 0,
            "visible": true,
            "effective_type": "4g"
        });
        assert!(serde_json::from_value::<ConversationOpenTelemetry>(report).is_err());
    }

    #[test]
    fn rejects_contradictory_phase_timings() {
        let base = serde_json::json!({
            "open_id": "550e8400-e29b-41d4-a716-446655440000",
            "outcome": "connected",
            "native_open_ms": 1.0,
            "init_received_ms": 2.0,
            "handler_ms": 1.0,
            "total_ms": 3.0,
            "retry_attempt": 0,
            "visible": true,
            "effective_type": "4g"
        });
        let mut impossible_total = base.clone();
        impossible_total["total_ms"] = serde_json::json!(1.0);
        assert!(
            !serde_json::from_value::<ConversationOpenTelemetry>(impossible_total)
                .unwrap()
                .has_valid_bounds()
        );

        let mut error_with_handler = base;
        error_with_handler["outcome"] = serde_json::json!("error");
        assert!(serde_json::from_value::<ConversationOpenTelemetry>(error_with_handler).is_err());
    }

    #[test]
    fn rejects_out_of_bounds_numbers() {
        let valid = serde_json::json!({
            "open_id": "550e8400-e29b-41d4-a716-446655440000",
            "outcome": "connected",
            "native_open_ms": 1.0,
            "init_received_ms": 2.0,
            "handler_ms": 1.0,
            "total_ms": 3.0,
            "retry_attempt": 0,
            "visible": true,
            "effective_type": "4g"
        });
        for (field, value) in [
            ("total_ms", serde_json::json!(-1)),
            ("total_ms", serde_json::json!(300_001)),
            ("retry_attempt", serde_json::json!(10_001)),
        ] {
            let mut report = valid.clone();
            report[field] = value;
            assert!(!serde_json::from_value::<ConversationOpenTelemetry>(report)
                .unwrap()
                .has_valid_bounds());
        }
    }
}

#[derive(Debug, Deserialize)]
struct ProductConversationOpenTelemetry {
    open_id: uuid::Uuid,
    snapshot_received_ms: f64,
    store_ready_ms: f64,
    first_paint_ms: Option<f64>,
    total_ms: f64,
    visible: bool,
}

impl ProductConversationOpenTelemetry {
    fn has_valid_bounds(&self) -> bool {
        const MAX_DURATION_MS: f64 = 300_000.0;
        let valid = |value: f64| value.is_finite() && (0.0..=MAX_DURATION_MS).contains(&value);
        valid(self.snapshot_received_ms)
            && valid(self.store_ready_ms)
            && self.first_paint_ms.is_none_or(valid)
            && valid(self.total_ms)
            && self.snapshot_received_ms <= self.store_ready_ms
            && self.store_ready_ms <= self.total_ms
            && (self.first_paint_ms.is_some() == self.visible)
            && self.first_paint_ms.is_none_or(|first_paint| {
                self.store_ready_ms <= first_paint && first_paint <= self.total_ms
            })
    }
}

async fn report_product_conversation_open(
    Json(report): Json<ProductConversationOpenTelemetry>,
) -> StatusCode {
    if !report.has_valid_bounds() {
        return StatusCode::BAD_REQUEST;
    }
    let span = tracing::info_span!(
        target: "phoenix_ide::otel",
        "browser.product_conversation_open",
        "open.id" = %report.open_id,
        "browser.snapshot_received_ms" = report.snapshot_received_ms,
        "browser.store_ready_ms" = report.store_ready_ms,
        "browser.first_paint_ms" = tracing::field::Empty,
        "browser.total_ms" = report.total_ms,
        "browser.visible" = report.visible,
    );
    if let Some(first_paint_ms) = report.first_paint_ms {
        span.record("browser.first_paint_ms", first_paint_ms);
    }
    let _entered = span.enter();
    StatusCode::NO_CONTENT
}

async fn report_conversation_open(Json(report): Json<ConversationOpenTelemetry>) -> StatusCode {
    if !report.has_valid_bounds() {
        return StatusCode::BAD_REQUEST;
    }
    let (outcome, native_open_ms, init_received_ms, handler_ms) = report.phases.values();
    let span = tracing::info_span!(
        target: "phoenix_ide::otel",
        "browser.conversation_open",
        "open.id" = %report.open_id,
        "browser.outcome" = outcome,
        "browser.native_open_ms" = native_open_ms,
        "browser.init_received_ms" = init_received_ms,
        "browser.handler_ms" = handler_ms,
        "browser.total_ms" = report.total_ms,
        "browser.retry_attempt" = report.retry_attempt,
        "browser.visible" = report.visible,
        "network.effective_type" = report.effective_type.as_ref().map(NetworkEffectiveType::as_str),
    );
    drop(span.enter());
    StatusCode::NO_CONTENT
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamDbMessageSelection {
    Latest,
    None,
}

type StreamTranscriptCoverage = crate::runtime::TranscriptCoverage;

const STREAM_LAST_SEQUENCE_READ_FAILED: &str = "stream_last_sequence_read_failed";

fn stream_last_sequence_read_failed(
    conversation_id: &str,
    error: impl std::fmt::Display,
) -> AppError {
    AppError::TypedInternal {
        message: format!(
            "failed to read last sequence id for conversation {conversation_id}: {error}"
        ),
        error_type: STREAM_LAST_SEQUENCE_READ_FAILED.to_string(),
    }
}

async fn get_stream_last_sequence_id(
    db: &crate::db::Database,
    conversation_id: &str,
) -> Result<i64, AppError> {
    db.get_last_sequence_id(conversation_id)
        .await
        .map_err(|e| stream_last_sequence_read_failed(conversation_id, e))
}

#[derive(Debug, Deserialize)]
struct LatestMessagesQuery {
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct MessageHistoryQuery {
    before_message_sequence: Option<i64>,
    after_message_sequence: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct MessageRangeQuery {
    start_message_sequence: i64,
    end_message_sequence: i64,
}

#[derive(Debug, Deserialize)]
struct AroundMessagesQuery {
    before: Option<i64>,
    after: Option<i64>,
}

const MAX_EXACT_MESSAGE_RANGE_SPAN: i64 = 10_000;
const DEFAULT_MESSAGE_HISTORY_LIMIT: i64 = 50;
const MAX_MESSAGE_HISTORY_LIMIT: i64 = 500;
const MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES: usize = 2_048;

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum DirectTurnCancellationKind {
    ExplicitStop,
    RuntimeInterruption,
    Unknown,
}

#[derive(Serialize)]
struct DirectTurnCancellationReceipt {
    transcript_id: String,
    turn_id: String,
    settled_generation: String,
    kind: DirectTurnCancellationKind,
}

async fn get_last_direct_turn_cancellation(
    State(state): State<AppState>,
    Path(id): Path<String>,
    axum::Extension(_owner): axum::Extension<super::auth::OwnerAuthenticated>,
) -> Result<impl IntoResponse, AppError> {
    use phoenix_workflow::CancellationSource;

    require_configured_owner_for_transcript(&state, &id).await?;
    let receipt = state
        .db
        .workflow_repository()
        .last_direct_turn_cancellation(&id)
        .await?
        .map(|settled| DirectTurnCancellationReceipt {
            transcript_id: settled.transcript_id,
            turn_id: settled.turn_id.0.to_string(),
            settled_generation: settled.settled_generation.to_string(),
            kind: match settled.source {
                Some(
                    CancellationSource::OwnerAuthenticatedStop
                    | CancellationSource::OwnerChannelStop,
                ) => DirectTurnCancellationKind::ExplicitStop,
                Some(CancellationSource::RuntimeToolCycleCap) => {
                    DirectTurnCancellationKind::RuntimeInterruption
                }
                None => DirectTurnCancellationKind::Unknown,
            },
        });
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(receipt),
    ))
}

async fn get_conversation(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<GetConversationQuery>,
) -> Result<Json<ConversationWithMessagesResponse>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    let db = state.runtime.db();
    let after_sequence = query.after_sequence;
    let stable = stable_transcript_read(db, &id, |db, id, _attempt| {
        Box::pin(async move {
            if let Some(after) = after_sequence {
                db.get_messages_after(id, after).await
            } else {
                db.get_messages(id).await
            }
            .map_err(|e| AppError::Internal(e.to_string()))
        })
    })
    .await?;
    let conversation = stable.conversation;
    let messages = stable.value;

    let enriched_msgs: Vec<super::wire::EnrichedMessage> =
        enrich_messages(&state.db, &messages).await;

    let context_window_size = messages
        .iter()
        .filter_map(|m| m.usage_data.as_ref())
        .next_back()
        .map_or(0, crate::db::UsageData::context_window_used);

    Ok(Json(ConversationWithMessagesResponse {
        conversation: conversation_to_json_with_seed(&state, &conversation, true).await?,
        messages: enriched_msgs,
        agent_working: conversation.is_agent_working(),
        presentation_mode: conv_presentation_mode(&conversation).to_string(),
        context_window_size,
    }))
}

fn validate_message_history_limit(
    name: &str,
    value: Option<i64>,
    default: i64,
) -> Result<i64, AppError> {
    let value = value.unwrap_or(default);
    if value <= 0 {
        return Err(AppError::BadRequest(format!(
            "{name} must be greater than 0"
        )));
    }
    Ok(value.min(MAX_MESSAGE_HISTORY_LIMIT))
}

const STABLE_TRANSCRIPT_READ_MAX_ATTEMPTS: usize = 3;

#[derive(Debug, Clone)]
struct StableTranscriptRead<T> {
    conversation: crate::db::Conversation,
    value: T,
    #[cfg(test)]
    attempts: usize,
}

#[cfg(test)]
type StableTranscriptReadTestHook = Box<dyn FnOnce(&str) -> bool>;

#[cfg(test)]
thread_local! {
    static STABLE_TRANSCRIPT_READ_TEST_HOOK: std::cell::RefCell<Option<StableTranscriptReadTestHook>> =
        std::cell::RefCell::new(None);
}

async fn stable_transcript_read<T, F>(
    db: &crate::db::Database,
    conversation_id: &str,
    mut read_value: F,
) -> Result<StableTranscriptRead<T>, AppError>
where
    F: for<'a> FnMut(&'a crate::db::Database, &'a str, usize) -> BoxFuture<'a, Result<T, AppError>>,
{
    for attempt in 1..=STABLE_TRANSCRIPT_READ_MAX_ATTEMPTS {
        let before = db.get_conversation(conversation_id).await?;
        let value = match read_value(db, conversation_id, attempt).await {
            Err(AppError::TranscriptSnapshotChanged) => {
                tracing::debug!(
                    conversation_id,
                    attempt,
                    "retrying changed opening snapshot"
                );
                continue;
            }
            result => result?,
        };
        bump_transcript_generation_for_test(db, conversation_id).await?;
        let after = db.get_conversation(conversation_id).await?;
        if before.transcript_generation == after.transcript_generation {
            return Ok(StableTranscriptRead {
                conversation: after,
                value,
                #[cfg(test)]
                attempts: attempt,
            });
        }
        tracing::debug!(
            conversation_id,
            attempt,
            before_generation = before.transcript_generation,
            after_generation = after.transcript_generation,
            "discarding transcript read because generation changed during response assembly"
        );
    }

    Err(AppError::Internal(format!(
        "conversation {conversation_id} transcript generation changed during {STABLE_TRANSCRIPT_READ_MAX_ATTEMPTS} read attempts"
    )))
}

#[cfg(test)]
async fn bump_transcript_generation_for_test(
    db: &crate::db::Database,
    conversation_id: &str,
) -> Result<(), AppError> {
    if STABLE_TRANSCRIPT_READ_TEST_HOOK
        .with(|hook| hook.borrow_mut().take())
        .is_some_and(|hook| hook(conversation_id))
    {
        sqlx::query(
            "UPDATE conversations
                 SET transcript_generation = transcript_generation + 1
                 WHERE id = ?1",
        )
        .bind(conversation_id)
        .execute(db.pool())
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    }
    Ok(())
}

#[cfg(not(test))]
#[allow(clippy::unused_async)]
async fn bump_transcript_generation_for_test(
    _db: &crate::db::Database,
    _conversation_id: &str,
) -> Result<(), AppError> {
    Ok(())
}

async fn build_message_slice_response(
    db: &crate::db::Database,
    messages: &[crate::db::Message],
    transcript_generation: i64,
    server_message_tail: Option<i64>,
    has_older_messages: bool,
) -> ConversationMessageSliceResponse {
    ConversationMessageSliceResponse {
        messages: enrich_messages(db, messages).await,
        tombstones: vec![],
        transcript_generation: Some(transcript_generation),
        server_message_tail,
        has_older_messages,
    }
}

async fn build_message_range_response(
    db: &crate::db::Database,
    messages: &[crate::db::Message],
    start_message_sequence: i64,
    end_message_sequence: i64,
    transcript_generation: i64,
    server_message_tail: Option<i64>,
) -> ConversationMessageRangeResponse {
    let present: std::collections::HashSet<i64> = messages.iter().map(|m| m.sequence_id).collect();
    let missing_sequences = (start_message_sequence..=end_message_sequence)
        .filter(|seq| !present.contains(seq))
        .collect();
    ConversationMessageRangeResponse {
        messages: enrich_messages(db, messages).await,
        missing_sequences,
        tombstones: vec![],
        transcript_generation: Some(transcript_generation),
        server_message_tail,
    }
}

async fn build_messages_around_response(
    db: &crate::db::Database,
    before: &[crate::db::Message],
    after: &[crate::db::Message],
    transcript_generation: i64,
    server_message_tail: Option<i64>,
) -> ConversationMessagesAroundResponse {
    ConversationMessagesAroundResponse {
        before: enrich_messages(db, before).await,
        after: enrich_messages(db, after).await,
        tombstones: vec![],
        transcript_generation: Some(transcript_generation),
        server_message_tail,
    }
}

fn message_is_non_empty_system(message: &crate::db::Message) -> bool {
    matches!(
        (&message.message_type, &message.content),
        (crate::db::MessageType::System, crate::db::MessageContent::System(content))
            if !content.text.trim().is_empty()
    )
}

fn stable_render_unit_start_index(
    messages: &[crate::db::Message],
    target_sequence: i64,
    reached_transcript_start: bool,
) -> Option<usize> {
    let target_index = messages
        .iter()
        .position(|message| message.sequence_id == target_sequence)?;
    let target = &messages[target_index];
    if matches!(
        target.message_type,
        crate::db::MessageType::User | crate::db::MessageType::Skill
    ) {
        return Some(target_index);
    }

    let reset_index = messages[..target_index].iter().rposition(|message| {
        matches!(
            message.message_type,
            crate::db::MessageType::User | crate::db::MessageType::Skill
        )
    });
    if reset_index.is_none() && !reached_transcript_start {
        return None;
    }
    let segment_start = reset_index.map_or(0, |index| index + 1);
    let segment = &messages[segment_start..=target_index];
    if let Some(agent_offset) = segment
        .iter()
        .position(|message| matches!(message.message_type, crate::db::MessageType::Agent))
    {
        return Some(segment_start + agent_offset);
    }
    if let Some(system_offset) = segment.iter().position(message_is_non_empty_system) {
        return Some(segment_start + system_offset);
    }
    reset_index.or(Some(segment_start))
}

const RENDER_UNIT_BACKFILL_CHUNK_SIZE: i64 = 64;

fn render_unit_alignment_ceiling_error() -> AppError {
    AppError::TypedBadRequest {
        message: format!(
            "Aligned message slice exceeds the server response ceiling of {MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES} messages"
        ),
        error_type: "message_slice_render_unit_ceiling_exceeded".to_string(),
    }
}

async fn align_slice_start_to_render_unit(
    db: &crate::db::Database,
    conversation_id: &str,
    messages: &mut Vec<crate::db::Message>,
) -> Result<(), AppError> {
    let Some(first) = messages.first() else {
        return Ok(());
    };
    let target_sequence = first.sequence_id;
    if matches!(
        first.message_type,
        crate::db::MessageType::User | crate::db::MessageType::Skill
    ) {
        return Ok(());
    }

    if messages.len() > MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES {
        return Err(render_unit_alignment_ceiling_error());
    }

    let mut before_sequence = first.sequence_id;
    let mut intervening = Vec::new();
    let mut remaining_prefix_budget = MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES - messages.len();
    while remaining_prefix_budget > 0 {
        let fetch_limit = RENDER_UNIT_BACKFILL_CHUNK_SIZE.min(
            i64::try_from(remaining_prefix_budget)
                .map_err(|_| AppError::Internal("render-unit ceiling exceeds i64".to_string()))?,
        );
        let previous = db
            .get_messages_before(conversation_id, before_sequence, fetch_limit)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if previous.is_empty() {
            intervening.append(messages);
            let boundary_index =
                stable_render_unit_start_index(&intervening, target_sequence, true).unwrap_or(0);
            *messages = intervening.split_off(boundary_index);
            return Ok(());
        }
        remaining_prefix_budget -= previous.len();
        let oldest_sequence = previous[0].sequence_id;

        let mut candidate = previous;
        candidate.append(&mut intervening);
        candidate.append(messages);

        if let Some(boundary_index) =
            stable_render_unit_start_index(&candidate, target_sequence, false)
        {
            let aligned = candidate.split_off(boundary_index);
            *messages = aligned;
            return Ok(());
        }

        let mut older_intervening = candidate;
        older_intervening.append(&mut intervening);
        intervening = older_intervening;
        before_sequence = oldest_sequence;
    }

    let has_uncollected_older = if intervening.is_empty() {
        has_messages_before(db, conversation_id, messages).await?
    } else {
        has_messages_before(db, conversation_id, &intervening).await?
    };
    if has_uncollected_older {
        return Err(render_unit_alignment_ceiling_error());
    }

    intervening.append(messages);
    let boundary_index =
        stable_render_unit_start_index(&intervening, target_sequence, true).unwrap_or(0);
    *messages = intervening.split_off(boundary_index);
    Ok(())
}

async fn has_messages_before(
    db: &crate::db::Database,
    conversation_id: &str,
    messages: &[crate::db::Message],
) -> Result<bool, AppError> {
    let Some(first) = messages.first() else {
        return Ok(false);
    };
    Ok(!db
        .get_messages_before(conversation_id, first.sequence_id, 1)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .is_empty())
}

async fn get_latest_aligned_messages(
    db: &crate::db::Database,
    conversation_id: &str,
    limit: i64,
) -> Result<(Vec<crate::db::Message>, bool), AppError> {
    let requested_count = usize::try_from(limit)
        .map_err(|_| AppError::BadRequest("limit is too large for this server".to_string()))?;
    let mut messages = db
        .get_latest_messages(conversation_id, limit + 1)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if messages.len() > requested_count {
        messages.remove(0);
    }
    align_slice_start_to_render_unit(db, conversation_id, &mut messages).await?;
    let has_older_messages = has_messages_before(db, conversation_id, &messages).await?;
    Ok((messages, has_older_messages))
}

async fn get_messages_before_aligned(
    db: &crate::db::Database,
    conversation_id: &str,
    before: i64,
    limit: i64,
) -> Result<(Vec<crate::db::Message>, bool), AppError> {
    let requested_count = usize::try_from(limit)
        .map_err(|_| AppError::BadRequest("limit is too large for this server".to_string()))?;
    let mut messages = db
        .get_messages_before(conversation_id, before, limit + 1)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if messages.len() > requested_count {
        messages.remove(0);
    }
    align_slice_start_to_render_unit(db, conversation_id, &mut messages).await?;
    let has_older_messages = has_messages_before(db, conversation_id, &messages).await?;
    Ok((messages, has_older_messages))
}

async fn get_server_message_tail(
    db: &crate::db::Database,
    conversation_id: &str,
) -> Result<Option<i64>, AppError> {
    let tail = db
        .get_last_sequence_id(conversation_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok((tail > 0).then_some(tail))
}

async fn reconcile_accepted_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ReconcileAcceptedMessagesRequest>,
) -> Result<Json<ReconcileAcceptedMessagesResponse>, AppError> {
    const MAX_MESSAGE_IDS: usize = 100;
    require_configured_owner_for_transcript(&state, &id).await?;
    if req.message_ids.is_empty() || req.message_ids.len() > MAX_MESSAGE_IDS {
        return Err(AppError::BadRequest(format!(
            "message_ids must contain between 1 and {MAX_MESSAGE_IDS} entries"
        )));
    }

    let conversation = state.db.get_conversation(&id).await?;
    let steering_queue = state
        .db
        .get_steering_queue(&id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let queued_ids: std::collections::HashSet<&str> = steering_queue
        .iter()
        .map(|entry| entry.message_id.as_str())
        .collect();

    let mut entries = Vec::with_capacity(req.message_ids.len());
    for message_id in req.message_ids {
        let disposition =
            reconcile_transcript_message(&state.db, &id, &message_id, &queued_ids).await?;
        entries.push(AcceptedMessageReconciliation {
            message_id,
            disposition,
        });
    }

    let effective_state = state
        .runtime
        .effective_conversation_state(&id)
        .await
        .unwrap_or(conversation.state);

    Ok(Json(ReconcileAcceptedMessagesResponse {
        conversation_idle: matches!(effective_state, ConvState::Idle),
        entries,
    }))
}

async fn reconcile_transcript_message(
    db: &crate::db::Database,
    transcript: &str,
    message_id: &str,
    queued_ids: &std::collections::HashSet<&str>,
) -> Result<AcceptedMessageDisposition, AppError> {
    use phoenix_db::named_coordinators::NamedCoordinatorSteeringReplay;
    let moved_steering = match db
        .named_coordinator_steering_replay(transcript, message_id)
        .await?
    {
        Some(NamedCoordinatorSteeringReplay::Pending { .. }) => {
            return Ok(AcceptedMessageDisposition::SteeringQueued);
        }
        Some(NamedCoordinatorSteeringReplay::Persisted { .. }) => true,
        Some(NamedCoordinatorSteeringReplay::AcceptedOnDifferentTranscript) => {
            return Ok(AcceptedMessageDisposition::Absent);
        }
        _ => false,
    };
    let canonical_id = if moved_steering {
        None
    } else {
        db.named_direct_canonical_message_id(transcript, message_id)
            .await?
    };
    match db
        .get_message_by_id(canonical_id.as_deref().unwrap_or(message_id))
        .await
    {
        Ok(message) if moved_steering || message.conversation_id == transcript => {
            Ok(AcceptedMessageDisposition::Persisted {
                message: Box::new(
                    EventPresentations::load(db, [&message])
                        .await
                        .enrich(&message),
                ),
            })
        }
        Err(crate::db::DbError::MessageNotFound(_)) if queued_ids.contains(message_id) => {
            Ok(AcceptedMessageDisposition::SteeringQueued)
        }
        Ok(_) | Err(crate::db::DbError::MessageNotFound(_)) => {
            Ok(AcceptedMessageDisposition::Absent)
        }
        Err(error) => Err(AppError::Internal(error.to_string())),
    }
}

async fn get_conversation_messages_latest(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<LatestMessagesQuery>,
) -> Result<Json<ConversationMessageSliceResponse>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    let db = state.runtime.db();
    db.get_conversation(&id).await?;
    let limit = validate_message_history_limit("limit", query.limit, 100)?;
    let stable = stable_transcript_read(db, &id, |db, id, _attempt| {
        Box::pin(async move {
            let (messages, has_older_messages) = get_latest_aligned_messages(db, id, limit).await?;
            let server_message_tail = get_server_message_tail(db, id).await?;
            Ok((messages, has_older_messages, server_message_tail))
        })
    })
    .await?;
    let (messages, has_older_messages, server_message_tail) = stable.value;
    Ok(Json(
        build_message_slice_response(
            &state.db,
            &messages,
            stable.conversation.transcript_generation,
            server_message_tail,
            has_older_messages,
        )
        .await,
    ))
}

async fn get_conversation_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<MessageHistoryQuery>,
) -> Result<Json<ConversationMessageSliceResponse>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    let db = state.runtime.db();
    db.get_conversation(&id).await?;
    let limit = validate_message_history_limit("limit", query.limit, 100)?;
    match (query.before_message_sequence, query.after_message_sequence) {
        (Some(_), Some(_)) => Err(AppError::BadRequest(
            "Specify exactly one of before_message_sequence or after_message_sequence".to_string(),
        )),
        (None, None) => Err(AppError::BadRequest(
            "Either before_message_sequence or after_message_sequence is required".to_string(),
        )),
        (Some(before), None) => {
            let stable = stable_transcript_read(db, &id, |db, id, _attempt| {
                Box::pin(async move {
                    let (messages, has_older_messages) =
                        get_messages_before_aligned(db, id, before, limit).await?;
                    let server_message_tail = get_server_message_tail(db, id).await?;
                    Ok((messages, has_older_messages, server_message_tail))
                })
            })
            .await?;
            let (messages, has_older_messages, server_message_tail) = stable.value;
            Ok(Json(
                build_message_slice_response(
                    &state.db,
                    &messages,
                    stable.conversation.transcript_generation,
                    server_message_tail,
                    has_older_messages,
                )
                .await,
            ))
        }
        (None, Some(after)) => {
            let stable = stable_transcript_read(db, &id, |db, id, _attempt| {
                Box::pin(async move {
                    let messages = db
                        .get_messages_after_limited(id, after, limit)
                        .await
                        .map_err(|e| AppError::Internal(e.to_string()))?;
                    let server_message_tail = get_server_message_tail(db, id).await?;
                    Ok((messages, server_message_tail))
                })
            })
            .await?;
            let (messages, server_message_tail) = stable.value;
            Ok(Json(
                build_message_slice_response(
                    &state.db,
                    &messages,
                    stable.conversation.transcript_generation,
                    server_message_tail,
                    false,
                )
                .await,
            ))
        }
    }
}

async fn get_conversation_message_range(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<MessageRangeQuery>,
) -> Result<Json<ConversationMessageRangeResponse>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    if query.start_message_sequence <= 0 || query.end_message_sequence <= 0 {
        return Err(AppError::BadRequest(
            "start_message_sequence and end_message_sequence must be greater than 0".to_string(),
        ));
    }
    if query.start_message_sequence > query.end_message_sequence {
        return Err(AppError::BadRequest(
            "start_message_sequence must be less than or equal to end_message_sequence".to_string(),
        ));
    }
    let range_span = query.end_message_sequence - query.start_message_sequence + 1;
    if range_span > MAX_EXACT_MESSAGE_RANGE_SPAN {
        return Err(AppError::BadRequest(format!(
            "message range span must be at most {MAX_EXACT_MESSAGE_RANGE_SPAN}"
        )));
    }
    let db = state.runtime.db();
    let start_message_sequence = query.start_message_sequence;
    let end_message_sequence = query.end_message_sequence;
    let stable = stable_transcript_read(db, &id, |db, id, _attempt| {
        Box::pin(async move {
            let messages = db
                .get_message_range(id, start_message_sequence, end_message_sequence)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            let server_message_tail = get_server_message_tail(db, id).await?;
            Ok((messages, server_message_tail))
        })
    })
    .await?;
    let (messages, server_message_tail) = stable.value;
    Ok(Json(
        build_message_range_response(
            &state.db,
            &messages,
            start_message_sequence,
            end_message_sequence,
            stable.conversation.transcript_generation,
            server_message_tail,
        )
        .await,
    ))
}

async fn get_conversation_messages_around(
    State(state): State<AppState>,
    Path((id, sequence)): Path<(String, i64)>,
    Query(query): Query<AroundMessagesQuery>,
) -> Result<Json<ConversationMessagesAroundResponse>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    let before = validate_message_history_limit("before", query.before, 50)?;
    let after = validate_message_history_limit("after", query.after, 50)?;
    let db = state.runtime.db();
    let stable = stable_transcript_read(db, &id, |db, id, _attempt| {
        Box::pin(async move {
            let (before_messages, after_messages) = db
                .get_messages_around(id, sequence, before, after)
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            let server_message_tail = get_server_message_tail(db, id).await?;
            Ok((before_messages, after_messages, server_message_tail))
        })
    })
    .await?;
    let (before_messages, after_messages, server_message_tail) = stable.value;
    Ok(Json(
        build_messages_around_response(
            &state.db,
            &before_messages,
            &after_messages,
            stable.conversation.transcript_generation,
            server_message_tail,
        )
        .await,
    ))
}

/// `GET /api/conversations/:id/slug` — compatibility lookup used by links that
/// already have a conversation id and only need its current slug.
async fn get_conversation_slug(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    let conversation = state.runtime.db().get_conversation(&id).await?;

    Ok(Json(serde_json::json!({ "slug": conversation.slug })))
}

/// `GET /api/conversations/:id/route` — minimal bootstrap route lookup.
async fn get_conversation_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ConversationRouteResponse>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    let conversation = state
        .runtime
        .db()
        .get_conversation(&id)
        .await
        .map_err(product_route_db_to_app)?;

    Ok(Json(ConversationRouteResponse {
        id: conversation.id,
        slug: conversation.slug,
    }))
}

fn product_route_db_to_app(error: DbError) -> AppError {
    match error {
        DbError::ConversationNotFound(id) => AppError::NotFound(id),
        error => AppError::Internal(error.to_string()),
    }
}

async fn get_product_conversation_route(
    State(state): State<AppState>,
    Path(reference): Path<String>,
) -> Result<Json<ProductConversationRouteResponse>, AppError> {
    let db = state.runtime.db();
    let resolved = db
        .resolve_ordinary_product_conversation(&reference)
        .await
        .map_err(product_route_db_to_app)?;
    let conversation = db
        .get_ordinary_product_conversation(&resolved.product_conversation_id)
        .await
        .map_err(product_route_db_to_app)?
        .root
        .conversation;
    Ok(Json(ProductConversationRouteResponse {
        transcript_row_id: conversation.id,
    }))
}

/// `GET /api/work-scope/:scope_key/inventory` — read-projection over the
/// three work-affine registries (bash handles, tmux, browser) for one
/// `ResourceScopeKey` (REQ-WSUI-006). `:scope_key` is a `ResourceScopeKey::stable_key()`
/// value; it is parsed back into a `ResourceScopeKey` to query the registries. The
/// assembly is read-only — it never spawns a process or allocates a registry
/// table for a scope that has none.
#[derive(serde::Deserialize)]
struct WorkScopeActorQuery {
    conversation_id: String,
}

async fn work_scope_actor(
    state: &AppState,
    work_scope: &crate::work_scope::ResourceScopeKey,
    conversation_id: &str,
) -> Result<crate::work_scope::EffectiveResourceAccess, AppError> {
    let conversation = state.runtime.db().get_conversation(conversation_id).await?;
    let conversation_scope = conversation
        .attached_work_scope_id
        .clone()
        .map(crate::work_scope::ResourceScopeKey::Work);
    if conversation_scope.as_ref() != Some(work_scope) {
        return Err(AppError::Forbidden(
            "conversation does not belong to the requested work scope".to_string(),
        ));
    }
    crate::resource_authority::resolve_resource_authority(state.runtime.db(), &conversation)
        .await
        .map(|resolved| resolved.actor)
        .map_err(|error| AppError::Internal(error.to_string()))
}

async fn load_request_scope(
    state: &AppState,
    conversation_id: &str,
    requested: Option<&crate::work_scope::ResourceScopeKey>,
) -> Result<(), AppError> {
    let conversation = state.db.get_conversation(conversation_id).await?;
    let resolved =
        crate::resource_authority::resolve_resource_authority(state.runtime.db(), &conversation)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
    if conversation.runtime_role == crate::work_scope::RuntimeRole::Coordinator {
        let current = state
            .db
            .coordinator_conversation_id()
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
        if current.as_deref() == Some(conversation_id) {
            return Ok(());
        }
    }
    if requested.is_some_and(|scope| {
        resolved.scope == *scope && matches!(scope, crate::work_scope::ResourceScopeKey::Work(_))
    }) {
        return Ok(());
    }
    Err(AppError::Forbidden("WorkScope load is limited to the attached scope; across-scope load requires the current Global Coordinator".into()))
}

async fn get_work_scope_load(
    State(state): State<AppState>,
    Path(scope_key): Path<String>,
    Query(query): Query<WorkScopeActorQuery>,
) -> Result<Json<super::work_scope_load::WorkScopeLoadSummary>, AppError> {
    let Some(scope @ crate::work_scope::ResourceScopeKey::Work(_)) =
        crate::work_scope::ResourceScopeKey::from_stable_key(&scope_key)
    else {
        return Err(AppError::BadRequest("invalid WorkScope key".into()));
    };
    load_request_scope(&state, &query.conversation_id, Some(&scope)).await?;
    if !state
        .runtime
        .work_scope_load()
        .contains_scope(&state.db, &scope)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
    {
        return Err(AppError::NotFound("active WorkScope not found".into()));
    }
    Ok(Json(state.runtime.work_scope_load().summary(&scope).await))
}

async fn get_all_work_scope_load(
    State(state): State<AppState>,
    Query(query): Query<WorkScopeActorQuery>,
) -> Result<Json<Vec<super::work_scope_load::WorkScopeLoadSummary>>, AppError> {
    load_request_scope(&state, &query.conversation_id, None).await?;
    let summaries = state
        .runtime
        .work_scope_load()
        .summaries(&state.db)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?;
    Ok(Json(summaries))
}

async fn get_work_scope_inventory(
    State(state): State<AppState>,
    Path(scope_key): Path<String>,
    Query(query): Query<WorkScopeActorQuery>,
) -> Result<Json<phoenix_core::domain::work_scope_inventory::WorkScopeInventory>, AppError> {
    let work_scope = crate::work_scope::ResourceScopeKey::from_stable_key(&scope_key)
        .ok_or_else(|| AppError::BadRequest(format!("malformed work-scope key: {scope_key}")))?;
    let actor = work_scope_actor(&state, &work_scope, &query.conversation_id).await?;
    let tmux_visible = state
        .runtime
        .db()
        .get_conversation(&query.conversation_id)
        .await
        .is_ok_and(|conversation| {
            conversation.runtime_role == crate::work_scope::RuntimeRole::User
        });

    let mut inventory = phoenix_tools::work_scope_inventory::assemble_inventory(
        &work_scope,
        Some(&actor),
        tmux_visible,
        state.runtime.bash_handles(),
        state.runtime.tmux_registry(),
        state.runtime.browser_sessions(),
    )
    .await;

    if inventory.bash.iter().any(|handle| handle.state.is_live()) {
        let generation = state.resource_monitor.observe(&state).await;
        for handle in &mut inventory.bash {
            if handle.state.is_live() {
                handle.health =
                    Some(generation.bash_health_for_handles(
                        &scope_key,
                        std::slice::from_ref(&handle.handle_id),
                    ));
            }
        }
        let visible_handle_ids = inventory
            .bash
            .iter()
            .filter(|handle| handle.state.is_live())
            .map(|handle| handle.handle_id.clone())
            .collect::<Vec<_>>();
        inventory.health =
            Some(generation.bash_health_for_handles(&scope_key, &visible_handle_ids));
        inventory.health_sampled_at = Some(generation.sampled_at);
    }

    Ok(Json(inventory))
}

async fn stop_conversation_browser_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SuccessResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation(&id).await?;
    let resolved =
        crate::resource_authority::resolve_resource_authority(state.runtime.db(), &conversation)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
    let work_scope = resolved.scope;
    let current_actor = resolved.actor;
    let browser_sessions = state.runtime.browser_sessions();
    browser_sessions
        .request_kill_session_for_actor(&work_scope, &current_actor)
        .await;

    let conversation_scope = crate::work_scope::ResourceScopeKey::Work(
        crate::work_scope::WorkScopeId::parse(conversation.id.clone())
            .map_err(|error| AppError::Internal(error.to_string()))?,
    );
    if conversation_scope != work_scope {
        let pre_rekey_actor = crate::work_scope::EffectiveResourceAccess::new(
            conversation.id,
            crate::work_scope::ResourceAuthority::Restricted,
        );
        browser_sessions
            .request_kill_session_for_actor(&conversation_scope, &pre_rekey_actor)
            .await;
    }

    Ok(Json(SuccessResponse { success: true }))
}

/// `DELETE /api/work-scope/:scope_key/browser-session` — user-initiated
/// lifecycle control for the live browser session owned by one `ResourceScopeKey`.
/// Closing the viewer is separate; this terminates Chromium through the same
/// manager path used by delete cascades and idle cleanup, so normal browser and
/// work-scope lifecycle events drive the UI back to not-live.
async fn stop_work_scope_browser_session(
    State(state): State<AppState>,
    Path(scope_key): Path<String>,
    Query(query): Query<WorkScopeActorQuery>,
) -> Result<Json<SuccessResponse>, AppError> {
    let work_scope = crate::work_scope::ResourceScopeKey::from_stable_key(&scope_key)
        .ok_or_else(|| AppError::BadRequest(format!("malformed work-scope key: {scope_key}")))?;
    let actor = work_scope_actor(&state, &work_scope, &query.conversation_id).await?;

    state
        .runtime
        .browser_sessions()
        .request_kill_session_for_actor(&work_scope, &actor)
        .await;

    Ok(Json(SuccessResponse { success: true }))
}

/// Optional `since=K` incremental output cursor for the inspect endpoint.
#[derive(serde::Deserialize)]
struct InspectQuery {
    conversation_id: String,
    since: Option<u64>,
}

/// `GET /api/bash/:handle_id/inspect?since=K` — the per-handle drill-down
/// snapshot (`specs/process-inspector/` REQ-PINSP-005).
///
/// Resolves `:handle_id` through the global bash registry (404 when absent),
/// authorizes either the owning controller metadata or a conversation that
/// belongs to the handle's owning work scope, reads the output window for the
/// optional `since` cursor via the existing ring/tombstone read helpers, and
/// attaches a request-time process-group resource sample iff the handle is live.
#[derive(serde::Serialize)]
struct LiveCoordinatorBashHandle {
    handle_id: String,
    command: String,
    label: Option<String>,
    cwd: String,
    started_at_ms: u128,
    can_stop: bool,
}

#[derive(Debug, Serialize)]
struct ActiveCoordinatorWatchResponse {
    product_conversation_id: String,
    transcript_id: String,
    transcript_slug: Option<String>,
    display_name: String,
    project_path: Option<String>,
    state: String,
}

async fn list_active_coordinator_watches(
    State(state): State<AppState>,
) -> Result<Json<Vec<ActiveCoordinatorWatchResponse>>, AppError> {
    let snapshots = state.db.list_coordinator_watches().await.map_err(|error| {
        AppError::Internal(format!("failed to list Coordinator watches: {error}"))
    })?;
    Ok(Json(
        snapshots
            .into_iter()
            .map(|watch| ActiveCoordinatorWatchResponse {
                product_conversation_id: watch.product_conversation_id.to_string(),
                transcript_id: watch.current_transcript_id,
                transcript_slug: watch.transcript_slug,
                display_name: watch.display_name,
                project_path: watch.project_path,
                state: serde_json::to_value(&watch.current_state)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("type")
                            .and_then(|kind| kind.as_str())
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "active".to_string()),
            })
            .collect(),
    ))
}

async fn list_live_coordinator_bash_handles(
    State(state): State<AppState>,
) -> Json<Vec<LiveCoordinatorBashHandle>> {
    let handles = state
        .runtime
        .bash_handles()
        .live_coordinator_handles()
        .await;
    Json(
        handles
            .into_iter()
            .map(|handle| LiveCoordinatorBashHandle {
                handle_id: handle.handle_id.0.clone(),
                command: handle.cmd.clone(),
                label: handle.label.clone(),
                cwd: handle.working_dir.to_string_lossy().into_owned(),
                started_at_ms: handle
                    .started_at
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_millis()),
                can_stop: phoenix_tools::bash::exact_stop_supported(),
            })
            .collect(),
    )
}

async fn stop_live_coordinator_bash_handle(
    State(state): State<AppState>,
    Path(handle_id): Path<String>,
) -> Result<StatusCode, AppError> {
    match phoenix_tools::bash::stop_exact_handle_for_scope(
        state.runtime.bash_handles().as_ref(),
        &phoenix_core::work_scope::ResourceScopeKey::Coordinator,
        &handle_id,
    )
    .await
    {
        Ok(()) => Ok(StatusCode::ACCEPTED),
        Err(error) => Err(coordinator_stop_error(&handle_id, error)),
    }
}

fn coordinator_stop_error(handle_id: &str, error: phoenix_tools::bash::BashError) -> AppError {
    match error {
        phoenix_tools::bash::BashError::HandleNotFound { .. } => AppError::NotFound(format!(
            "handle {handle_id} not found or not controllable by Coordinator"
        )),
        error => AppError::Internal(format!(
            "failed to stop Coordinator Bash handle {handle_id}: {error:?}"
        )),
    }
}

async fn inspect_bash_handle(
    State(state): State<AppState>,
    Path(handle_id): Path<String>,
    Query(query): Query<InspectQuery>,
) -> Result<Json<phoenix_core::domain::process_inspection::BashHandleInspection>, AppError> {
    let conversation = state
        .runtime
        .db()
        .get_conversation(&query.conversation_id)
        .await?;
    if named_coordinator_name(&state, &conversation)
        .await?
        .is_some()
    {
        return Err(AppError::Forbidden(
            "Named Coordinators cannot inspect Bash handles".into(),
        ));
    }

    let resolved =
        crate::resource_authority::resolve_resource_authority(state.runtime.db(), &conversation)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
    let actor = resolved.actor;
    let actor_scope = if conversation.runtime_role == crate::work_scope::RuntimeRole::Coordinator {
        crate::work_scope::ResourceScopeKey::Coordinator
    } else {
        resolved.scope
    };

    let mut assembly = phoenix_tools::process_inspection::assemble_inspection(
        &handle_id,
        Some(&actor_scope),
        query.since,
        Some(&actor),
        Some(&conversation),
        state.runtime.bash_handles(),
    )
    .await
    .ok_or_else(|| AppError::NotFound(format!("handle {handle_id} not found or not visible")))?;

    if assembly.live_pgid.is_some() {
        let generation = state.resource_monitor.observe(&state).await;
        let scope_key = assembly.owner.stable_key();
        let health = generation.bash_health_for_handles(&scope_key, &[handle_id]);
        assembly.inspection.resources_sampled_at = Some(generation.sampled_at);
        assembly.inspection.resources =
            Some(phoenix_core::domain::process_inspection::ResourceSample {
                cpu_pct: health.cpu_percent,
                memory_bytes: health.memory_bytes,
                process_count: health.process_count,
            });
    }

    Ok(Json(assembly.inspection))
}

/// REQ-AUTH-007: inspection shows the same delegated projection as live dispatch.
async fn append_delegated_authority(
    state: &AppState,
    conversation_id: &str,
    prompt: &mut String,
) -> Result<(), AppError> {
    let delegated = state
        .runtime
        .db()
        .delegated_coordinator_authority(conversation_id)
        .await
        .map_err(|error| {
            AppError::Internal(format!(
                "Failed to read delegated Coordinator Authority: {error}"
            ))
        })?;
    if let Some(authority) = delegated {
        prompt.push_str("\n\n");
        prompt.push_str(&crate::system_prompt::render_delegated_authority(
            &authority,
        ));
    }
    Ok(())
}

async fn named_coordinator_name(
    state: &AppState,
    conversation: &crate::db::Conversation,
) -> Result<Option<String>, AppError> {
    if conversation.runtime_role != crate::work_scope::RuntimeRole::Coordinator {
        return Ok(None);
    }
    Ok(
        match state
            .db
            .coordinator_identity(&conversation.product_conversation_id)
            .await?
        {
            phoenix_db::named_coordinators::CoordinatorIdentity::Ember => None,
            phoenix_db::named_coordinators::CoordinatorIdentity::Named { name } => Some(name),
        },
    )
}

pub(super) async fn require_configured_owner_for_transcript(
    state: &AppState,
    transcript_id: &str,
) -> Result<(), AppError> {
    if state.password.is_none() && state.db.is_coordinator_conversation(transcript_id).await? {
        let conversation = state.db.get_conversation(transcript_id).await?;
        if named_coordinator_name(state, &conversation)
            .await?
            .is_some()
        {
            super::product_conversations::require_configured_coordinator_auth(state)?;
        }
    }
    Ok(())
}

async fn enabled_named_transcript_name(
    state: &AppState,
    id: &str,
) -> Result<Option<String>, AppError> {
    if !state.db.is_coordinator_conversation(id).await? {
        return Ok(None);
    }
    let conversation = state.db.get_conversation(id).await?;
    let Some(name) = named_coordinator_name(state, &conversation).await? else {
        return Ok(None);
    };
    super::product_conversations::require_configured_coordinator_auth(state)?;
    if !state.named_coordinator_enabled(&name) {
        return Err(AppError::NotFound(id.into()));
    }
    Ok(Some(name))
}

async fn require_enabled_named_transcript(state: &AppState, id: &str) -> Result<bool, AppError> {
    Ok(enabled_named_transcript_name(state, id).await?.is_some())
}

pub(crate) fn named_opening_pending_conflict() -> AppError {
    AppError::Conflict(Box::new(ConflictErrorResponse::new(
        "The named continuation opening is still pending. Retry the opening if needed.",
        "continuation_opening_pending",
    )))
}

async fn get_system_prompt(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SystemPromptResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation(&id).await?;
    if named_coordinator_name(&state, &conversation)
        .await?
        .is_some()
    {
        super::product_conversations::require_configured_coordinator_auth(&state)?;
        let system_prompt = state
            .runtime
            .named_coordinator_system_prompt(&conversation)
            .await
            .map_err(AppError::Forbidden)?
            .ok_or_else(|| AppError::Internal("Named Coordinator prompt is unavailable".into()))?;
        return Ok(Json(SystemPromptResponse { system_prompt }));
    }

    let system_prompt = legacy_system_prompt(&state, &conversation).await?;
    Ok(Json(SystemPromptResponse { system_prompt }))
}

async fn legacy_system_prompt(
    state: &AppState,
    conversation: &crate::db::Conversation,
) -> Result<String, AppError> {
    let id = &conversation.id;
    let is_coordinator = conversation.runtime_role == crate::work_scope::RuntimeRole::Coordinator;
    let is_sub_agent = conversation.parent_conversation_id.is_some();
    let is_coordinator_research =
        crate::runtime::is_coordinator_research_child(state.runtime.db(), conversation)
            .await
            .map_err(AppError::Internal)?;
    if is_coordinator_research {
        let persona = state
            .runtime
            .research_persona_for_inspection(id)
            .await
            .map_err(AppError::Internal)?;
        return Ok(crate::system_prompt::build_coordinator_research_prompt(
            conversation.llm_language,
            persona.as_ref().as_deref(),
        ));
    }
    let persona = if is_sub_agent {
        crate::runtime::restored_sub_agent_persona(state.runtime.db(), id).await
    } else {
        None
    };
    let mode_context = crate::runtime::conv_mode_to_context(&conversation.conv_mode);
    let resource_authority =
        crate::resource_authority::resolve_resource_authority(state.runtime.db(), conversation)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
    let has_approved_explore_authority = resource_authority.authority
        == crate::work_scope::ResourceAuthority::Work
        && matches!(
            mode_context,
            crate::system_prompt::ModeContext::Explore { .. }
        )
        && state
            .runtime
            .db()
            .get_approved_task_objective(id)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?
            .is_some();
    let prompt_authority = if matches!(
        mode_context,
        crate::system_prompt::ModeContext::Explore { .. }
    ) && !has_approved_explore_authority
    {
        crate::work_scope::ResourceAuthority::Restricted
    } else {
        resource_authority.authority
    };
    let explore_bash = crate::system_prompt::explore_bash_prompt_capability(
        prompt_authority,
        Some(&mode_context),
        crate::tools::ExploreToolPolicy::from_platform(&state.platform).bash(),
    );
    let system_prompt = if is_coordinator {
        coordinator_system_prompt_for_inspection(state, conversation).await?
    } else {
        let cwd = std::path::PathBuf::from(&conversation.cwd);
        let tasks_dir_name = taskmd_core::discover::discover_or_default(&cwd)
            .to_string_lossy()
            .into_owned();
        let has_skill = if is_sub_agent {
            crate::runtime::sub_agent_registry_for_authority(
                resource_authority.authority,
                crate::tools::ExploreToolPolicy::from_platform(&state.platform),
            )
            .has_conversation_skill()
        } else {
            crate::tools::ToolRegistry::direct(vec![]).has_conversation_skill()
        };
        let mut prompt = crate::system_prompt::build_system_prompt(
            &cwd,
            &tasks_dir_name,
            is_sub_agent,
            Some(&mode_context),
            conversation.llm_language,
            persona.as_deref(),
            explore_bash,
            has_skill,
        );
        if !is_sub_agent {
            append_delegated_authority(state, id, &mut prompt).await?;
        }
        prompt
    };

    Ok(system_prompt)
}

async fn coordinator_system_prompt_for_inspection(
    state: &AppState,
    conversation: &crate::db::Conversation,
) -> Result<String, AppError> {
    let catalog = crate::skills::AuthenticatedCoordinatorSkillCatalog::discover(None);
    let authority = state
        .runtime
        .db()
        .coordinator_authority()
        .await
        .map_err(|error| {
            AppError::Internal(format!(
                "Failed to read current Coordinator Authority: {error}"
            ))
        })?;
    let mut prompt = crate::system_prompt::build_coordinator_system_prompt(
        conversation.llm_language,
        catalog.as_ref(),
        &authority,
    );
    state
        .runtime
        .append_coordinator_extension_prompt(&conversation.product_conversation_id, &mut prompt);
    if catalog.is_some() {
        crate::coordinator_home::UserSkillsSnapshot::capture(state.runtime.runtime_home())
            .append_to(&mut prompt);
    }
    crate::coordinator_home::append_context(
        &mut prompt,
        state
            .runtime
            .db()
            .coordinator_work_scope()
            .await
            .map_err(|error| error.to_string()),
    );
    Ok(prompt)
}

#[cfg(test)]
mod coordinator_authority_inspection_tests {
    use super::*;
    use phoenix_core::domain::coordinator_authority::CoordinatorAuthority;
    use phoenix_core::llm_language::LlmLanguage;
    use phoenix_db::workflow::LocalAuthorityResult;

    #[tokio::test]
    async fn coordinator_authority_inspector_uses_fresh_complete_shared_rendering() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let coordinator = state
            .db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        let catalog = crate::skills::AuthenticatedCoordinatorSkillCatalog::discover(None);
        for text in [
            "  Permit unused cache cleanup. 🐦\n\n",
            "Preserve active caches.\n",
            "",
        ] {
            let authority = CoordinatorAuthority::try_from(text.to_owned()).unwrap();
            assert!(matches!(
                state.db.set_coordinator_authority(&coordinator.id, &authority).await,
                LocalAuthorityResult::DurableFactEstablished(Ok(saved)) if saved == authority
            ));
            let Json(inspected) =
                get_system_prompt(State(state.clone()), Path(coordinator.id.clone()))
                    .await
                    .unwrap();
            let mut expected = crate::system_prompt::build_coordinator_system_prompt(
                coordinator.llm_language,
                catalog.as_ref(),
                &authority,
            );
            crate::coordinator_home::UserSkillsSnapshot::capture(state.runtime.runtime_home())
                .append_to(&mut expected);
            crate::coordinator_home::append_context(
                &mut expected,
                state
                    .db
                    .coordinator_work_scope()
                    .await
                    .map_err(|error| error.to_string()),
            );
            assert_eq!(inspected.system_prompt, expected);
        }
    }

    #[tokio::test]
    async fn ordinary_live_inspection_refreshes_skills_and_delegated_authority() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let cwd = tempfile::tempdir().unwrap();
        let skill = cwd.path().join(".agents/skills/inspection/SKILL.md");
        std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::fs::write(
            &skill,
            "---\nname: inspection\ndescription: first metadata\n---\nbody",
        )
        .unwrap();
        let parent = state
            .db
            .create_conversation(
                "ordinary-live-inspection",
                "parent",
                cwd.path().to_str().unwrap(),
                true,
                None,
                Some("claude-sonnet-5-5"),
            )
            .await
            .unwrap();
        let coordinator = state
            .db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        state
            .db
            .watch_product_conversation(&parent.product_conversation_id)
            .await
            .unwrap();
        let authority =
            CoordinatorAuthority::try_from("First delegated permission".to_owned()).unwrap();
        state
            .db
            .set_coordinator_authority(&coordinator.id, &authority)
            .await
            .established()
            .unwrap()
            .unwrap();
        let _handle = phoenix_time::timer::timeout(
            std::time::Duration::from_secs(30),
            state.runtime.get_or_create(&parent.id),
        )
        .await
        .expect("parent runtime started")
        .unwrap();
        let Json(first) = get_system_prompt(State(state.clone()), Path(parent.id.clone()))
            .await
            .unwrap();
        assert!(first.system_prompt.contains("first metadata"));
        assert!(first.system_prompt.contains("First delegated permission"));
        std::fs::write(
            &skill,
            "---\nname: inspection\ndescription: updated metadata\n---\nbody",
        )
        .unwrap();
        let authority =
            CoordinatorAuthority::try_from("Updated delegated permission".to_owned()).unwrap();
        state
            .db
            .set_coordinator_authority(&coordinator.id, &authority)
            .await
            .established()
            .unwrap()
            .unwrap();
        let Json(second) = get_system_prompt(State(state.clone()), Path(parent.id))
            .await
            .unwrap();
        assert!(second.system_prompt.contains("updated metadata"));
        assert!(second
            .system_prompt
            .contains("Updated delegated permission"));
        assert!(!second.system_prompt.contains("First delegated permission"));
        state.runtime.begin_process_shutdown();
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(30),
            state.runtime.drain_process_shutdown(),
        )
        .await
        .expect("parent runtime stopped");
    }

    #[tokio::test]
    async fn coordinator_authority_inspector_surfaces_invalid_saved_document_without_affecting_ordinary_prompt(
    ) {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let coordinator = state
            .db
            .get_or_create_coordinator(None, LlmLanguage::default())
            .await
            .unwrap();
        sqlx::query("INSERT INTO app_settings (key, value) VALUES ('coordinator_authority', ?1)")
            .bind("x".repeat(16_385))
            .execute(state.db.pool())
            .await
            .unwrap();
        let result = get_system_prompt(State(state.clone()), Path(coordinator.id)).await;
        assert!(
            matches!(result, Err(AppError::Internal(message)) if message.contains("Failed to read current Coordinator Authority"))
        );
        let cwd = tempfile::TempDir::new().unwrap();
        state
            .db
            .create_conversation(
                "ordinary-authority-inspection",
                "ordinary",
                cwd.path().to_str().unwrap(),
                true,
                None,
                None,
            )
            .await
            .unwrap();
        let Json(inspected) =
            get_system_prompt(State(state), Path("ordinary-authority-inspection".into()))
                .await
                .unwrap();
        assert!(!inspected
            .system_prompt
            .contains("Current Coordinator Authority"));
    }
}

#[cfg(test)]
mod coordinator_research_prompt_inspection_tests {
    use super::*;
    use phoenix_core::llm_language::LlmLanguage;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tower::ServiceExt as _;

    const PASSWORD: &str = "inspection-test-password";

    async fn inspect(state: &AppState, id: &str, authenticated: bool) -> Response {
        let mut request =
            axum::http::Request::builder().uri(format!("/api/conversations/{id}/system-prompt"));
        if authenticated {
            request = request.header("authorization", format!("Bearer {PASSWORD}"));
        }
        create_router(state.clone())
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn prompt(response: Response) -> String {
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["system_prompt"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn authenticate(state: &mut AppState) {
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(PASSWORD.into()).unwrap(),
        );
    }

    #[tokio::test]
    async fn ordinary_child_inspection_uses_its_cwd_without_starting_a_runtime() {
        let mut state = hard_delete_cascade_tests::make_test_state().await;
        authenticate(&mut state);
        let directory = tempfile::tempdir().unwrap();
        let child_cwd = directory.path().join("child");
        std::fs::create_dir(&child_cwd).unwrap();
        let skill = child_cwd.join(".agents/skills/inspection");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: inspection-child-skill\ndescription: Child inspection\n---\nbody",
        )
        .unwrap();
        let parent = state
            .db
            .create_conversation(
                "inspection-parent",
                "parent",
                directory.path().to_str().unwrap(),
                true,
                None,
                None,
            )
            .await
            .unwrap();
        state
            .db
            .create_subagent_conversation(
                "inspection-child",
                "child",
                child_cwd.to_str().unwrap(),
                &parent.id,
                "test-model",
                &crate::db::ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                LlmLanguage::default(),
                parent.attached_work_scope_id.as_ref(),
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .unwrap();
        let handles_before = state.runtime.materialized_handle_count_snapshot().await;
        let scopes_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
            .fetch_one(state.db.pool())
            .await
            .unwrap();
        assert_eq!(
            inspect(&state, "inspection-child", false).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let inspected = prompt(inspect(&state, "inspection-child", true).await).await;
        assert!(inspected.contains("**inspection-child-skill**"));
        assert!(inspected.contains(&skill.join("SKILL.md").display().to_string()));
        assert_eq!(
            state.runtime.materialized_handle_count_snapshot().await,
            handles_before
        );
        let scopes_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
            .fetch_one(state.db.pool())
            .await
            .unwrap();
        assert_eq!(scopes_before, scopes_after);
    }

    struct ResearchCapture {
        parent: String,
        parent_requests: AtomicUsize,
        child_request: Mutex<Option<phoenix_llm::LlmRequest>>,
        seen: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for ResearchCapture {
        async fn complete(
            &self,
            request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            use phoenix_llm::ContentBlock;
            let id = &request.telemetry.as_ref().unwrap().conversation_id;
            let content = if id == &self.parent {
                if self.parent_requests.fetch_add(1, Ordering::SeqCst) == 0 {
                    ContentBlock::tool_use(
                        "spawn-inspection-child",
                        "spawn_agents",
                        serde_json::json!({"tasks": [{"task": "Research the fixture."}]}),
                    )
                } else {
                    ContentBlock::text("Finished")
                }
            } else {
                *self.child_request.lock().unwrap() = Some(request.clone());
                self.seen.notify_one();
                phoenix_time::timer::timeout(
                    std::time::Duration::from_secs(60),
                    self.release.notified(),
                )
                .await
                .expect("inspection releases the child provider request");
                ContentBlock::tool_use(
                    "finish-inspection-child",
                    "submit_result",
                    serde_json::json!({"result": "Finished research."}),
                )
            };
            let end_turn = matches!(content, ContentBlock::Text { .. });
            Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![content],
                end_turn,
                phoenix_llm::Usage::default(),
            ))
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5-5"
        }
    }

    #[tokio::test]
    async fn admitted_research_child_authenticated_inspection_matches_provider() {
        let db = crate::db::Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        db.initialize_coordinator_work_scope(home.path().canonicalize().unwrap().to_str().unwrap())
            .await
            .unwrap();
        let parent = db
            .get_or_create_coordinator(Some("claude-sonnet-5-5"), LlmLanguage::Caveman)
            .await
            .unwrap();
        let capture = Arc::new(ResearchCapture {
            parent: parent.id.clone(),
            parent_requests: AtomicUsize::new(0),
            child_request: Mutex::new(None),
            seen: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let mut state =
            hard_delete_cascade_tests::make_test_state_with_db_and_llm(db, capture.clone());
        authenticate(&mut state);
        state.runtime.start_sub_agent_handler().await;
        state.runtime.get_or_create(&parent.id).await.unwrap();
        state
            .runtime
            .send_event(
                &parent.id,
                Event::UserMessage {
                    text: "Delegate research".into(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: "inspection-parent-message".into(),
                    user_agent: None,
                    skill_invocation: None,
                },
            )
            .await
            .unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(30), capture.seen.notified())
            .await
            .expect("child request reached provider");
        let request = capture.child_request.lock().unwrap().clone().unwrap();
        let child_id = request.telemetry.as_ref().unwrap().conversation_id.clone();
        let child = state.db.get_conversation(&child_id).await.unwrap();
        assert_eq!(
            child.parent_conversation_id.as_deref(),
            Some(parent.id.as_str())
        );
        assert!(child.cwd.is_empty());
        assert!(child.attached_work_scope_id.is_none());
        assert_eq!(
            inspect(&state, &child_id, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let scopes_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
            .fetch_one(state.db.pool())
            .await
            .unwrap();
        let handles_before = state.runtime.materialized_handle_count_snapshot().await;
        assert!(handles_before >= 2, "parent and child must be live");
        let inspected = prompt(inspect(&state, &child_id, true).await).await;
        assert_eq!(inspected, request.system[0].text);
        assert_eq!(
            inspected,
            crate::system_prompt::build_coordinator_research_prompt(LlmLanguage::Caveman, None)
        );
        assert_eq!(
            state.runtime.materialized_handle_count_snapshot().await,
            handles_before
        );
        let scopes_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
            .fetch_one(state.db.pool())
            .await
            .unwrap();
        assert_eq!(scopes_after, scopes_before);
        capture.release.notify_one();
        state.runtime.begin_process_shutdown();
        state.runtime.drain_process_shutdown().await;
    }

    struct ResearchSearchCapture {
        parent: String,
        parent_requests: AtomicUsize,
        child_requests: Mutex<Vec<phoenix_llm::LlmRequest>>,
        child_started: tokio::sync::Notify,
        release_child: tokio::sync::Notify,
        search_complete: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for ResearchSearchCapture {
        async fn complete(
            &self,
            request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            use phoenix_llm::ContentBlock;
            let id = &request.telemetry.as_ref().unwrap().conversation_id;
            let content = if id == &self.parent {
                if self.parent_requests.fetch_add(1, Ordering::SeqCst) == 0 {
                    ContentBlock::tool_use(
                        "delegate-search",
                        "spawn_agents",
                        serde_json::json!({"tasks": [{"task": "Research runtimeexclusionproof runtimeexclusionproof runtimeexclusionproof."}]}),
                    )
                } else {
                    ContentBlock::text("Finished")
                }
            } else {
                let turn = {
                    let mut requests = self.child_requests.lock().unwrap();
                    let turn = requests.len();
                    requests.push(request.clone());
                    turn
                };
                match turn {
                    0 => {
                        self.child_started.notify_one();
                        phoenix_time::timer::timeout(
                            std::time::Duration::from_secs(60),
                            self.release_child.notified(),
                        )
                        .await
                        .expect("inspection releases the child search request");
                        ContentBlock::tool_use(
                            "search-default",
                            "search_conversations",
                            serde_json::json!({"query":"runtimeexclusionproof"}),
                        )
                    }
                    1 => ContentBlock::tool_use(
                        "search-excluded",
                        "search_conversations",
                        serde_json::json!({"query":"runtimeexclusionproof", "exclude_current_transcript":true}),
                    ),
                    2 => {
                        self.search_complete.notify_one();
                        ContentBlock::tool_use(
                            "finish-search-child",
                            "submit_result",
                            serde_json::json!({"result":"Finished research."}),
                        )
                    }
                    _ => panic!("unexpected child provider request"),
                }
            };
            let end_turn = matches!(content, ContentBlock::Text { .. });
            Ok(phoenix_llm::LlmResponse::non_streaming(
                vec![content],
                end_turn,
                phoenix_llm::Usage::default(),
            ))
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5-5"
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn admitted_research_child_search_excludes_its_own_transcript() {
        use crate::db::{MessageContent, MessageRetriever, RetrievalRequest, RetrievalScope};
        use phoenix_llm::ContentBlock;

        let db = crate::db::Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        db.initialize_coordinator_work_scope(home.path().canonicalize().unwrap().to_str().unwrap())
            .await
            .unwrap();
        let parent = db
            .get_or_create_coordinator(Some("claude-sonnet-5-5"), LlmLanguage::default())
            .await
            .unwrap();
        let independent = db
            .create_conversation(
                "independent-search",
                "independent",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        for (id, conversation, text) in [
            (
                "independent-search-hit",
                &independent.id,
                "runtimeexclusionproof independent",
            ),
            (
                "coordinator-search-hit",
                &parent.id,
                "runtimeexclusionproof coordinator",
            ),
        ] {
            db.add_message(id, conversation, &MessageContent::user(text), None, None)
                .await
                .unwrap();
        }
        let capture = Arc::new(ResearchSearchCapture {
            parent: parent.id.clone(),
            parent_requests: AtomicUsize::new(0),
            child_requests: Mutex::new(Vec::new()),
            child_started: tokio::sync::Notify::new(),
            release_child: tokio::sync::Notify::new(),
            search_complete: tokio::sync::Notify::new(),
        });
        let mut state =
            hard_delete_cascade_tests::make_test_state_with_db_and_llm(db, capture.clone());
        let retriever = Arc::new(state.db.fts_retriever());
        state.message_retriever = retriever.clone();
        state.runtime = Arc::new(
            crate::runtime::RuntimeManager::new_with_message_retriever_and_runtime_env(
                state.db.clone(),
                state.llm_registry.clone(),
                retriever.clone(),
                state.platform.clone(),
                state.mcp_manager.clone(),
                None,
                &state.runtime_env,
            ),
        );
        state.runtime.start_sub_agent_handler().await;
        state.runtime.get_or_create(&parent.id).await.unwrap();
        state
            .runtime
            .send_event(
                &parent.id,
                Event::UserMessage {
                    text: "Delegate research".into(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: "search-parent-message".into(),
                    user_agent: None,
                    skill_invocation: None,
                },
            )
            .await
            .unwrap();
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(30),
            capture.child_started.notified(),
        )
        .await
        .expect("admitted child reached provider");
        let child_id = capture.child_requests.lock().unwrap()[0]
            .telemetry
            .as_ref()
            .unwrap()
            .conversation_id
            .clone();
        let child = state.db.get_conversation(&child_id).await.unwrap();
        assert_eq!(
            child.parent_conversation_id.as_deref(),
            Some(parent.id.as_str())
        );
        assert!(child.cwd.is_empty());
        retriever.reconcile().await.unwrap();
        assert!(retriever.index_reconciled());
        assert!(state.message_retriever.index_reconciled());
        let indexed = retriever
            .retrieve(RetrievalRequest::natural_language(
                "runtimeexclusionproof",
                RetrievalScope::Global,
                100,
            ))
            .await
            .unwrap();
        assert!(
            indexed.iter().any(|hit| hit.conversation_id == child_id),
            "missing indexed child task: {indexed:?}"
        );
        for id in ["independent-search-hit", "coordinator-search-hit"] {
            assert!(
                indexed.iter().any(|hit| hit.message_id == id),
                "missing indexed fixture {id}: {indexed:?}"
            );
        }
        capture.release_child.notify_one();
        phoenix_time::timer::timeout(
            std::time::Duration::from_secs(30),
            capture.search_complete.notified(),
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "child completed both searches: {error}; requests: {:#?}",
                capture.child_requests.lock().unwrap()
            )
        });
        let requests = capture.child_requests.lock().unwrap().clone();
        state.runtime.begin_process_shutdown();
        state.runtime.drain_process_shutdown().await;

        assert_eq!(requests.len(), 3);
        let result = |id: &str| -> (String, bool) {
            requests[2]
                .messages
                .iter()
                .flat_map(|message| &message.content)
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                        ..
                    } if tool_use_id == id => Some((content.clone(), *is_error)),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing result {id}: {:#?}", requests[2]))
        };
        let (default, default_error) = result("search-default");
        let (excluded, excluded_error) = result("search-excluded");
        assert!(!default_error, "{default}");
        assert!(!excluded_error, "{excluded}");
        assert!(
            default.contains(&format!("@transcript:{child_id}#message-")),
            "{default}"
        );
        assert!(default.contains("independent-search-hit"), "{default}");
        assert!(
            !default.contains(&format!("@transcript:{}#message-", parent.id)),
            "{default}"
        );
        assert!(
            !excluded.contains(&format!("@transcript:{child_id}#message-")),
            "{excluded}"
        );
        assert!(excluded.contains("independent-search-hit"), "{excluded}");
        assert!(
            !excluded.contains(&format!("@transcript:{}#message-", parent.id)),
            "{excluded}"
        );
    }

    async fn fixture_child(
        state: &AppState,
        parent: &crate::db::Conversation,
        id: &str,
        cwd: &str,
        persona: Option<&str>,
    ) -> crate::db::Conversation {
        state
            .db
            .create_subagent_conversation(
                id,
                id,
                cwd,
                &parent.id,
                "claude-sonnet-5-5",
                &crate::db::ConvMode::Explore {
                    worktree_path: None,
                    next_taskmd_id_hint: None,
                },
                LlmLanguage::Adhd,
                parent.attached_work_scope_id.as_ref(),
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona,
                },
            )
            .await
            .unwrap()
    }

    struct PersonaCapture(tokio::sync::mpsc::UnboundedSender<phoenix_llm::LlmRequest>);

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for PersonaCapture {
        async fn complete(
            &self,
            request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            self.0.send(request.clone()).unwrap();
            std::future::pending().await
        }

        fn model_id(&self) -> &'static str {
            "claude-sonnet-5-5"
        }
    }

    async fn set_personas_unavailable(db: &crate::db::Database, unavailable: bool) {
        let sql = if unavailable {
            "ALTER TABLE sub_agent_personas RENAME TO unavailable_personas"
        } else {
            "ALTER TABLE unavailable_personas RENAME TO sub_agent_personas"
        };
        sqlx::query(sql).execute(db.pool()).await.unwrap();
    }

    #[allow(clippy::too_many_lines)]
    async fn assert_live_persona_survives_database_change(unreadable_at_start: bool) {
        use phoenix_core::domain::sm_state::ConversationExecutionEnvironment;
        use phoenix_db::{
            AtomicSubAgentBatchAdmission, SubAgentChildAdmission, SubAgentExecutionAuthority,
            SubAgentRunAdmission,
        };
        const PERSONA: &str = "Follow the named research persona.";
        let db = crate::db::Database::open_in_memory().await.unwrap();
        let home = tempfile::tempdir().unwrap();
        db.initialize_coordinator_work_scope(home.path().canonicalize().unwrap().to_str().unwrap())
            .await
            .unwrap();
        let parent = db
            .get_or_create_coordinator(Some("claude-sonnet-5-5"), LlmLanguage::Adhd)
            .await
            .unwrap();
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let mut state = hard_delete_cascade_tests::make_test_state_with_db_and_llm(
            db,
            Arc::new(PersonaCapture(tx)),
        );
        authenticate(&mut state);
        let child_id = "live-persona-child";
        let connection = state
            .llm_registry
            .default_plan_for("claude-sonnet-5-5")
            .unwrap();
        state
            .db
            .admit_sub_agent_batch_atomically(&AtomicSubAgentBatchAdmission {
                batch_id: "live-persona-batch".into(),
                parent_conversation_id: parent.id.clone(),
                parent_scope: parent.attached_work_scope_id.clone(),
                parallel_work_qualified: false,
                children: [child_id, "recreated-persona-child"]
                    .into_iter()
                    .map(|id| SubAgentChildAdmission {
                        run: SubAgentRunAdmission {
                            child_conversation_id: id.into(),
                            execution_authority: SubAgentExecutionAuthority::ReadOnly,
                        },
                        slug: id.into(),
                        environment: ConversationExecutionEnvironment::NoFilesystem,
                        model: "claude-sonnet-5-5".into(),
                        conv_mode: crate::db::ConvMode::Explore {
                            worktree_path: None,
                            next_taskmd_id_hint: None,
                        },
                        llm_language: LlmLanguage::Adhd,
                        connection: connection.to_string(),
                        effort: None,
                        persona: Some(PERSONA.into()),
                        initial_message_id: format!("{id}-message"),
                        initial_task: "Research this fixture".into(),
                        max_turns: 10,
                        timeout_millis: 60_000,
                    })
                    .collect(),
            })
            .await
            .established()
            .unwrap()
            .unwrap();
        let child = state.db.get_conversation(child_id).await.unwrap();
        if unreadable_at_start {
            set_personas_unavailable(&state.db, true).await;
        }
        state.runtime.get_or_create(&child.id).await.unwrap();
        state
            .runtime
            .get_or_create("recreated-persona-child")
            .await
            .unwrap();
        if unreadable_at_start {
            set_personas_unavailable(&state.db, false).await;
        } else {
            set_personas_unavailable(&state.db, true).await;
        }
        let run_id = state.db.sub_agent_run_for_child(&child.id).await.unwrap().0;
        assert!(matches!(
            state
                .db
                .claim_sub_agent_initial_dispatch(&run_id, phoenix_time::utc_now())
                .await,
            phoenix_db::SubAgentInitialDispatchAuthority::Established(dispatch)
                if dispatch.outcome == phoenix_db::SubAgentInitialDispatchOutcome::Claimed
        ));
        state
            .runtime
            .send_event(&child.id, Event::PersistedSubAgentBootstrap)
            .await
            .unwrap();
        let request =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(30), requests.recv())
                .await
                .expect("child provider request timed out")
                .unwrap();
        let live_persona = if unreadable_at_start {
            None
        } else {
            Some(PERSONA)
        };
        let expected = crate::system_prompt::build_coordinator_research_prompt(
            LlmLanguage::Adhd,
            live_persona,
        );
        assert_eq!(
            request.telemetry.as_ref().unwrap().conversation_id,
            child.id
        );
        assert_eq!(request.system[0].text, expected);
        let handles_before = state.runtime.materialized_handle_count_snapshot().await;
        let scopes_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
            .fetch_one(state.db.pool())
            .await
            .unwrap();
        assert_eq!(
            prompt(inspect(&state, &child.id, true).await).await,
            request.system[0].text
        );
        assert_eq!(
            handles_before,
            state.runtime.materialized_handle_count_snapshot().await
        );
        let scopes_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
            .fetch_one(state.db.pool())
            .await
            .unwrap();
        assert_eq!(scopes_before, scopes_after);
        let recreated_id = "recreated-persona-child";
        state
            .runtime
            .evict_runtime(
                recreated_id,
                crate::runtime::EvictionReason::RecoveryReconciliation,
            )
            .await;
        let reconstructed_persona = if unreadable_at_start {
            Some(PERSONA)
        } else {
            None
        };
        let reconstructed = crate::system_prompt::build_coordinator_research_prompt(
            LlmLanguage::Adhd,
            reconstructed_persona,
        );
        let handles_before_fallback = state.runtime.materialized_handle_count_snapshot().await;
        assert_eq!(
            prompt(inspect(&state, recreated_id, true).await).await,
            reconstructed
        );
        assert!(state.runtime.try_get_handle(recreated_id).await.is_none());
        assert_eq!(
            state.runtime.materialized_handle_count_snapshot().await,
            handles_before_fallback
        );
        let scopes_after_fallback: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM work_scopes")
            .fetch_one(state.db.pool())
            .await
            .unwrap();
        assert_eq!(scopes_after_fallback, scopes_before);
        state.runtime.get_or_create(recreated_id).await.unwrap();
        set_personas_unavailable(&state.db, unreadable_at_start).await;
        let run_id = state
            .db
            .sub_agent_run_for_child(recreated_id)
            .await
            .unwrap()
            .0;
        assert!(matches!(
            state
                .db
                .claim_sub_agent_initial_dispatch(&run_id, phoenix_time::utc_now())
                .await,
            phoenix_db::SubAgentInitialDispatchAuthority::Established(dispatch)
                if dispatch.outcome == phoenix_db::SubAgentInitialDispatchOutcome::Claimed
        ));
        state
            .runtime
            .send_event(recreated_id, Event::PersistedSubAgentBootstrap)
            .await
            .unwrap();
        let recreated_request =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(30), requests.recv())
                .await
                .expect("recreated child provider request timed out")
                .unwrap();
        assert_eq!(
            recreated_request
                .telemetry
                .as_ref()
                .unwrap()
                .conversation_id,
            recreated_id
        );
        assert_eq!(recreated_request.system[0].text, reconstructed);
        assert_eq!(
            prompt(inspect(&state, recreated_id, true).await).await,
            recreated_request.system[0].text
        );
        if unreadable_at_start {
            set_personas_unavailable(&state.db, false).await;
        }
        state.runtime.begin_process_shutdown();
        state.runtime.drain_process_shutdown().await;
    }

    #[tokio::test]
    async fn live_named_research_persona_survives_database_failure_and_recreation() {
        assert_live_persona_survives_database_change(false).await;
    }

    #[tokio::test]
    async fn live_generic_research_persona_survives_database_recovery_and_recreation() {
        assert_live_persona_survives_database_change(true).await;
    }

    #[tokio::test]
    async fn persisted_research_parent_survives_head_rotation_and_persona_failure() {
        let mut state = hard_delete_cascade_tests::make_test_state().await;
        authenticate(&mut state);
        let parent = state
            .db
            .get_or_create_coordinator(None, LlmLanguage::Adhd)
            .await
            .unwrap();
        let child = fixture_child(
            &state,
            &parent,
            "research-persona",
            "",
            Some("Preserve this persona."),
        )
        .await;
        let expected = crate::system_prompt::build_coordinator_research_prompt(
            LlmLanguage::Adhd,
            Some("Preserve this persona."),
        );
        assert!(state.runtime.try_get_handle(&child.id).await.is_none());
        assert_eq!(
            prompt(inspect(&state, &child.id, true).await).await,
            expected
        );
        assert!(state.runtime.try_get_handle(&child.id).await.is_none());
        state
            .db
            .update_conversation_state(
                &parent.id,
                &ConvState::ContextExhausted {
                    summary: "handoff".into(),
                },
            )
            .await
            .unwrap();
        let (crate::db::ContinueOutcome::Created(successor), _) = state
            .db
            .continue_conversation_with_intent(
                &parent.id,
                crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                    phoenix_workflow::ClientTurnKey::new("research-rotation").unwrap(),
                    "handoff".into(),
                ),
            )
            .await
            .unwrap()
        else {
            panic!("expected Coordinator successor")
        };
        assert_ne!(successor.id, parent.id);
        assert_eq!(
            state
                .db
                .coordinator_conversation_id()
                .await
                .unwrap()
                .as_deref(),
            Some(successor.id.as_str())
        );
        assert_eq!(
            prompt(inspect(&state, &child.id, true).await).await,
            expected
        );
        sqlx::query("ALTER TABLE sub_agent_personas RENAME TO unavailable_personas")
            .execute(state.db.pool())
            .await
            .unwrap();
        let fallback = prompt(inspect(&state, &child.id, true).await).await;
        assert_eq!(
            fallback,
            crate::system_prompt::build_coordinator_research_prompt(LlmLanguage::Adhd, None)
        );
        sqlx::query("ALTER TABLE unavailable_personas RENAME TO sub_agent_personas")
            .execute(state.db.pool())
            .await
            .unwrap();
        assert!(state.runtime.try_get_handle(&child.id).await.is_none());
    }

    #[tokio::test]
    async fn named_prompt_inspection_keeps_auth_configuration_and_head_guards() {
        use crate::coordinator_extensions::ExtensionRuntime;
        let mut state = hard_delete_cascade_tests::make_test_state().await;
        let named = crate::named_coordinators::NamedCoordinators::parse(
            "version = 1\n[coordinators.helper]\nenabled = true\ninstructions = \"Synthetic instructions only.\"",
        ).unwrap();
        named
            .provision(&state.db, &state.llm_registry)
            .await
            .unwrap();
        let product = state
            .db
            .coordinator_product_id_by_name("helper")
            .await
            .unwrap()
            .unwrap();
        let id = state
            .db
            .read_coordinator_product_snapshot_by_id(&product, None, 0)
            .await
            .unwrap()
            .aggregate
            .latest_transcript_row_id;
        state.runtime = Arc::new(
            crate::runtime::RuntimeManager::new_with_coordinator_extensions(
                state.db.clone(),
                state.llm_registry.clone(),
                state.message_retriever.clone(),
                state.platform.clone(),
                state.mcp_manager.clone(),
                None,
                &state.runtime_env,
                ExtensionRuntime::with_named_instructions_for_test(named),
            ),
        );
        assert_eq!(
            inspect(&state, &id, false).await.status(),
            StatusCode::FORBIDDEN
        );
        authenticate(&mut state);
        assert_eq!(
            inspect(&state, &id, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(prompt(inspect(&state, &id, true).await)
            .await
            .contains("Synthetic instructions only."));
        state
            .db
            .update_conversation_state(
                &id,
                &ConvState::ContextExhausted {
                    summary: "handoff".into(),
                },
            )
            .await
            .unwrap();
        let (crate::db::ContinueOutcome::Created(successor), _) = state
            .db
            .continue_conversation_with_intent(
                &id,
                crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                    phoenix_workflow::ClientTurnKey::new("named-inspection-rotation").unwrap(),
                    "handoff".into(),
                ),
            )
            .await
            .unwrap()
        else {
            panic!("expected named successor")
        };
        assert_eq!(
            inspect(&state, &id, true).await.status(),
            StatusCode::FORBIDDEN
        );
        assert!(prompt(inspect(&state, &successor.id, true).await)
            .await
            .contains("Synthetic instructions only."));
    }

    #[tokio::test]
    async fn ordinary_child_and_broken_or_named_parent_do_not_inherit_research_prompt() {
        let mut state = hard_delete_cascade_tests::make_test_state().await;
        authenticate(&mut state);
        let parent = state
            .db
            .create_conversation(
                "ordinary-parent-inspection",
                "parent",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        let child = fixture_child(
            &state,
            &parent,
            "ordinary-child-inspection",
            "",
            Some("Ordinary worker persona"),
        )
        .await;
        let ordinary = prompt(inspect(&state, &child.id, true).await).await;
        assert!(ordinary.contains("Ordinary worker persona"));
        assert!(!ordinary.contains("inline research agent for Phoenix Coordinator"));
        let mut connection = state.db.pool().acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER conversations_validate_product_parent_on_update")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE conversations SET parent_conversation_id = 'missing-parent' WHERE id = ?1",
        )
        .bind(&child.id)
        .execute(&mut *connection)
        .await
        .unwrap();
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *connection)
            .await
            .unwrap();
        drop(connection);
        assert!(matches!(
            get_system_prompt(State(state.clone()), Path(child.id.clone())).await,
            Err(AppError::Internal(_))
        ));
        sqlx::query("UPDATE conversations SET parent_conversation_id = ?1 WHERE id = ?2")
            .bind(&parent.id)
            .bind(&child.id)
            .execute(state.db.pool())
            .await
            .unwrap();
        let product = state
            .db
            .provision_named_coordinator(
                "helper",
                "claude-sonnet-5-5",
                LlmLanguage::default(),
                "mock",
            )
            .await
            .unwrap();
        let named_id = state
            .db
            .read_coordinator_product_snapshot_by_id(&product, None, 0)
            .await
            .unwrap()
            .aggregate
            .latest_transcript_row_id;
        let mut named_child = child.clone();
        named_child.parent_conversation_id = Some(named_id.clone());
        assert!(matches!(legacy_system_prompt(&state, &named_child).await,
            Err(AppError::Internal(message)) if message.contains("Named Coordinators cannot have sub-agents")));
        assert_eq!(
            inspect(&state, &named_id, false).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            inspect(&state, &named_id, true).await.status(),
            StatusCode::FORBIDDEN
        );
        sqlx::query("DROP TRIGGER coordinator_identities_immutable_delete")
            .execute(state.db.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM coordinator_identities WHERE name = 'helper'")
            .execute(state.db.pool())
            .await
            .unwrap();
        assert!(matches!(legacy_system_prompt(&state, &named_child).await,
            Err(AppError::Internal(message)) if message.contains("no identity binding")));
    }
}

// ============================================================
// SSE Streaming (REQ-API-005)
// ============================================================

fn snapshot_pending_for_stream(
    broadcast_tx: &crate::runtime::SseBroadcaster,
    query: &StreamConversationQuery,
) -> (i64, bool, i64, Vec<SseEvent>, bool) {
    if let Some(after_event_sequence) = query.after_event_sequence {
        if let Some((anchor, truncated, highest, events)) =
            broadcast_tx.snapshot_pending_after(after_event_sequence)
        {
            (anchor, truncated, highest, events, true)
        } else {
            let server_tip = broadcast_tx.current_seq();
            broadcast_tx.observe_seq(after_event_sequence.min(server_tip));
            let (anchor, truncated, highest, events) = broadcast_tx.snapshot_pending();
            (anchor, truncated, highest, events, false)
        }
    } else {
        let (anchor, truncated, highest, events) = broadcast_tx.snapshot_pending();
        (anchor, truncated, highest, events, false)
    }
}

fn db_message_selection_for_stream(
    cursor_replay_served: bool,
    query: &StreamConversationQuery,
    last_sequence_id: i64,
    transcript_generation: i64,
) -> StreamDbMessageSelection {
    if query
        .transcript_generation
        .is_some_and(|query_generation| query_generation != transcript_generation)
    {
        return StreamDbMessageSelection::Latest;
    }

    if cursor_replay_served
        && query.transcript_generation == Some(transcript_generation)
        && query
            .after_event_sequence
            .is_some_and(|after_event_sequence| after_event_sequence >= last_sequence_id)
    {
        return StreamDbMessageSelection::None;
    }

    StreamDbMessageSelection::Latest
}

fn stream_state_starts_runtime(state: &ConvState) -> bool {
    !state.is_terminal()
}

fn latest_stream_transcript_coverage(
    messages: &[crate::db::Message],
    server_message_tail: Option<i64>,
    has_older_messages: bool,
) -> StreamTranscriptCoverage {
    let loaded_tail = messages.last().map(|message| message.sequence_id);
    if has_older_messages || loaded_tail != server_message_tail {
        crate::runtime::TranscriptCoverage::Tail
    } else {
        crate::runtime::TranscriptCoverage::Complete
    }
}

fn preserved_stream_transcript_coverage() -> StreamTranscriptCoverage {
    crate::runtime::TranscriptCoverage::Preserve
}

async fn read_stream_init_messages_with_tail(
    db: &crate::db::Database,
    conversation_id: &str,
    query: &StreamConversationQuery,
    cursor_replay_served: bool,
    attempt: usize,
    last_sequence_id: Result<i64, AppError>,
) -> Result<
    (
        i64,
        StreamDbMessageSelection,
        Vec<crate::db::Message>,
        Option<i64>,
        StreamTranscriptCoverage,
    ),
    AppError,
> {
    let last_sequence_id = last_sequence_id?;
    let mut db_message_selection = db_message_selection_for_stream(
        cursor_replay_served,
        query,
        last_sequence_id,
        db.get_conversation(conversation_id)
            .await?
            .transcript_generation,
    );
    if attempt > 1 {
        db_message_selection = StreamDbMessageSelection::Latest;
    }
    let server_message_tail = get_server_message_tail(db, conversation_id).await?;
    let (messages, transcript_coverage) = match db_message_selection {
        StreamDbMessageSelection::None => (Vec::new(), preserved_stream_transcript_coverage()),
        StreamDbMessageSelection::Latest => {
            match get_latest_aligned_messages(db, conversation_id, DEFAULT_MESSAGE_HISTORY_LIMIT)
                .await
            {
                Ok((messages, has_older_messages)) => {
                    let coverage = latest_stream_transcript_coverage(
                        &messages,
                        server_message_tail,
                        has_older_messages,
                    );
                    (messages, coverage)
                }
                Err(AppError::TypedBadRequest { error_type, .. })
                    if error_type == "message_slice_render_unit_ceiling_exceeded" =>
                {
                    tracing::warn!(
                        conv_id = %conversation_id,
                        limit = DEFAULT_MESSAGE_HISTORY_LIMIT,
                        "Using bounded unaligned SSE init because the current render unit exceeds the response ceiling"
                    );
                    let messages = db
                        .get_latest_messages(conversation_id, DEFAULT_MESSAGE_HISTORY_LIMIT)
                        .await
                        .map_err(|e| AppError::Internal(e.to_string()))?;
                    let coverage =
                        latest_stream_transcript_coverage(&messages, server_message_tail, true);
                    (messages, coverage)
                }
                Err(error) => return Err(error),
            }
        }
    };
    Ok((
        last_sequence_id,
        db_message_selection,
        messages,
        server_message_tail,
        transcript_coverage,
    ))
}

async fn stream_aggregate_events(
    State(state): State<AppState>,
    Query(query): Query<super::product_conversations::ProductConversationListQuery>,
) -> Result<impl IntoResponse, AppError> {
    let changes = crate::db::list_write::subscribe();
    let snapshots =
        super::product_conversations::list_snapshots(state, query.lifecycle, changes).await?;
    Ok(super::sse::list_snapshot_stream(snapshots))
}

#[allow(clippy::too_many_lines)]
async fn stream_conversation(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<StreamConversationQuery>,
) -> Result<impl IntoResponse, AppError> {
    use crate::runtime::traits::{ActiveDirectTurn, RuntimeStopOccurrence};

    require_configured_owner_for_transcript(&state, &id).await?;
    let init_trace = SseInitTrace::new();
    if let Some(open_id) = query.open_id {
        init_trace.record_open_id(open_id);
    }
    let mut conversation_for_runtime = state.runtime.db().get_conversation(&id).await?;
    if conversation_for_runtime.service_tier == phoenix_core::domain::llm_types::ServiceTier::Fast
        && !named_coordinator_name(&state, &conversation_for_runtime)
            .await?
            .is_some_and(|name| state.runtime.named_model_is_pinned(&name))
    {
        let stale_model = conversation_for_runtime.model.clone();
        let stored_model = stale_model
            .clone()
            .unwrap_or_else(|| state.llm_registry.default_model_id());
        let model_id = state
            .llm_registry
            .resolve_model_id(&stored_model)
            .unwrap_or(stored_model);
        let pinned_route = state
            .runtime
            .db()
            .get_conversation_access_plan(&id)
            .await?
            .and_then(|plan| phoenix_llm::AccessPlanName::parse(&plan).ok())
            .map(|plan| phoenix_llm::RouteId::new(model_id.clone(), plan))
            .filter(|route| {
                state
                    .llm_registry
                    .get_execution_service(&route.model, route.plan.as_str())
                    .is_some()
            });
        let fast_supported = match pinned_route.as_ref() {
            Some(route) => state.llm_registry.supports_service_tier_for_route(
                route,
                phoenix_core::domain::llm_types::ServiceTier::Fast,
            ),
            None => state.llm_registry.supports_service_tier(
                &model_id,
                phoenix_core::domain::llm_types::ServiceTier::Fast,
            ),
        };
        if !fast_supported {
            let normalized = state
                .runtime
                .db()
                .compare_and_set_conversation_service_tier(
                    &id,
                    stale_model.as_deref(),
                    phoenix_core::domain::llm_types::ServiceTier::Fast,
                    phoenix_core::domain::llm_types::ServiceTier::Standard,
                )
                .await
                .map_err(|error| AppError::Internal(error.to_string()))?;
            if normalized {
                conversation_for_runtime.service_tier =
                    phoenix_core::domain::llm_types::ServiceTier::Standard;
                tracing::info!(
                    conv_id = %id,
                    model = %model_id,
                    "reset unsupported persisted Fast mode before SSE initialization"
                );
            } else {
                conversation_for_runtime = state.runtime.db().get_conversation(&id).await?;
            }
        }
    }

    // Reserve and subscribe the conversation's stable broadcaster before any
    // snapshot read or runtime materialization. The eventual runtime inherits
    // this broadcaster, so events cannot fall into a subscribe/start gap.
    let broadcaster_started = phoenix_time::Instant::now();
    let broadcast_tx = state.runtime.conversation_broadcaster(&id).await;
    init_trace.record_ms(
        "stream.broadcaster_reservation_ms",
        broadcaster_started.elapsed(),
    );
    tracing::debug!(
        conv_id = %id,
        receivers_before = broadcast_tx.receiver_count(),
        "SSE client subscribing"
    );
    let broadcast_rx = broadcast_tx.subscribe();

    // Runtime materialization is not part of transport readiness. Its
    // single-flight owner publishes any failure once on the reserved channel.
    if stream_state_starts_runtime(&conversation_for_runtime.state) {
        let runtime = Arc::clone(&state.runtime);
        let conversation_id = id.clone();
        tokio::spawn(async move {
            let _ = runtime.get_or_create(&conversation_id).await;
        });
    }

    // Snapshot the ReplayRing before the DB message read. The later DB read is
    // the durable catch-up for any persisted Message that commits before init is
    // constructed; live SSE covers events that commit after that read.
    let (
        pending_anchor_sequence_id,
        pending_truncated,
        highest_pending_seq,
        pending_events,
        cursor_replay_served,
    ) = snapshot_pending_for_stream(&broadcast_tx, &query);

    let live_before_read = state.runtime.live_conversation_state(&id).await;
    let transcript_started = phoenix_time::Instant::now();
    let db = state.runtime.db();
    let stable = stable_transcript_read(db, &id, |db, id, attempt| {
        let query = query.clone();
        Box::pin(async move {
            let value = read_stream_init_messages_with_tail(
                db,
                id,
                &query,
                cursor_replay_served,
                attempt,
                get_stream_last_sequence_id(db, id).await,
            )
            .await?;
            let (conversation, direct_stop) =
                db.get_conversation_with_active_runtime_turn(id).await?;
            let generation = conversation.transcript_generation;
            let opening = db
                .read_continuation_opening_at_snapshot(id, generation, value.3)
                .await
                .map_err(|error| match error {
                    crate::db::DbError::TranscriptSnapshotChanged => {
                        AppError::TranscriptSnapshotChanged
                    }
                    error => AppError::Internal(error.to_string()),
                })?;
            Ok((value, opening, conversation, direct_stop))
        })
    })
    .await?;
    let (stream_value, opening, conversation, direct_stop) = stable.value;
    let (
        last_sequence_id,
        db_message_selection,
        messages,
        _server_message_tail,
        transcript_coverage,
    ) = stream_value;
    init_trace.record_ms("stream.transcript_read_ms", transcript_started.elapsed());
    init_trace.record_message_count(messages.len());
    let highest_message_seq = match db_message_selection {
        StreamDbMessageSelection::None => last_sequence_id,
        StreamDbMessageSelection::Latest => {
            messages.iter().map(|m| m.sequence_id).max().unwrap_or(0)
        }
    };
    let init_seq = std::cmp::max(
        std::cmp::max(last_sequence_id, highest_pending_seq),
        highest_message_seq,
    );
    broadcast_tx.observe_seq(init_seq);

    let snapshot_context_window_size = messages
        .iter()
        .filter_map(|m| m.usage_data.as_ref())
        .next_back()
        .map(crate::db::UsageData::context_window_used);
    let context_window_size = if let Some(context_window_size) = snapshot_context_window_size {
        context_window_size
    } else {
        state
            .runtime
            .db()
            .get_latest_usage_data(&id)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .as_ref()
            .map_or(0, crate::db::UsageData::context_window_used)
    };

    let metadata_started = phoenix_time::Instant::now();
    // Derive project_name from the project's canonical_path (repo root dirname).
    let project_name = if let Some(ref project_id) = conversation.project_id {
        state.db.get_project(project_id).await.ok().and_then(|p| {
            std::path::Path::new(&p.canonical_path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
    } else {
        None
    };

    let runtime_stop = if let Some((turn_id, generation)) = direct_stop {
        Some(RuntimeStopOccurrence::Direct(ActiveDirectTurn {
            turn_id,
            generation,
        }))
    } else {
        let live_after_read = state.runtime.live_conversation_state(&id).await;
        match (live_before_read, live_after_read) {
            (Some(before), Some(after))
                if before == after
                    && before.phase == conversation.state
                    && before.updated_at == conversation.state_updated_at =>
            {
                before
                    .stop
                    .filter(|stop| matches!(stop, RuntimeStopOccurrence::Resident(_)))
            }
            _ => None,
        }
    };
    let mut init_conversation = enrich_conversation_with_seed(&state, &conversation, false).await?;
    let pr_cache_started = phoenix_time::Instant::now();
    init_conversation.cached_pr = cached_pr_summary_for_conversation(&state, &conversation).await?;
    init_trace.record_ms("stream.pr_cache_lookup_ms", pr_cache_started.elapsed());
    // The persisted PR association remains the offline/failure seed while the
    // live PR-status hook refreshes after init.
    if matches!(
        conversation.state,
        ConvState::Provisioning { .. }
            | ConvState::CreationFailed { .. }
            | ConvState::CreationCancelled { .. }
    ) {
        if let Ok(Some(job)) = state
            .runtime
            .db()
            .get_conversation_creation_job_for_conversation(&conversation.id)
            .await
        {
            let file_count = state
                .runtime
                .db()
                .get_conversation_creation_job_files(&job.id)
                .await
                .map(|files| files.len())
                .unwrap_or(0);
            let image_count = state
                .runtime
                .db()
                .get_conversation_creation_job_images(&job.id)
                .await
                .map(|images| images.len())
                .unwrap_or(0);
            init_conversation.creation_prompt = Some(creation_intent_display_text(
                &job.intent,
                image_count,
                file_count,
            ));
        }
    }

    init_trace.record_ms("stream.metadata_hydration_ms", metadata_started.elapsed());
    let steering_messages = state
        .runtime
        .db()
        .get_steering_queue(&id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    // Create init event with typed data -- serialization deferred to SSE layer
    let transcript = match transcript_coverage {
        crate::runtime::TranscriptCoverage::Complete => {
            crate::runtime::InitTranscript::Complete(messages)
        }
        crate::runtime::TranscriptCoverage::Tail => crate::runtime::InitTranscript::Tail(messages),
        crate::runtime::TranscriptCoverage::Preserve => crate::runtime::InitTranscript::Preserve,
    };
    let init_event = SseEvent::Init {
        opening: Some(opening.into()),
        sequence_id: init_seq,
        conversation: Box::new(init_conversation),
        runtime_stop,
        transcript_generation: conversation.transcript_generation,
        transcript,
        steering_messages,
        agent_working: conversation.is_agent_working(),
        presentation_mode: conv_presentation_mode(&conversation).to_string(),
        last_sequence_id: init_seq,
        stream_incarnation: broadcast_tx.stream_incarnation().to_string(),
        context_window_size,
        project_name,
        pending_anchor_sequence_id,
        pending_events,
        pending_truncated,
        sub_agent_activity: state.runtime.sub_agent_activity_snapshot(&id).await,
    };

    Ok(sse_stream(
        state.runtime.db().clone(),
        id,
        init_event,
        broadcast_rx,
        Some(init_trace),
        crate::api::sse::SseStreamAudience::Authenticated,
    ))
}

// ============================================================
// User Actions (REQ-API-004)
// ============================================================

async fn upload_conversation_attachments(
    State(state): State<AppState>,
    Path(id): Path<String>,
    multipart: Multipart,
) -> Result<Json<AttachmentUploadResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation(&id).await?;
    if named_coordinator_name(&state, &conversation)
        .await?
        .is_some()
    {
        return Err(AppError::Forbidden(
            "Named Coordinators do not accept attachments".into(),
        ));
    }
    let (_metadata, files) = read_multipart_attachments(&id, multipart).await?;
    if files.is_empty() {
        return Err(AppError::BadRequest(
            "No file attachments provided".to_string(),
        ));
    }
    Ok(Json(AttachmentUploadResponse { files }))
}

async fn send_chat(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ChatRequest>,
) -> Result<Json<ChatResponse>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission_guard = admission.lock().await;
    let service = crate::send_chat_service::SendChatApplicationService::new(
        state.db.clone(),
        state.runtime.clone(),
    );
    let outcome = service
        .send(crate::send_chat_service::SendChatRequest {
            conversation_id: id,
            origin: phoenix_core::domain::db_schema::InputOrigin::UserApi,
            text: req.text,
            message_id: req.message_id,
            images: req.images,
            files: req.files,
            user_agent: req.user_agent,
            expansion_policy: req.expansion_policy.into(),
        })
        .await
        .map_err(|error| match error {
            crate::send_chat_service::SendChatServiceError::NotFound(message) => {
                AppError::NotFound(message)
            }
            crate::send_chat_service::SendChatServiceError::AttachmentValidation(message)
            | crate::send_chat_service::SendChatServiceError::Dispatch(message) => {
                AppError::BadRequest(message)
            }
            crate::send_chat_service::SendChatServiceError::Busy => {
                AppError::Conflict(Box::new(ConflictErrorResponse::new(
                    "Conversation is already accepting another message; retry shortly.".to_string(),
                    "conversation_busy",
                )))
            }
            crate::send_chat_service::SendChatServiceError::HistoryUnavailable => {
                AppError::Conflict(Box::new(ConflictErrorResponse::new(
                    "Conversation is archived and unavailable for messaging.".to_string(),
                    "target_unavailable",
                )))
            }
            crate::send_chat_service::SendChatServiceError::Expansion {
                message,
                error_type,
                reference,
            } => AppError::UnprocessableEntity(ExpansionErrorResponse {
                error: message,
                error_type: error_type.to_string(),
                reference,
            }),
            crate::send_chat_service::SendChatServiceError::IdempotencyConflict => {
                AppError::Conflict(Box::new(ConflictErrorResponse::new(
                    "message_id was already used for a different target or payload".to_string(),
                    "idempotency_conflict",
                )))
            }
            crate::send_chat_service::SendChatServiceError::FederationSendAuthorityInactive => {
                AppError::Forbidden("Federation send authority is inactive.".to_string())
            }
            crate::send_chat_service::SendChatServiceError::Internal(message) => {
                AppError::Internal(message)
            }
        })?;

    Ok(Json(match outcome {
        crate::send_chat_service::SendChatOutcome::Delivered => ChatResponse {
            queued: true,
            steering: false,
            already_persisted: false,
        },
        crate::send_chat_service::SendChatOutcome::AlreadyPersisted => ChatResponse {
            queued: true,
            steering: false,
            already_persisted: true,
        },
        crate::send_chat_service::SendChatOutcome::QueuedAsSteering => ChatResponse {
            queued: true,
            steering: true,
            already_persisted: false,
        },
        crate::send_chat_service::SendChatOutcome::Rejected { message, code } => {
            return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                message, code,
            ))));
        }
    }))
}

pub(super) async fn cancel_active_direct_turn(
    state: &AppState,
    conversation_id: &str,
) -> Result<Option<phoenix_workflow::Materialization>, AppError> {
    cancel_active_direct_turn_with_source(state, conversation_id, None)
        .await
        .map(|turn| turn.map(|cancelled| cancelled.materialization))
}

async fn cancel_active_direct_turn_with_source(
    state: &AppState,
    conversation_id: &str,
    source: Option<phoenix_workflow::CancellationSource>,
) -> Result<Option<phoenix_workflow::DurableTurn>, AppError> {
    let repo = state.db.workflow_repository();
    let Some(turn) = repo
        .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
            conversation_id.to_string(),
        ))
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
    else {
        return Ok(None);
    };
    let span = tracing::Span::current();
    span.record("turn_id", turn.id.0);
    span.record("generation", turn.generation);
    let command = match source {
        Some(source) => phoenix_workflow::TurnCommand::CancelWithSource {
            turn_id: turn.id,
            expected_generation: turn.generation,
            source,
        },
        None => phoenix_workflow::TurnCommand::Cancel {
            turn_id: turn.id,
            expected_generation: turn.generation,
        },
    };
    repo.terminate_authoritative_turn(command)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?;
    Ok(Some(turn))
}

async fn load_active_direct_turn_authority(
    state: &AppState,
    conversation_id: &str,
) -> Result<Option<crate::runtime::traits::ActiveDirectTurn>, AppError> {
    let repo = state.db.workflow_repository();
    let turn = repo
        .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
            conversation_id.to_string(),
        ))
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?;
    let Some(turn) = turn else {
        return Ok(None);
    };
    let span = tracing::Span::current();
    span.record("turn_id", turn.id.0);
    span.record("generation", turn.generation);
    Ok(Some(crate::runtime::traits::ActiveDirectTurn {
        turn_id: turn.id,
        generation: turn.generation,
    }))
}

fn record_cancel_outcome(
    conversation_id: &str,
    observed_state: &ConvState,
    outcome: &'static str,
    direct_turn_action: &'static str,
) {
    let span = tracing::Span::current();
    span.record("observed_state", observed_state.variant_name());
    span.record("outcome", outcome);
    span.record("direct_turn_action", direct_turn_action);
    tracing::info!(
        conv_id = %conversation_id,
        observed_state = observed_state.variant_name(),
        outcome,
        direct_turn_action,
        "Conversation cancel resolved"
    );
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BoundStopRequest {
    expected_occurrence: String,
}

const EXACT_STOP_CONTENT_TYPE: &str = "application/vnd.phoenix.exact-stop+json";

enum StopOccurrence {
    Direct(crate::runtime::traits::ActiveDirectTurn),
    Creation(String),
    Resident(uuid::Uuid),
}

fn parse_stop_occurrence(body: &[u8]) -> Result<StopOccurrence, AppError> {
    let invalid = || AppError::BadRequest("Invalid Stop occurrence".into());
    let request: BoundStopRequest = serde_json::from_slice(body).map_err(|_| invalid())?;
    if let Some(job_id) = request.expected_occurrence.strip_prefix("creation:") {
        let id = uuid::Uuid::parse_str(job_id).map_err(|_| invalid())?;
        if id.to_string() != job_id {
            return Err(invalid());
        }
        return Ok(StopOccurrence::Creation(job_id.to_owned()));
    }
    if let Some(value) = request.expected_occurrence.strip_prefix("runtime:") {
        let id = uuid::Uuid::parse_str(value).map_err(|_| invalid())?;
        if id.to_string() != value {
            return Err(invalid());
        }
        return Ok(StopOccurrence::Resident(id));
    }
    let (turn_id, generation) = request
        .expected_occurrence
        .split_once(':')
        .ok_or_else(invalid)?;
    let turn_id = turn_id.parse::<u64>().map_err(|_| invalid())?;
    let generation = generation.parse::<u64>().map_err(|_| invalid())?;
    if turn_id == 0 || request.expected_occurrence != format!("{turn_id}:{generation}") {
        return Err(invalid());
    }
    Ok(StopOccurrence::Direct(
        crate::runtime::traits::ActiveDirectTurn {
            turn_id: phoenix_workflow::TurnAuthorityId(turn_id),
            generation,
        },
    ))
}

fn cancel_conversation_route(
    state: State<AppState>,
    id: Path<String>,
    ingress: Option<Extension<super::auth::OwnerIngress>>,
    request: axum::extract::Request,
) -> BoxFuture<'static, Result<Json<CancelResponse>, AppError>> {
    Box::pin(async move {
        let exact_stop = request
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .is_some_and(|header| {
                header.to_str().is_ok_and(|value| {
                    value.split(';').next().is_some_and(|media_type| {
                        media_type
                            .trim()
                            .eq_ignore_ascii_case(EXACT_STOP_CONTENT_TYPE)
                    })
                })
            });
        let expected = if exact_stop {
            let body = axum::body::to_bytes(request.into_body(), 256)
                .await
                .map_err(|_| AppError::BadRequest("Invalid Stop occurrence".into()))?;
            Some(parse_stop_occurrence(&body)?)
        } else {
            None
        };
        cancel_conversation_boxed_body(state, id, ingress.map(|Extension(proof)| proof), expected)
            .await
    })
}

#[cfg(test)]
fn cancel_conversation(
    state: State<AppState>,
    id: Path<String>,
) -> BoxFuture<'static, Result<Json<CancelResponse>, AppError>> {
    Box::pin(cancel_conversation_boxed_body(state, id, None, None))
}

#[allow(clippy::too_many_lines)]
async fn cancel_conversation_boxed_body(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ingress: Option<super::auth::OwnerIngress>,
    expected: Option<StopOccurrence>,
) -> Result<Json<CancelResponse>, AppError> {
    let span = crate::logging::conversation_cancel_span(&id);
    let result = cancel_conversation_inner(state, id, ingress, expected)
        .instrument(span.clone())
        .await;
    if let Err(error) = &result {
        let (outcome, is_server_error) = match error {
            AppError::Conflict(_) => ("rejected_state", false),
            AppError::NotFound(_) => ("not_found", false),
            AppError::BadRequest(_)
            | AppError::TypedBadRequest { .. }
            | AppError::Forbidden(_)
            | AppError::UnprocessableEntity(_) => ("request_error", false),
            AppError::Internal(_)
            | AppError::Unavailable(_)
            | AppError::TypedInternal { .. }
            | AppError::TranscriptSnapshotChanged => ("server_error", true),
        };
        span.record("outcome", outcome);
        if is_server_error {
            span.record("otel.status_code", "ERROR");
            tracing::warn!(parent: &span, error = ?error, "Conversation cancel failed");
        } else {
            tracing::info!(parent: &span, error = ?error, outcome, "Conversation cancel rejected");
        }
    }
    result
}

#[allow(clippy::too_many_lines)]
async fn cancel_conversation_inner(
    state: AppState,
    id: String,
    ingress: Option<super::auth::OwnerIngress>,
    expected: Option<StopOccurrence>,
) -> Result<Json<CancelResponse>, AppError> {
    use super::auth::OwnerIngress;
    use crate::state_machine::event::CancelCause;
    use phoenix_workflow::CancellationSource;

    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission_guard = admission.lock().await;
    let conversation = state.runtime.db().get_conversation(&id).await?;
    if let Some(name) = named_coordinator_name(&state, &conversation).await? {
        super::product_conversations::require_configured_coordinator_auth(&state)?;
        if state.db.has_pending_continuation_opening(&id).await? {
            return Err(named_opening_pending_conflict());
        }
        if !state.named_coordinator_enabled(&name) {
            return Err(AppError::NotFound(id));
        }
    }
    if expected.is_some() && ingress.is_none() {
        return Err(AppError::Forbidden("Owner Stop required".into()));
    }
    #[cfg(unix)]
    let managed_request = if matches!(
        &expected,
        Some(StopOccurrence::Direct(_) | StopOccurrence::Resident(_))
    ) {
        state
            .runtime
            .managed_stop_member_request(&id)
            .await
            .map_err(AppError::Internal)?
    } else {
        None
    };
    #[cfg(not(unix))]
    let managed_request: Option<String> = None;
    if managed_request.is_none() {
        require_ordinary_mutation_admission(&state, &id, "conversation cancellation").await?;
    }
    if let Some(StopOccurrence::Direct(expected)) = expected {
        let matched = load_active_direct_turn_authority(&state, &id)
            .await?
            .as_ref()
            == Some(&expected);
        let applied = if matched {
            #[cfg(unix)]
            let applied = if let Some(request_id) = managed_request.as_deref() {
                state
                    .runtime
                    .stop_observed_managed_runtime(
                        &id,
                        request_id,
                        crate::runtime::traits::RuntimeStopOccurrence::Direct(expected),
                        matches!(ingress, Some(OwnerIngress::CredentialVerified)),
                    )
                    .await
                    .map_err(AppError::Internal)?
            } else {
                state
                    .runtime
                    .stop_observed_direct_turn(
                        &id,
                        expected,
                        matches!(ingress, Some(OwnerIngress::CredentialVerified)),
                    )
                    .await
                    .map_err(AppError::Internal)?
            };
            #[cfg(not(unix))]
            let applied = state
                .runtime
                .stop_observed_direct_turn(
                    &id,
                    expected,
                    matches!(ingress, Some(OwnerIngress::CredentialVerified)),
                )
                .await
                .map_err(AppError::Internal)?;
            applied
        } else {
            false
        };
        record_cancel_outcome(
            &id,
            &conversation.state,
            if applied {
                "runtime_cancel_requested"
            } else {
                "no_op"
            },
            if matched { "observed" } else { "mismatched" },
        );
        return Ok(Json(CancelResponse {
            ok: true,
            no_op: !applied,
        }));
    }
    if let Some(StopOccurrence::Resident(occurrence)) = expected {
        #[cfg(unix)]
        let applied = if let Some(request_id) = managed_request.as_deref() {
            state
                .runtime
                .stop_observed_managed_runtime(
                    &id,
                    request_id,
                    crate::runtime::traits::RuntimeStopOccurrence::Resident(occurrence),
                    matches!(ingress, Some(OwnerIngress::CredentialVerified)),
                )
                .await
                .map_err(AppError::Internal)?
        } else {
            state
                .runtime
                .stop_observed_runtime(&id, CancelCause::OwnerRuntimeStop { occurrence })
                .await
                .map_err(AppError::Internal)?
        };
        #[cfg(not(unix))]
        let applied = state
            .runtime
            .stop_observed_runtime(&id, CancelCause::OwnerRuntimeStop { occurrence })
            .await
            .map_err(AppError::Internal)?;
        record_cancel_outcome(
            &id,
            &conversation.state,
            if applied {
                "runtime_cancel_requested"
            } else {
                "no_op"
            },
            if applied { "observed" } else { "mismatched" },
        );
        return Ok(Json(CancelResponse {
            ok: true,
            no_op: !applied,
        }));
    }
    let creation_job = match expected {
        Some(StopOccurrence::Creation(job_id)) => Some(job_id),
        None => None,
        Some(StopOccurrence::Direct(_) | StopOccurrence::Resident(_)) => unreachable!(),
    };
    if let Some(expected_job) = &creation_job {
        if !matches!(&conversation.state, ConvState::Provisioning { job_id, .. } if job_id == expected_job)
        {
            record_cancel_outcome(&id, &conversation.state, "no_op", "mismatched");
            return Ok(Json(CancelResponse {
                ok: true,
                no_op: true,
            }));
        }
    }
    if matches!(conversation.state, ConvState::Provisioning { .. }) {
        let mut admitted = state.runtime.acquire_local_authority_pass().map_err(|()| {
            AppError::Internal(
                "conversation creation cancellation rejected after fatal local authority closure"
                    .to_string(),
            )
        })?;
        let db = state.runtime.db();
        let now = phoenix_time::utc_now();
        if let Some(job_id) = creation_job {
            if !db
                .cancel_observed_conversation_creation(&id, &job_id, now)
                .await
                .map_err(|error| AppError::Internal(error.to_string()))?
            {
                record_cancel_outcome(&id, &conversation.state, "no_op", "mismatched");
                return Ok(Json(CancelResponse {
                    ok: true,
                    no_op: true,
                }));
            }
        } else {
            db.cancel_conversation_creation(&id, now)
                .await
                .map_err(|error| AppError::Internal(error.to_string()))?;
        }
        let cancelled = state
            .runtime
            .db()
            .get_conversation(&id)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let broadcast_tx = state.runtime.conversation_broadcaster(&id).await;
        let cancelled_state = cancelled.state.clone();
        let state_updated_at = cancelled.state_updated_at;
        let _ = broadcast_tx
            .admitted_publication(&mut admitted)
            .state_change(
                cancelled_state.clone(),
                cancelled_state.presentation_mode().to_string(),
                state_updated_at,
            );
        state
            .runtime
            .evict_runtime(&id, crate::runtime::EvictionReason::CreationProvisioned)
            .await;
        state.runtime.kick_creation_worker();
        record_cancel_outcome(
            &id,
            &conversation.state,
            "creation_cancelled",
            "not_applicable",
        );
        return Ok(Json(CancelResponse {
            ok: true,
            no_op: false,
        }));
    }

    let effective_state = state
        .runtime
        .effective_conversation_state(&id)
        .await
        .unwrap_or_else(|| conversation.state.clone());
    tracing::Span::current().record("observed_state", effective_state.variant_name());

    if matches!(effective_state, ConvState::Idle) || effective_state.is_terminal() {
        let source = ingress.map(|proof| match proof {
            OwnerIngress::CredentialVerified => CancellationSource::OwnerAuthenticatedStop,
            OwnerIngress::Passwordless => CancellationSource::OwnerChannelStop,
        });
        let cancelled_direct_turn =
            cancel_active_direct_turn_with_source(&state, &id, source).await?;
        let runtime_cause = match (ingress, &cancelled_direct_turn) {
            (Some(proof), Some(turn)) => Some(CancelCause::OwnerStop {
                turn_id: turn.id.0,
                generation: turn.generation,
                authenticated: matches!(proof, OwnerIngress::CredentialVerified),
            }),
            (Some(_), None) => None,
            (None, _) => Some(CancelCause::UserRequested),
        };
        let runtime_busy = state
            .runtime
            .effective_conversation_state(&id)
            .await
            .is_some_and(|state| state.is_busy());
        if let Some(cause) = runtime_cause.filter(|_| runtime_busy) {
            let handle = state.runtime.get_or_create(&id).await.map_err(|error| {
                AppError::Internal(format!("failed to get conversation runtime: {error}"))
            })?;
            handle
                .event_tx
                .send(Event::UserCancel {
                    reason: None,
                    cause,
                })
                .await
                .map_err(|error| {
                    AppError::Internal(format!("failed to send cancel event: {error}"))
                })?;
            record_cancel_outcome(
                &id,
                &effective_state,
                "runtime_cancel_requested_after_turn_cancel",
                "cancelled",
            );
            return Ok(Json(CancelResponse {
                ok: true,
                no_op: false,
            }));
        }
        if matches!(effective_state, ConvState::Idle) {
            match state.runtime.wake_deferred_steering(&id).await {
                Ok(
                    crate::runtime::SteeringWakeOutcome::Applied
                    | crate::runtime::SteeringWakeOutcome::NothingToDrain,
                ) => {}
                Ok(crate::runtime::SteeringWakeOutcome::Conflict) => {
                    return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                        "Deferred steering could not be reconciled with the current conversation state",
                        "steering_wake_conflict",
                    ))));
                }
                Ok(crate::runtime::SteeringWakeOutcome::DispatchFailed) => {
                    return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                        "Deferred steering committed, but its LLM request could not start",
                        "steering_wake_dispatch_failed",
                    ))));
                }
                Err(error) => {
                    return Err(AppError::Internal(format!(
                        "failed to wake steering queue: {error}"
                    )));
                }
            }
        }
        if cancelled_direct_turn.is_none() {
            tracing::debug!(
                conv_id = %id,
                state = effective_state.variant_name(),
                "cancel no-op: conversation has nothing in flight"
            );
        }
        record_cancel_outcome(
            &id,
            &effective_state,
            if cancelled_direct_turn.is_some() {
                "direct_turn_cancelled"
            } else {
                "no_op"
            },
            if cancelled_direct_turn.is_some() {
                "cancelled"
            } else {
                "absent"
            },
        );
        return Ok(Json(CancelResponse {
            ok: true,
            no_op: cancelled_direct_turn.is_none(),
        }));
    }

    if !effective_state.allows_user_cancel() {
        return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
            format!(
                "Conversation cannot be cancelled while in {} state",
                effective_state.variant_name()
            ),
            "cannot_cancel_state",
        ))));
    }

    let (direct_turn_action, cause) = match load_active_direct_turn_authority(&state, &id).await {
        Ok(Some(turn)) => (
            "observed",
            ingress.map_or(CancelCause::UserRequested, |proof| CancelCause::OwnerStop {
                turn_id: turn.turn_id.0,
                generation: turn.generation,
                authenticated: matches!(proof, OwnerIngress::CredentialVerified),
            }),
        ),
        Ok(None) => ("absent", CancelCause::UserRequested),
        Err(error) => {
            tracing::warn!(
                conv_id = %id,
                ?error,
                "Active direct-turn lookup failed while enriching cancellation telemetry"
            );
            ("lookup_failed", CancelCause::UserRequested)
        }
    };
    tracing::Span::current().record("direct_turn_action", direct_turn_action);

    state
        .runtime
        .send_event(
            &id,
            Event::UserCancel {
                reason: None,
                cause,
            },
        )
        .await
        .map_err(|error| {
            AppError::Internal(format!(
                "failed to dispatch conversation cancellation: {error}"
            ))
        })?;

    record_cancel_outcome(
        &id,
        &effective_state,
        "runtime_cancel_requested",
        direct_turn_action,
    );

    Ok(Json(CancelResponse {
        ok: true,
        no_op: false,
    }))
}

pub(crate) fn map_ordinary_mutation_admission(
    admission: &phoenix_db::MessageTargetAdmission,
    operation: &str,
) -> Result<(), AppError> {
    match admission {
        phoenix_db::MessageTargetAdmission::Aggregate(
            phoenix_db::ProductConversationAdmission::Accepted { .. },
        )
        | phoenix_db::MessageTargetAdmission::StandaloneAvailable => Ok(()),
        phoenix_db::MessageTargetAdmission::Aggregate(
            phoenix_db::ProductConversationAdmission::History(_),
        )
        | phoenix_db::MessageTargetAdmission::StandaloneArchived => {
            Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                format!("Conversation is unavailable for {operation}"),
                "target_unavailable",
            ))))
        }
    }
}

pub(crate) fn map_admission_db_error(error: DbError) -> AppError {
    error.into()
}

pub(super) async fn require_ordinary_mutation_admission(
    state: &AppState,
    id: &str,
    operation: &str,
) -> Result<(), AppError> {
    let admission = state
        .runtime
        .db()
        .message_target_admission(id)
        .await
        .map_err(map_admission_db_error)?;
    map_ordinary_mutation_admission(&admission, operation)?;
    if state
        .runtime
        .db()
        .conversation_has_project_mapping(id)
        .await
        .map_err(map_admission_db_error)?
    {
        return Err(AppError::BadRequest(format!(
            "Conversation is unavailable for {operation}"
        )));
    }
    Ok(())
}

async fn admit_model_change(state: &AppState, id: &str) -> Result<(), AppError> {
    require_ordinary_mutation_admission(state, id, "model changes").await
}

/// Upgrade a conversation's model (e.g., from 200k to 1M context).
/// Allowed from `Idle`, `Error`, or `RecoverableContinuationFailure` -- cannot
/// upgrade while an LLM request, tool execution, or other operation is in flight (see
/// `ConvState::allows_model_change`).
#[allow(clippy::too_many_lines)]
async fn upgrade_conversation_model(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpgradeModelRequest>,
) -> Result<Json<SuccessResponse>, AppError> {
    let named = enabled_named_transcript_name(&state, &id).await?;
    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission = admission.lock().await;

    if let Some(name) = named {
        if state.db.has_pending_continuation_opening(&id).await? {
            return Err(named_opening_pending_conflict());
        }
        if state.runtime.named_model_is_pinned(&name) {
            return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                "The operator pins this Named Coordinator's model route; its model, access plan, effort, and service tier cannot be changed here.",
                "named_model_pinned",
            ))));
        }
    }

    // Validate conversation exists and is in a state that allows model change
    let conv = state.runtime.db().get_conversation(&id).await?;
    let old_effective_model = conv
        .model
        .clone()
        .unwrap_or_else(|| state.llm_registry.default_model_id());
    let old_plan = match state.runtime.db().get_conversation_access_plan(&id).await? {
        Some(plan) => Some(plan),
        None => state
            .runtime
            .unpinned_access_plan_choice(&id, &old_effective_model)
            .await
            .map_err(AppError::Internal)?,
    };
    let model_changed = old_effective_model != req.model;
    let target_plan = resolve_upgrade_access_plan(
        &state.llm_registry,
        &req.model,
        req.access_plan.as_deref(),
        (!model_changed).then_some(old_plan.as_deref()).flatten(),
    )
    .map_err(AppError::BadRequest)?;
    let plan_changed = old_plan.as_deref() != Some(target_plan.as_str());
    let route = phoenix_llm::RouteId::new(req.model.clone(), target_plan.clone());
    if let crate::api::types::EffortUpdate::Set(effort) = req.effort {
        if !state.llm_registry.supports_effort_for_route(&route, effort) {
            return Err(AppError::BadRequest(format!(
                "Effort '{effort}' is not supported by model '{}' via access plan '{target_plan}'",
                req.model
            )));
        }
    }

    admit_model_change(&state, &id).await?;

    let effective_state = state
        .runtime
        .effective_conversation_state(&id)
        .await
        .unwrap_or_else(|| conv.state.clone());
    if !effective_state.allows_model_change() {
        return Err(AppError::BadRequest(format!(
            "Cannot change model while conversation is {} -- finish or cancel the current operation first",
            effective_state.variant_name()
        )));
    }

    let next_effort = match req.effort {
        crate::api::types::EffortUpdate::Omitted => match conv.effort {
            Some(effort) if state.llm_registry.supports_effort_for_route(&route, effort) => {
                Some(effort)
            }
            Some(effort) => {
                return Err(AppError::BadRequest(format!(
                    "Effort '{effort}' is not supported by model '{}' via access plan '{target_plan}'; send effort: null to reset or provide a compatible replacement",
                    req.model
                )));
            }
            None => None,
        },
        crate::api::types::EffortUpdate::Reset => None,
        crate::api::types::EffortUpdate::Set(effort) => Some(effort),
    };

    let requested_service_tier = req.service_tier.unwrap_or(conv.service_tier);
    let next_service_tier = match state
        .llm_registry
        .effective_service_tier_for_route(&route, requested_service_tier)
    {
        phoenix_core::domain::llm_types::EffectiveServiceTier::Fast => {
            phoenix_core::domain::llm_types::ServiceTier::Fast
        }
        phoenix_core::domain::llm_types::EffectiveServiceTier::Standard => {
            if requested_service_tier == phoenix_core::domain::llm_types::ServiceTier::Fast
                && req.service_tier.is_some()
            {
                return Err(AppError::BadRequest(format!(
                    "Fast mode is not supported by model '{}' via access plan '{target_plan}'",
                    req.model
                )));
            }
            phoenix_core::domain::llm_types::ServiceTier::Standard
        }
    };

    let capacity_replan_request = match &effective_state {
        ConvState::RecoverableContinuationFailure { failure }
            if failure.error_kind == crate::db::ErrorKind::ContextCapacityConflict
                && (model_changed || plan_changed) =>
        {
            let transition =
                phoenix_state_machine::transition::replan_continuation_failure(failure);
            match transition.new_state {
                phoenix_core::domain::sm_state::CoreState::AwaitingContinuation { request } => {
                    Some(request)
                }
                _ => {
                    return Err(AppError::Internal(
                        "Continuation replan did not produce its required request owner"
                            .to_string(),
                    ));
                }
            }
        }
        _ => None,
    };

    // Update in DB
    state
        .runtime
        .db()
        .update_conversation_model_and_effort_with_replan(
            &id,
            &req.model,
            next_effort,
            next_service_tier,
            target_plan.as_str(),
            capacity_replan_request.as_ref(),
        )
        .await
        .map_err(|error| match error {
            DbError::NamedCoordinatorStaleHead => {
                AppError::Conflict(Box::new(ConflictErrorResponse::new(
                    "Resolve the current Coordinator transcript before changing its model",
                    "stale_head",
                )))
            }
            DbError::NamedCoordinatorOpeningPending => named_opening_pending_conflict(),
            other => AppError::Internal(other.to_string()),
        })?;

    // Evict the active runtime so it gets recreated with the new model
    state
        .runtime
        .evict_runtime(
            &id,
            crate::runtime::EvictionReason::ModelUpgrade {
                model_changed: model_changed || plan_changed,
            },
        )
        .await;

    if capacity_replan_request.is_some() {
        state
            .runtime
            .get_or_create(&id)
            .await
            .map_err(AppError::BadRequest)?;
    }

    tracing::info!(
        conv_id = %id,
        old_model = conv.model.as_deref().unwrap_or("default"),
        new_model = %req.model,
        old_access_plan = old_plan.as_deref().unwrap_or("none"),
        new_access_plan = %target_plan,
        service_tier = %next_service_tier,
        "Conversation model upgraded"
    );

    Ok(Json(SuccessResponse { success: true }))
}

/// Plan an upgrade targets. `current_plan` is the conversation's plan when the
/// model is unchanged; an omitted request keeps it while it still has a route.
fn resolve_upgrade_access_plan(
    registry: &phoenix_llm::ModelRegistry,
    model: &str,
    requested: Option<&str>,
    current_plan: Option<&str>,
) -> Result<phoenix_llm::AccessPlanName, String> {
    if requested.is_some() {
        return crate::conversation_actions::resolve_requested_access_plan(
            registry, model, requested,
        );
    }
    let Some(current) = current_plan else {
        return crate::conversation_actions::resolve_requested_access_plan(registry, model, None);
    };
    let plans = registry.plans_for_model(model);
    if plans.is_empty() && registry.get_execution_service(model, current).is_none() {
        return crate::conversation_actions::resolve_requested_access_plan(registry, model, None);
    }
    if registry.get_execution_service(model, current).is_some() {
        if let Some(plan) = plans.iter().find(|plan| plan.as_str() == current) {
            return Ok(plan.clone());
        }
        return phoenix_llm::AccessPlanName::parse(current);
    }
    Err(crate::conversation_actions::choose_access_plan_message(
        model, current, &plans,
    ))
}

fn continuation_operation_id(state: ConvState) -> String {
    match state {
        ConvState::RecoverableContinuationFailure { failure } => failure.request.operation_id,
        _ => uuid::Uuid::new_v4().to_string(),
    }
}

/// Manually trigger context continuation (REQ-BED-023)
async fn list_continuation_handoff_candidates(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<crate::db::ContinuationHandoffCandidate>>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    state.db.get_conversation(&id).await?;
    state
        .db
        .continuation_handoff_candidates(&id)
        .await
        .map(Json)
        .map_err(|error| AppError::Internal(error.to_string()))
}

async fn review_continuation_handoff(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<crate::api::types::HandoffReviewRequest>,
) -> Result<Json<crate::runtime::HandoffReviewResponse>, AppError> {
    if require_enabled_named_transcript(&state, &id).await?
        && (req.shorten
            || !matches!(
                req.source,
                crate::api::ContinueHandoffSource::Summary { .. }
            ))
    {
        return Err(AppError::BadRequest(
            "Named Coordinators can only review an exact generated summary without shortening"
                .into(),
        ));
    }
    let parent = state.db.get_conversation(&id).await?;
    let _product_admission = state
        .runtime
        .lock_product_message_admission(parent.product_conversation_id.as_str())
        .await;
    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission = admission.lock().await;
    require_ordinary_mutation_admission(&state, &id, "handoff review").await?;
    if req.handoff.trim().is_empty() {
        return Err(AppError::BadRequest(
            "Handoff must not be empty".to_string(),
        ));
    }
    let parent = state.db.get_conversation(&id).await?;
    let opening_authority = match &req.source {
        crate::api::types::ContinueHandoffSource::Manual => phoenix_core::domain::product_conversation::ContinuationOpeningAuthority::UserAuthorizedInstruction,
        crate::api::types::ContinueHandoffSource::Summary { .. } | crate::api::types::ContinueHandoffSource::Candidate { .. } => phoenix_core::domain::product_conversation::ContinuationOpeningAuthority::GeneratedPredecessorContext,
    };
    let source_candidate_id = match &req.source {
        crate::api::types::ContinueHandoffSource::Manual => None,
        crate::api::types::ContinueHandoffSource::Candidate { candidate_id } => {
            let candidates = state
                .db
                .continuation_handoff_candidates(&id)
                .await
                .map_err(|error| AppError::Internal(error.to_string()))?;
            if !candidates.iter().any(|candidate| {
                &candidate.id == candidate_id
                    && candidate.text == req.handoff
                    && candidate.origin.is_generated()
                    && candidate.origin.revision().is_current_for(&parent)
            }) {
                return Err(AppError::BadRequest(
                    "Shortening source must match its current retained candidate".to_string(),
                ));
            }
            Some(candidate_id.clone())
        }
        crate::api::types::ContinueHandoffSource::Summary { message_id } => {
            let message = state
                .db
                .get_message_by_id_in_conversation(&id, message_id)
                .await
                .map_err(|error| AppError::BadRequest(error.to_string()))?;
            if !matches!(&parent.state, ConvState::ContextExhausted { summary } if summary == &req.handoff)
                || !matches!(message.content, crate::db::MessageContent::Continuation(content) if content.summary == req.handoff)
            {
                return Err(AppError::BadRequest(
                    "Shortening source must match its current generated summary".to_string(),
                ));
            }
            None
        }
    };
    state
        .runtime
        .review_continuation_handoff_with_source(
            &id,
            req.handoff,
            req.shorten,
            source_candidate_id,
            opening_authority,
        )
        .await
        .map(Json)
        .map_err(AppError::BadRequest)
}

async fn trigger_continuation(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SuccessResponse>, AppError> {
    let named = require_enabled_named_transcript(&state, &id).await?;
    let parent = state.db.get_conversation(&id).await?;
    let _product_admission = state
        .runtime
        .lock_product_message_admission(parent.product_conversation_id.as_str())
        .await;
    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission = admission.lock().await;
    if named && state.db.has_pending_continuation_opening(&id).await? {
        return Err(named_opening_pending_conflict());
    }
    if named {
        let conversation = state.db.get_conversation(&id).await?;
        if let Some(name) = named_coordinator_name(&state, &conversation).await? {
            if state
                .runtime
                .check_named_model_pin(&name, &conversation)
                .await
                .is_err()
            {
                return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                    "The configured model route for this Named Coordinator is unavailable.",
                    "named_model_unavailable",
                ))));
            }
        }
    }
    require_ordinary_mutation_admission(&state, &id, "continuation retry").await?;
    let effective_state = match state.runtime.effective_conversation_state(&id).await {
        Some(runtime_state) => runtime_state,
        None => state.runtime.db().get_conversation(&id).await?.state,
    };
    let operation_id = continuation_operation_id(effective_state);
    state
        .runtime
        .admit_continuation_retry(&id, operation_id)
        .await
        .map_err(AppError::BadRequest)?;

    Ok(Json(SuccessResponse { success: true }))
}

#[cfg(test)]
mod continuation_operation_id_tests {
    use super::*;

    #[test]
    fn retained_failure_reuses_durable_operation_id() {
        let state = ConvState::RecoverableContinuationFailure {
            failure: phoenix_core::domain::sm_state::RecoverableContinuationFailure {
                request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                    operation_id: "durable-operation".to_string(),
                    rejected_tool_calls: Vec::new(),
                    attempt: 1,
                },
                error_kind: crate::db::ErrorKind::ServerError,
                message: "failed".to_string(),
            },
        };

        assert_eq!(continuation_operation_id(state), "durable-operation");
    }
}

fn map_steering_cancel_error(error: DbError) -> AppError {
    match error {
        DbError::NamedCoordinatorStaleHead => {
            AppError::Conflict(Box::new(ConflictErrorResponse::new(
                "Resolve the current Coordinator transcript before cancelling",
                "stale_head",
            )))
        }
        DbError::NamedCoordinatorOpeningPending => named_opening_pending_conflict(),
        other => AppError::Internal(other.to_string()),
    }
}

/// Cancel a specific queued steering message (task 01001).
///
/// Removes the entry with the given `message_id` from the conversation's
/// steering queue and persists the change. Returns 404 if the conversation or
/// message is not found. Returns 200 (success: true) if the message was removed
/// or was already absent (idempotent).
async fn cancel_steering_message(
    State(state): State<AppState>,
    Path((id, message_id)): Path<(String, String)>,
) -> Result<Json<SuccessResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation(&id).await?;
    if let Some(name) = named_coordinator_name(&state, &conversation).await? {
        super::product_conversations::require_configured_coordinator_auth(&state)?;
        if !state
            .db
            .is_current_named_coordinator_transcript(&conversation.product_conversation_id, &id)
            .await?
        {
            return Err(map_steering_cancel_error(
                DbError::NamedCoordinatorStaleHead,
            ));
        }
        if !state.named_coordinator_enabled(&name) {
            return Err(AppError::NotFound(id));
        }
    }

    // Serialize removal and publication with queue admission. This preserves
    // one durable mutation order and prevents a cancel event from overtaking
    // an append event for the same conversation.
    let removed = {
        let _acceptance_guard = state.runtime.lock_message_acceptance(&id).await;
        let _projection_guard = state.runtime.lock_steering_projection(&id).await;

        // Delete the entry directly (cascading its attachments). Idempotent retries
        // return success but do not publish a second cancellation projection.
        let removed = state
            .runtime
            .db()
            .remove_steering_entry(&id, &message_id)
            .await
            .map_err(map_steering_cancel_error)?;

        if removed {
            let broadcaster = state.runtime.conversation_broadcaster(&id).await;
            let cancelled_message_id = message_id.clone();
            let _ =
                broadcaster.send_live_projection(|sequence_id| SseEvent::SteerMessageCancelled {
                    sequence_id,
                    message_id: cancelled_message_id,
                });
        }
        removed
    };

    // Executor removal is independently idempotent and runs even when the DB
    // row was already absent. This repairs an interrupted earlier handler that
    // committed the delete but did not reach its in-memory notification. The
    // projection gate is released before this bounded send because the executor
    // takes the same gate while draining.
    if let Some(handle) = state.runtime.try_get_handle(&id).await {
        let _ = handle
            .event_tx
            .send(Event::CancelSteerMessage {
                message_id: message_id.clone(),
            })
            .await;
    }

    tracing::info!(conv_id = %id, %message_id, removed, "Steering cancellation settled");

    Ok(Json(SuccessResponse { success: true }))
}

#[cfg(test)]
use crate::continuation_service::{
    automatic_retry_phase_for_turn_state, continuation_expansion_policy, continuation_message_id,
};

async fn continue_conversation(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ContinueConversationRequest>,
) -> Result<Json<ContinueConversationResponse>, AppError> {
    if require_enabled_named_transcript(&state, &id).await?
        && state.db.has_pending_continuation_opening(&id).await?
    {
        return Err(named_opening_pending_conflict());
    }
    crate::continuation_service::ContinuationApplicationService::new(state.runtime)
        .continue_manual(&id, req)
        .await
        .map(Json)
}
async fn retry_continuation_opening(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ContinueConversationResponse>, AppError> {
    require_enabled_named_transcript(&state, &id).await?;
    crate::continuation_service::ContinuationApplicationService::new(state.runtime)
        .retry_pending_opening(&id)
        .await
        .map(Json)
}

// ============================================================
// User Question Response (REQ-AUQ-003)
// ============================================================

#[derive(Deserialize)]
struct RespondToQuestionPayload {
    #[serde(default)]
    request_id: Option<crate::state_machine::state::QuestionRequestId>,
    answers: std::collections::HashMap<String, String>,
    #[serde(default)]
    annotations:
        Option<std::collections::HashMap<String, crate::state_machine::state::QuestionAnnotation>>,
}

#[derive(Deserialize)]
struct DismissQuestionPayload {
    #[serde(default)]
    request_id: Option<crate::state_machine::state::QuestionRequestId>,
}

pub(crate) fn validate_question_request_identity(
    pending: Option<&crate::state_machine::state::QuestionRequestId>,
    submitted: Option<&crate::state_machine::state::QuestionRequestId>,
) -> Result<(), AppError> {
    if pending == submitted {
        return Ok(());
    }
    let (message, error_type) = if pending.is_some() && submitted.is_none() {
        (
            "This question requires a request identity. Update Phoenix or answer it from the web client.",
            "question_request_identity_required",
        )
    } else {
        (
            "This question is no longer current. Reload before answering or dismissing it.",
            "stale_question_request",
        )
    };
    Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
        message, error_type,
    ))))
}

#[cfg(test)]
mod question_request_identity_tests {
    use super::*;
    use crate::state_machine::state::QuestionRequestId;

    #[test]
    fn identity_validation_preserves_legacy_and_requires_exact_new_identity() {
        let current = QuestionRequestId::new();
        let stale = QuestionRequestId::new();

        assert!(validate_question_request_identity(None, None).is_ok());
        assert!(validate_question_request_identity(Some(&current), Some(&current)).is_ok());

        let missing = validate_question_request_identity(Some(&current), None).unwrap_err();
        let AppError::Conflict(missing) = missing else {
            panic!("missing identity must be a conflict");
        };
        assert_eq!(missing.error_type, "question_request_identity_required");
        assert!(missing.error.contains("Update Phoenix"));
        assert!(missing.error.contains("web client"));

        let mismatch =
            validate_question_request_identity(Some(&current), Some(&stale)).unwrap_err();
        let AppError::Conflict(mismatch) = mismatch else {
            panic!("stale identity must be a conflict");
        };
        assert_eq!(mismatch.error_type, "stale_question_request");
    }

    #[test]
    fn empty_dismiss_payload_deserializes_as_legacy_absence() {
        let payload: Option<DismissQuestionPayload> = None;
        assert!(payload.is_none());
        let json: DismissQuestionPayload = serde_json::from_str("{}").unwrap();
        assert_eq!(json.request_id, None);
    }
}

async fn respond_to_question(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<RespondToQuestionPayload>,
) -> Result<Json<SuccessResponse>, AppError> {
    require_enabled_named_transcript(&state, &id).await?;
    crate::send_chat_service::SendChatApplicationService::new(
        state.db.clone(),
        state.runtime.clone(),
    )
    .respond_to_question(&id, req.request_id, req.answers, req.annotations, None)
    .await?;

    Ok(Json(SuccessResponse { success: true }))
}

async fn dismiss_question(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Option<Json<DismissQuestionPayload>>,
) -> Result<Json<SuccessResponse>, AppError> {
    require_enabled_named_transcript(&state, &id).await?;
    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission_guard = admission.lock().await;

    let conv = state.runtime.db().get_conversation(&id).await?;

    let ConvState::AwaitingUserResponse {
        request_authority, ..
    } = &conv.state
    else {
        return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
            "Conversation is not awaiting a user response",
            "wrong_state",
        ))));
    };
    let submitted_request_id = payload
        .as_ref()
        .and_then(|Json(body)| body.request_id.as_ref());
    validate_question_request_identity(request_authority.request_id(), submitted_request_id)?;

    require_ordinary_mutation_admission(&state, &id, "question dismissal").await?;

    state
        .runtime
        .send_event(
            &id,
            Event::UserQuestionDismissed {
                request_id: payload.and_then(|Json(body)| body.request_id),
            },
        )
        .await
        .map_err(AppError::BadRequest)?;

    Ok(Json(SuccessResponse { success: true }))
}

/// Dismiss a persisted, user-resumable `Error` state, returning the
/// conversation to `Idle`. Server-authoritative counterpart to the error
/// banner's "Dismiss" button: the client sends this instead of faking the idle
/// phase locally, so the displayed state and the server state cannot diverge.
///
/// Only user-resumable errors are dismissable — a non-resumable error is a dead
/// end the policy says to abandon for a new conversation, and returning it to
/// Idle would reopen the resume path the policy denies.
async fn dismiss_error(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SuccessResponse>, AppError> {
    require_enabled_named_transcript(&state, &id).await?;
    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission_guard = admission.lock().await;

    let conv = state.runtime.db().get_conversation(&id).await?;

    match &conv.state {
        ConvState::Error { error_kind, .. } if error_kind.is_user_resumable() => {}
        ConvState::Error { .. } => {
            return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                "This error is not dismissable; start a new conversation to continue",
                "non_resumable_error",
            ))));
        }
        _ => {
            return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
                "Conversation is not in an error state",
                "wrong_state",
            ))));
        }
    }

    require_ordinary_mutation_admission(&state, &id, "error dismissal").await?;

    state
        .runtime
        .send_event(&id, Event::DismissError)
        .await
        .map_err(AppError::BadRequest)?;

    Ok(Json(SuccessResponse { success: true }))
}

// ============================================================
// Lifecycle (REQ-API-006)
// ============================================================

/// Refuse per-conversation lifecycle ops (archive / unarchive / delete) on
/// chain members. A chain is an atomic unit; mutating one member would
/// either fragment the chain (delete) or produce a half-state where the
/// sidebar shows part of the chain hidden (archive). The caller is
/// directed to `/api/chains/:rootId/{op}` via `conflict_slug` carrying
/// the root's slug.
async fn refuse_if_chain_member(state: &AppState, id: &str, op: &str) -> Result<(), AppError> {
    let db = state.runtime.db();
    let Some(root_id) = db
        .chain_root_if_member(id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
    else {
        return Ok(());
    };
    let root = db
        .get_conversation(&root_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut response = ConflictErrorResponse::new(
        format!(
            "Cannot {op} a single chain member. Use the chain endpoint to {op} the whole chain.",
        ),
        "chain_member",
    );
    if let Some(slug) = root.slug {
        response = response.with_conflict_slug(slug);
    }
    Err(AppError::Conflict(Box::new(response)))
}

pub(super) async fn refuse_if_coordinator(
    state: &AppState,
    id: &str,
    op: &str,
) -> Result<(), AppError> {
    if state
        .runtime
        .db()
        .is_coordinator_conversation(id)
        .await
        .map_err(|error| AppError::Internal(error.to_string()))?
    {
        return Err(AppError::Conflict(Box::new(ConflictErrorResponse::new(
            format!("Cannot {op} the durable Coordinator conversation"),
            "coordinator_lifecycle",
        ))));
    }
    Ok(())
}

fn archive_conversation(
    state: State<AppState>,
    id: Path<String>,
) -> BoxFuture<'static, Result<Json<SuccessResponse>, AppError>> {
    Box::pin(archive_conversation_inner(state, id))
}

async fn archive_conversation_inner(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SuccessResponse>, AppError> {
    refuse_if_chain_member(&state, &id, "archive").await?;
    refuse_if_coordinator(&state, &id, "archive").await?;
    super::product_conversations::close_for_user(&state, &id).await
}

/// Decide whether `work_scope` is still owned by a live conversation OTHER
/// THAN `conv` once `conv` goes away — the preservation signal shared by every
/// scope-keyed cascade (bash, tmux, terminal, browser). True when EITHER a
/// continuation inherits the same scope OR a live sibling resolves to it.
///
/// A Work-mode sub-agent inherits its parent's `conv_mode`, so it resolves to
/// the parent's `ResourceScopeKey` but has no continuation. The continuation check
/// alone would yield `false` and SIGKILL the still-open parent's resources;
/// the live-sibling check is what preserves them.
///
/// The deleted conversation is EXCLUDED from the live-owner enumeration: the
/// cascade runs before the terminal-state write, so `conv` still reads
/// non-terminal in the DB — without excluding it the scope would always look
/// owned and never tear down.
///
/// Returns `Err` only when a set `continued_in_conv_id` cannot be resolved
/// (DB error). Without the continuation's scope the preservation decision
/// can't be made, so the cascade is refused; the caller retries once the DB
/// is healthy. This runs BEFORE any cleanup side effect, so an early return
/// leaves no partial state.
async fn scope_still_owned_after_delete(
    runtime: &crate::runtime::RuntimeManager,
    conv: &crate::db::Conversation,
    work_scope: &crate::work_scope::ResourceScopeKey,
    deleting_conversation_ids: &std::collections::HashSet<String>,
) -> Result<bool, AppError> {
    let id = conv.id.as_str();

    if let Some(cont_id) = conv.continued_in_conv_id.as_deref() {
        match runtime.db().get_conversation(cont_id).await {
            Ok(continuation) => {
                let cont_scope = conversation_resource_scope(&continuation);
                if &cont_scope == work_scope {
                    return Ok(true);
                }
            }
            Err(e) => {
                return Err(AppError::Internal(format!(
                    "cleanup cascade refused: continuation lookup failed for \
                     conv={id} continuation={cont_id}: {e} \
                     (preservation decision requires the inheritor's scope; \
                     retry once the DB is healthy)"
                )));
            }
        }
    }

    // The cleanup cascade fails loud: an unreadable DB makes the liveness of a
    // sibling owner unknowable. Proceeding on a fail-closed "assume live" would
    // skip every resource + worktree teardown while the row is still
    // archived/deleted, orphaning those resources with no retry. Failing the
    // request instead lets the caller retry once the DB is healthy.
    let Some(work_scope_id) = work_scope.work_scope_id() else {
        return Ok(false);
    };
    let conversations = runtime
        .db()
        .list_conversations_for_work_scope(work_scope_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(conversations.into_iter().any(|candidate| {
        candidate.id != id
            && !deleting_conversation_ids.contains(&candidate.id)
            && crate::runtime::conversation_attachment_retains_work_scope(&candidate)
    }))
}

async fn cleanup_browser_with_retry(
    runtime: &crate::runtime::RuntimeManager,
    conv: &crate::db::Conversation,
    work_scope: &crate::work_scope::ResourceScopeKey,
    browser_actor: &crate::work_scope::EffectiveResourceAccess,
    inheritor_scope: Option<&crate::work_scope::ResourceScopeKey>,
) {
    let browser_manager = runtime.browser_sessions();
    let cleanup = || {
        crate::tools::browser::session::cascade_browser_on_delete(
            browser_manager,
            work_scope,
            browser_actor,
            inheritor_scope,
        )
    };
    if let Err(first_error) = cleanup().await {
        if let Err(retry_error) = cleanup().await {
            let retained_browser_cleanup = browser_manager.cleanup_identifiers(work_scope).await;
            tracing::warn!(
                conv_id = %conv.id,
                ?retained_browser_cleanup,
                %first_error,
                %retry_error,
                "browser cleanup failed after bounded retry; lifecycle transition will continue"
            );
        }
    }
}

/// REQ-BED-032 (bash + tmux + terminal + browser cleanup). Failures
/// log WARN with the fields needed for manual cleanup. Worktrees and branches
/// are never touched. Callers own the final DB write and any state-machine
/// transition.
///
/// Returns `Err` only when the continuation `ResourceScopeKey` cannot be
/// resolved (DB error on `get_conversation`) and `continued_in_conv_id`
/// was set. Without a known inheritor scope, the cascade cannot make
/// the preservation decision, so the only defensible response is to
/// refuse the cascade entirely so the caller can retry once the DB is
/// healthy. All cleanup side effects (kill, unlink, fs remove) run AFTER
/// this lookup, so an early return here leaves no partial state.
///
/// The `ResourceScopeKey` is resolved once from `conv` and passed to every
/// scope-keyed cascade (bash, tmux, terminal, browser) so the orchestrator
/// owns the single derivation point. Preservation passes
/// `inheritor_scope = Some(work_scope)` iff the scope is still owned by a
/// live (non-terminal) conversation OTHER THAN `conv` — either a
/// continuation that inherits the same scope, or a live sibling (e.g. a
/// Work-mode sub-agent sharing its parent's scope, or vice versa). When the
/// last live conversation on the scope is the one being deleted, every
/// cascade tears down.
pub(crate) async fn run_runtime_resource_cleanup_cascade(
    runtime: &crate::runtime::RuntimeManager,
    conv: &crate::db::Conversation,
    deleting_conversation_ids: &std::collections::HashSet<String>,
) -> Result<(), AppError> {
    let id = conv.id.as_str();
    let resolved_authority =
        crate::resource_authority::resolve_resource_authority(runtime.db(), conv)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
    let work_scope = resolved_authority.scope;

    // `inheritor_scope = Some(work_scope)` means "preserve"; `None` means
    // "tear down". Threaded to every scope-keyed cascade (bash, tmux,
    // terminal, browser) so they all honor the same any-live-owner signal.
    let scope_still_owned =
        scope_still_owned_after_delete(runtime, conv, &work_scope, deleting_conversation_ids)
            .await?;
    let inheritor_scope = scope_still_owned.then_some(&work_scope);

    // Step 2: bash handles. Preserve iff the scope is still owned by a live
    // conversation other than this one (REQ-BASH-WS-002).
    let bash_report = crate::tools::bash::registry::cascade_bash_on_delete(
        runtime.bash_handles(),
        &work_scope,
        &resolved_authority.actor,
        inheritor_scope,
    )
    .await;
    let had_live_handles = !bash_report.live_handle_pgids.is_empty();
    let had_kill_failures = bash_report.has_failures();
    if had_kill_failures {
        tracing::warn!(
            conv_id = %id,
            live_handle_pids = ?bash_report.live_handle_pids,
            live_handle_pgids = ?bash_report.live_handle_pgids,
            kill_pending_kernel_pids = ?bash_report.kill_pending_kernel_pids,
            kill_failures = ?bash_report.kill_failures,
            scope_uncertainty = ?bash_report.scope_uncertainty,
            "bash cleanup could not verify shutdown; processes may remain"
        );
    } else if had_live_handles {
        tracing::debug!(
            conv_id = %id,
            live_handle_pids = ?bash_report.live_handle_pids,
            live_handle_pgids = ?bash_report.live_handle_pgids,
            kill_pending_kernel_pids = ?bash_report.kill_pending_kernel_pids,
            "bash cascade: SIGKILL'd live process groups"
        );
    }

    // Step 3: tmux server. Preserve iff the scope is still owned by a live
    // conversation other than this one (REQ-TMUX-WS-002).
    let legacy_worktree_path = conv.conv_mode.worktree_path().map(std::path::Path::new);
    let legacy_conversation_id = legacy_worktree_path.is_none().then_some(conv.id.as_str());
    let tmux_report = crate::tools::tmux::registry::cascade_tmux_on_delete(
        runtime.tmux_registry(),
        &work_scope,
        inheritor_scope,
        legacy_worktree_path,
        legacy_conversation_id,
    )
    .await;
    if tmux_report.kill_server_error.is_some() || tmux_report.unlink_error.is_some() {
        let kill_status = tmux_report.kill_server_error.as_deref().unwrap_or("ok");
        tracing::warn!(
            conv_id = %id,
            socket_path = %tmux_report.socket_path.display(),
            kill_server_status = %kill_status,
            unlink_error = ?tmux_report.unlink_error,
            "tmux cleanup partial failure; orphan socket/server may remain"
        );
    }

    // Step 4: terminal PTY. Same any-live-owner preservation rule
    // (REQ-TERM-WS-001, REQ-TERM-012). Sub-agent / no-terminal scopes
    // hit the no-op fast path inside the cascade — registry miss is the
    // common case during conversation cleanup.
    crate::terminal::cascade_terminal_on_delete(&runtime.terminals, &work_scope, inheritor_scope)
        .await;

    // Step 5: browser session. Same any-live-owner rule as tmux
    // (REQ-BROWSER-WS-002, REQ-BROWSER-WS-003).
    cleanup_browser_with_retry(
        runtime,
        conv,
        &work_scope,
        &resolved_authority.actor,
        inheritor_scope,
    )
    .await;

    Ok(())
}

fn is_unfinished_creation(conversation: &crate::db::Conversation) -> bool {
    matches!(
        conversation.state,
        ConvState::Provisioning { .. }
            | ConvState::CreationCancelled { .. }
            | ConvState::CreationFailed { .. }
    )
}

fn delete_removed() -> AppError {
    AppError::Conflict(Box::new(ConflictErrorResponse::new(
        "Delete was removed. Closed conversations stay in History.",
        "target_unavailable",
    )))
}

/// Discard a creation that never finished (REQ-API-006). Established
/// conversations are refused; Close is their only way out.
fn discard_unfinished_creation(
    state: State<AppState>,
    id: Path<String>,
) -> BoxFuture<'static, Result<Json<SuccessResponse>, AppError>> {
    Box::pin(discard_unfinished_creation_inner(state, id))
}

async fn discard_unfinished_creation_inner(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SuccessResponse>, AppError> {
    let admission = state
        .runtime
        .mutation_admission(&id)
        .await
        .map_err(map_admission_db_error)?;
    let _admission_guard = admission.lock().await;
    let _owner = state.runtime.acquire_local_authority_pass().map_err(|()| {
        AppError::Internal("runtime admission closed after fatal local authority loss".to_string())
    })?;
    let conv = state.runtime.db().get_conversation(&id).await?;
    if !is_unfinished_creation(&conv) {
        return Err(delete_removed());
    }
    if let Err(error) = state
        .runtime
        .db()
        .request_conversation_creation_deletion(&id, phoenix_time::utc_now())
        .await
    {
        if !matches!(error, DbError::Sqlx(sqlx::Error::RowNotFound)) {
            return Err(AppError::Internal(error.to_string()));
        }
        // The job refuses a second request and one that raced creation to
        // completion. The row says which.
        let current = state
            .runtime
            .db()
            .get_conversation(&id)
            .await
            .map_err(map_admission_db_error)?;
        if !is_unfinished_creation(&current) {
            return Err(delete_removed());
        }
        if current.archived {
            return Ok(Json(SuccessResponse { success: true }));
        }
        return Err(AppError::Internal(error.to_string()));
    }
    state
        .runtime
        .evict_runtime(&id, crate::runtime::EvictionReason::CreationProvisioned)
        .await;
    delete_conversation_attachments(&id).await;
    broadcast_conversation_hard_deleted(&state, &id).await;
    state.runtime.kick_creation_worker();
    Ok(Json(SuccessResponse { success: true }))
}

async fn broadcast_conversation_hard_deleted(state: &AppState, id: &str) {
    if let Some(handle) = state.runtime.try_get_handle(id).await {
        let _ = handle
            .broadcast_tx
            .send_hard_deleted_and_close(id.to_string(), vec![id.to_string()]);
    }
    if let Some(tx) = state.runtime.take_evicted_broadcaster(id).await {
        let _ = tx.send_hard_deleted_and_close(id.to_string(), vec![id.to_string()]);
    }
}

pub(crate) fn title_from_text(text: &str) -> String {
    text.split_whitespace()
        .take(8)
        .collect::<Vec<_>>()
        .join(" ")
}

// ============================================================
// Slug Resolution (REQ-API-007)
// ============================================================

async fn get_by_slug_route(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Json<ConversationRouteResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation_by_slug(&slug).await?;

    require_configured_owner_for_transcript(&state, &conversation.id).await?;

    Ok(Json(ConversationRouteResponse {
        id: conversation.id,
        slug: conversation.slug,
    }))
}

async fn get_by_slug(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Json<ConversationWithMessagesResponse>, AppError> {
    let conversation = match state.runtime.db().get_conversation_by_slug(&slug).await {
        Ok(conversation) => conversation,
        Err(DbError::ConversationNotFound(_)) => state.runtime.db().get_conversation(&slug).await?,
        Err(error) => return Err(error.into()),
    };

    require_configured_owner_for_transcript(&state, &conversation.id).await?;

    let stable =
        stable_transcript_read(state.runtime.db(), &conversation.id, |db, id, _attempt| {
            Box::pin(async move {
                db.get_messages(id)
                    .await
                    .map_err(|e| AppError::Internal(e.to_string()))
            })
        })
        .await?;
    let conversation = stable.conversation;
    let messages = stable.value;

    let enriched_msgs: Vec<super::wire::EnrichedMessage> =
        enrich_messages(&state.db, &messages).await;

    let context_window_size = messages
        .iter()
        .filter_map(|m| m.usage_data.as_ref())
        .next_back()
        .map_or(0, crate::db::UsageData::context_window_used);

    Ok(Json(ConversationWithMessagesResponse {
        conversation: conversation_to_json_with_seed(&state, &conversation, true).await?,
        messages: enriched_msgs,
        agent_working: conversation.is_agent_working(),
        presentation_mode: conv_presentation_mode(&conversation).to_string(),
        context_window_size,
    }))
}

// ============================================================
// Directory Browser (REQ-API-008)
// ============================================================

#[derive(Debug, Deserialize)]
struct PathQuery {
    path: String,
    /// Optional project working directory whose task/skill subtrees should be
    /// readable even before a conversation exists for it. Only `read_file`
    /// honors this, and only to widen the allowlist by `<cwd>/tasks`,
    /// `<cwd>/.claude/skills`, `<cwd>/.agents/skills` — never the whole cwd.
    #[serde(default)]
    cwd: Option<String>,
}

/// Query for `serve_preview_file`: an optional `cwd` mirroring `read_file`'s, so
/// a file admitted only by the cwd-widened allowlist is also previewable.
#[derive(serde::Deserialize)]
struct PreviewQuery {
    #[serde(default)]
    cwd: Option<String>,
}

// `validate_cwd` and `list_directory` power the new-conversation directory
// picker, which browses the filesystem to choose a cwd *before* any conversation
// (and thus any preview root) exists. Confining them to `preview_roots()` would
// make new-conversation creation impossible, so they are intentionally NOT
// root-confined. They return only directory names and a git/exists boolean — no
// file contents — so the recon surface is bounded to directory structure, which
// the picker exists to expose. Content-reading handlers (`read_file`,
// `list_files`) ARE confined via `canonicalize_within_roots`.
async fn validate_cwd(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Json<ValidateCwdResponse> {
    // Normalize path: remove trailing slashes (except for root)
    let path_str = query.path.trim_end_matches('/');
    let path_str = if path_str.is_empty() { "/" } else { path_str };
    match crate::conversation_cwd::validate_conversation_cwd(path_str) {
        Ok(valid) => {
            let is_git = phoenix_core::git::detect_git_repo_root(valid.as_path()).is_some();
            Json(ValidateCwdResponse {
                valid: true,
                error: None,
                is_git,
            })
        }
        Err(error) => match crate::conversation_cwd::normalize_product_creation_cwd_intent(
            path_str,
            state.runtime_env.home(),
        ) {
            Ok(_) => Json(ValidateCwdResponse {
                valid: false,
                error: None,
                is_git: false,
            }),
            Err(_) => Json(ValidateCwdResponse {
                valid: false,
                error: Some(error.to_string()),
                is_git: false,
            }),
        },
    }
}

async fn list_directory(
    Query(query): Query<PathQuery>,
) -> Result<Json<ListDirectoryResponse>, AppError> {
    // Normalize path: remove trailing slashes (except for root)
    let path_str = query.path.trim_end_matches('/');
    let path_str = if path_str.is_empty() { "/" } else { path_str };
    let path = PathBuf::from(path_str);

    let entries = fs::read_dir(&path)
        .map_err(|e| AppError::BadRequest(format!("Cannot read directory: {e}")))?;

    let mut result: Vec<DirectoryEntry> = entries
        .filter_map(Result::ok)
        .map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
            DirectoryEntry { name, is_dir }
        })
        .collect();

    // Sort: directories first, then alphabetically
    result.sort_by(|a, b| match (a.is_dir, b.is_dir) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.cmp(&b.name),
    });

    Ok(Json(ListDirectoryResponse { entries: result }))
}

// ============================================================
// File Browser API (REQ-PF-001 through REQ-PF-004)
// ============================================================

/// Check if file content appears to be valid text
fn is_valid_text(content: &[u8]) -> bool {
    if content.contains(&0) {
        return false;
    }

    std::str::from_utf8(content).is_ok()
}

fn preview_url_for_path(path: &std::path::Path) -> String {
    format!("/preview{}", percent_encode_path(path))
}

fn percent_encode_path(path: &std::path::Path) -> String {
    use std::fmt::Write;

    let path_str = path.to_string_lossy().replace('\\', "/");
    let mut out = String::with_capacity(path_str.len());
    for &b in path_str.as_bytes() {
        if b == b'/' || b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Percent-encode a URL query-parameter value (e.g. the `cwd` carried on a
/// `/preview` image URL). Unlike [`percent_encode_path`], `/` is encoded too,
/// since this is a single opaque value, not a path.
fn percent_encode_query_value(s: &str) -> String {
    use std::fmt::Write;

    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Canonicalize `requested` and confine it to a directory Phoenix is actively
/// serving. The allowed set is every conversation working directory
/// ([`Database::preview_roots`]) plus the user's `~/.claude` config tree, which
/// holds globally-discovered skills/tasks the file viewer legitimately reads.
///
/// This mirrors the containment in [`serve_preview_file`]: canonicalize first so
/// `.`, `..`, and symlinks are resolved before the `starts_with` check, then
/// require the resolved path to live under some allowed root. A path that does
/// not resolve, or resolves outside every root, is reported as `NotFound` —
/// indistinguishable from out-of-scope, so existence is never leaked.
async fn canonicalize_within_roots(
    state: &AppState,
    requested: &std::path::Path,
) -> Result<PathBuf, AppError> {
    canonicalize_within_roots_with_cwd(state, requested, None).await
}

/// As [`canonicalize_within_roots`], but additionally admits the task/skill
/// subtrees of `cwd` (see [`read_root_allowlist`]). `cwd == None` is identical
/// to [`canonicalize_within_roots`]; a provided cwd only ever widens the set by
/// the three bounded subtrees, never by arbitrary directories.
async fn canonicalize_within_roots_with_cwd(
    state: &AppState,
    requested: &std::path::Path,
    cwd: Option<&str>,
) -> Result<PathBuf, AppError> {
    let Ok(path) = fs::canonicalize(requested) else {
        return Err(AppError::NotFound("Path does not exist".to_string()));
    };

    let roots = read_root_allowlist(state, cwd).await;

    if roots.iter().any(|root| path.starts_with(root)) {
        Ok(path)
    } else {
        Err(AppError::NotFound("Path does not exist".to_string()))
    }
}

/// The canonicalized set of directories Phoenix will serve files from: every
/// conversation working directory ([`Database::preview_roots`]) plus the two
/// globally-discovered skill trees.
///
/// Both [`canonicalize_within_roots`] (file viewer / `read_file` / `list_files`)
/// and [`serve_preview_file`] (the `/preview/*` HTTP handler) MUST consult the
/// same allowlist: `read_file` hands the UI a `/preview<path>` URL for any file
/// it admits, and the follow-up preview request would 404 if the two disagreed.
///
/// The skill trees are included because globally-discovered skills resolve
/// outside any conversation cwd, so the viewer must be able to read them. This
/// is scoped to the skill directories ONLY — emphatically NOT all of `~/.claude`,
/// which also holds `.credentials.json`, settings, and conversation history that
/// must never be readable here.
async fn preview_root_allowlist(state: &AppState) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = state
        .db
        .preview_roots()
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .collect();

    match state.db.coordinator_work_scope().await {
        Ok(Some(home)) => {
            if let crate::work_scope::EnvironmentContext::CoordinatorHome { cwd } = home.context {
                match crate::coordinator_home::validate_home(std::path::Path::new(&cwd)) {
                    Ok(path) => roots.push(path),
                    Err(error) => {
                        tracing::warn!(%error, "Coordinator home excluded from file allowlist");
                    }
                }
            }
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, "Coordinator home ownership lookup failed for file allowlist");
        }
    }
    for skill_root in state.runtime_env.skill_viewer_roots() {
        if let Ok(dir) = fs::canonicalize(skill_root) {
            roots.push(dir);
        }
    }

    roots
}

/// The base [`preview_root_allowlist`] widened with the task/skill subtrees of an
/// optional `cwd` — used by `read_file` so a project's tasks and skills are
/// readable *before* any conversation exists for that project (and thus before
/// the project dir is in [`Database::preview_roots`]). The new-conversation UI
/// enumerates tasks (`/api/tasks?cwd=…`) and skills (`/api/skills?cwd=…`) for a
/// freshly-picked directory, then opens a selected file via `/api/files/read`.
///
/// The widening is deliberately scoped to three subtrees of the provided cwd —
/// the project's configured task directory (via `discover_or_default`),
/// `<cwd>/.claude/skills`, and `<cwd>/.agents/skills` — each canonicalized, kept
/// only if it exists AND resolves INSIDE the canonical cwd, NEVER the whole cwd.
/// The inside-cwd check is load-bearing: it rejects a subtree that is a symlink
/// escaping the project (e.g. `tasks -> /`), which would otherwise re-open
/// arbitrary host-file read. An attacker passing `cwd=/` gains at most the
/// task/skill subdirs of `/`, not `/etc/passwd`. With `cwd == None` the set is
/// exactly the base allowlist, so existing callers are unchanged.
async fn read_root_allowlist(state: &AppState, cwd: Option<&str>) -> Vec<PathBuf> {
    let mut roots = preview_root_allowlist(state).await;

    if let Some(cwd) = cwd {
        let cwd = PathBuf::from(cwd);
        // The canonical cwd anchors containment. A widened subtree is honored
        // only if it resolves to a STRICT descendant of the canonical cwd —
        // otherwise a project whose task/skill dir is a symlink to `/` or `/etc`
        // would re-open arbitrary host-file read, and a symlink to the cwd itself
        // (`tasks -> .`) would collapse the allowed root to the whole project
        // (admitting e.g. `<cwd>/.env`), which this widening must never do.
        let Ok(canonical_cwd) = fs::canonicalize(&cwd) else {
            return roots;
        };
        // Honor the project's configured task directory (which may not be
        // literally `tasks`), matching what `/api/tasks` enumerates.
        let tasks_dir = taskmd_core::discover::discover_or_default(&cwd);
        for subtree in [
            cwd.join(&tasks_dir),
            cwd.join(".claude").join("skills"),
            cwd.join(".agents").join("skills"),
        ] {
            if let Ok(dir) = fs::canonicalize(subtree) {
                if dir != canonical_cwd && dir.starts_with(&canonical_cwd) {
                    roots.push(dir);
                }
            }
        }
    }

    roots
}

/// List files in a directory with metadata (REQ-PF-001, REQ-PF-002)
async fn list_files(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Result<Json<ListFilesResponse>, AppError> {
    let path_str = query.path.trim_end_matches('/');
    let path_str = if path_str.is_empty() { "/" } else { path_str };
    let requested = PathBuf::from(path_str);

    // Confine to allowed roots before touching the filesystem. Canonicalization
    // resolves traversal/symlink escape; out-of-scope is reported as NotFound.
    let path = canonicalize_within_roots(&state, &requested).await?;

    if !path.is_dir() {
        return Err(AppError::BadRequest("Path is not a directory".to_string()));
    }

    // Build gitignore matcher by walking up to find .gitignore files
    let gitignore = {
        let mut builder = ignore::gitignore::GitignoreBuilder::new(&path);
        let mut search_dir = path.clone();
        loop {
            let gitignore_path = search_dir.join(".gitignore");
            if gitignore_path.exists() {
                builder.add(gitignore_path);
            }
            if !search_dir.pop() {
                break;
            }
        }
        builder.build().ok()
    };

    let entries = fs::read_dir(&path)
        .map_err(|e| AppError::BadRequest(format!("Cannot read directory: {e}")))?;

    let mut items: Vec<FileEntry> = entries
        .filter_map(Result::ok)
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let entry_path = entry.path();
            let full_path = entry_path.to_string_lossy().to_string();
            let metadata = entry.metadata().ok();

            let is_directory = metadata.as_ref().is_some_and(std::fs::Metadata::is_dir);

            // Directories are entered, not opened — they report Opaque, and
            // `is_directory` carries the "expandable" affordance separately.
            let viewer = if is_directory {
                FileViewerKind::Opaque
            } else {
                FileViewerKind::for_path(&entry_path)
            };

            let size = if is_directory {
                None
            } else {
                metadata.as_ref().map(std::fs::Metadata::len)
            };

            let modified_time = metadata
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());

            let is_gitignored = gitignore.as_ref().is_some_and(|gi| {
                gi.matched_path_or_any_parents(&entry_path, is_directory)
                    .is_ignore()
            });

            FileEntry {
                name,
                path: full_path,
                is_directory,
                size,
                modified_time,
                viewer,
                is_gitignored,
            }
        })
        .collect();

    // Sort: directories first, then alphabetically (case-insensitive)
    items.sort_by(|a, b| match (a.is_directory, b.is_directory) {
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
    });

    Ok(Json(ListFilesResponse { items }))
}

/// Read file contents with an explicit text/image contract (REQ-PF-005).
async fn read_file(
    State(state): State<AppState>,
    Query(query): Query<PathQuery>,
) -> Result<Json<ReadFileResponse>, AppError> {
    let requested = PathBuf::from(&query.path);

    // Confine to allowed roots before reading bytes. Without this the handler is
    // an arbitrary host-file read of any non-binary file <=10MB. An optional
    // `cwd` widens the allowlist by that project's task/skill subtrees only, so a
    // freshly-picked project's tasks/skills are readable before a conversation
    // (and thus a preview root) exists for it — without admitting arbitrary read.
    let path = canonicalize_within_roots_with_cwd(&state, &requested, query.cwd.as_deref()).await?;

    if path.is_dir() {
        return Err(AppError::BadRequest("Path is a directory".to_string()));
    }

    let metadata = fs::metadata(&path)
        .map_err(|e| AppError::BadRequest(format!("Cannot read file metadata: {e}")))?;
    if metadata.len() > 10 * 1024 * 1024 {
        return Err(AppError::BadRequest(
            "File too large (max 10MB)".to_string(),
        ));
    }

    let category = match FileViewerKind::for_path(&path) {
        FileViewerKind::Image => {
            let mime_type = mime_guess::from_path(&path)
                .first_or_octet_stream()
                .to_string();
            // Carry `cwd` into the preview URL so an image admitted only by the
            // cwd-widened allowlist (a fresh project's task/skill subtree, before
            // a conversation roots it) is also servable by `serve_preview_file`,
            // which otherwise consults only the base allowlist and would 404 it.
            let url = match query.cwd.as_deref() {
                Some(cwd) => format!(
                    "{}?cwd={}",
                    preview_url_for_path(&path),
                    percent_encode_query_value(cwd)
                ),
                None => preview_url_for_path(&path),
            };
            return Ok(Json(ReadFileResponse::Image { mime_type, url }));
        }
        FileViewerKind::Opaque => {
            return Err(AppError::BadRequest(
                "File appears to be binary or has invalid encoding".to_string(),
            ));
        }
        FileViewerKind::Text { category } => category,
    };

    let content =
        fs::read(&path).map_err(|e| AppError::BadRequest(format!("Cannot read file: {e}")))?;

    if !is_valid_text(&content) {
        return Err(AppError::BadRequest(
            "File appears to be binary or has invalid encoding".to_string(),
        ));
    }

    let text = String::from_utf8(content)
        .map_err(|_| AppError::BadRequest("Invalid UTF-8 encoding".to_string()))?;

    Ok(Json(ReadFileResponse::Text {
        content: text,
        encoding: "utf-8".to_string(),
        category,
    }))
}

fn is_browser_screenshot_preview(requested: &FsPath, canonical: &FsPath) -> bool {
    let Some(filename) = requested.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(uuid) = filename
        .strip_prefix("phoenix-screenshot-")
        .and_then(|name| name.strip_suffix(".png"))
    else {
        return false;
    };
    if requested.parent() != Some(FsPath::new("/tmp")) || uuid::Uuid::parse_str(uuid).is_err() {
        return false;
    }
    canonical.is_file()
        && fs::canonicalize("/tmp")
            .map(|tmp| tmp.join(filename) == canonical)
            .unwrap_or(false)
}

/// Serve a file from an absolute path with native Content-Type.
/// Used by "Open in browser" for HTML preview -- the path-based URL means
/// relative references (CSS, JS, images) resolve correctly against the
/// file's directory.
///
/// URL: `/preview/Users/scott/dev/site/index.html`
/// A `<link href="style.css">` resolves to `/preview/Users/scott/dev/site/style.css`
async fn serve_preview_file(
    State(state): State<AppState>,
    Path(filepath): Path<String>,
    Query(query): Query<PreviewQuery>,
) -> Result<axum::response::Response, AppError> {
    use axum::response::IntoResponse;

    let requested = PathBuf::from(format!("/{filepath}"));

    // Canonicalize before any check: resolves `.`, `..`, and symlinks so the
    // containment test below cannot be defeated by traversal. A path that does
    // not resolve is reported as not-found, indistinguishable from out-of-scope.
    let Ok(path) = fs::canonicalize(&requested) else {
        return Err(AppError::NotFound("File does not exist".to_string()));
    };

    // Containment: the resolved path must live inside a directory Phoenix is
    // actively serving (a conversation working directory or skill tree). Without
    // this, the handler is an arbitrary host-file read — `/preview/etc/passwd`,
    // `/preview/home/<user>/.ssh/id_rsa`, the prod DB, etc. The allowlist is
    // shared with `read_file`'s `read_root_allowlist` (including the optional
    // `cwd` widening) so any file `read_file` admits is also previewable.
    let roots = read_root_allowlist(&state, query.cwd.as_deref()).await;
    let within_roots = |p: &std::path::Path| roots.iter().any(|root| p.starts_with(root));

    if !within_roots(&path) && !is_browser_screenshot_preview(&requested, &path) {
        return Err(AppError::NotFound("File does not exist".to_string()));
    }

    if path.is_dir() {
        // Directory request: serve index.html if present. Canonicalize the index
        // target and re-check containment BEFORE reading — index.html may itself
        // be a symlink pointing outside the served root, which would otherwise be
        // an arbitrary-file-read escape through malicious project contents.
        let Ok(index) = fs::canonicalize(path.join("index.html")) else {
            return Err(AppError::BadRequest("Path is a directory".to_string()));
        };
        if !within_roots(&index) {
            return Err(AppError::NotFound("File does not exist".to_string()));
        }
        let content =
            fs::read(&index).map_err(|e| AppError::BadRequest(format!("Cannot read file: {e}")))?;
        let content_type = mime_guess::from_path(&index)
            .first_or_octet_stream()
            .to_string();
        return Ok(([(axum::http::header::CONTENT_TYPE, content_type)], content).into_response());
    }

    let metadata = fs::metadata(&path)
        .map_err(|e| AppError::BadRequest(format!("Cannot read file metadata: {e}")))?;
    if metadata.len() > 10 * 1024 * 1024 {
        return Err(AppError::BadRequest(
            "File too large (max 10MB)".to_string(),
        ));
    }

    let content =
        fs::read(&path).map_err(|e| AppError::BadRequest(format!("Cannot read file: {e}")))?;

    let content_type = mime_guess::from_path(&path)
        .first_or_octet_stream()
        .to_string();

    Ok(([(axum::http::header::CONTENT_TYPE, content_type)], content).into_response())
}

// ============================================================
// Conversation-scoped File Search (REQ-IR-004)
// ============================================================

/// Gitignore-aware recursive file search within the conversation's file root.
///
/// Uses the `ignore` crate to respect `.gitignore`, `.ignore`, and other standard
/// exclusion files. Results are fuzzy-matched against the query when provided.
async fn search_conversation_files(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<FileSearchQuery>,
) -> Result<Json<FileSearchResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation(&id).await?;

    // Search the same directory that `message_expander::expand` resolves
    if conversation.runtime_role == crate::work_scope::RuntimeRole::Coordinator {
        return Err(AppError::BadRequest(
            "Coordinator has no filesystem environment".to_string(),
        ));
    }

    // `@file` references against at send time (the conversation's `cwd`), so
    // every autocomplete candidate is one that will actually expand.
    let root = std::path::PathBuf::from(&conversation.cwd);
    if !root.exists() {
        return Err(AppError::NotFound(
            "Conversation working directory does not exist".to_string(),
        ));
    }

    let limit = query.limit.unwrap_or(50);
    Ok(Json(FileSearchResponse {
        items: search_files_in_root(&root, &query.q, limit),
    }))
}

/// Directory-scoped file search for the new-conversation composer (REQ-IR-004).
///
/// Walks an explicit working directory rather than a conversation's file root,
/// so the composer on the `/new` page — which has no conversation yet — can
/// offer the same `@file` / `./path` autocomplete as an in-conversation composer.
async fn search_project_files(
    Query(query): Query<ProjectFileSearchQuery>,
) -> Result<Json<FileSearchResponse>, AppError> {
    let cwd = std::path::PathBuf::from(&query.cwd);
    if !cwd.exists() || !cwd.is_dir() {
        return Err(AppError::BadRequest("Directory does not exist".to_string()));
    }
    let limit = query.limit.unwrap_or(50);
    Ok(Json(FileSearchResponse {
        items: search_files_in_root(&cwd, &query.q, limit),
    }))
}

/// Gitignore-aware fuzzy file search within `root`.
///
/// Walks `root` respecting `.gitignore`/`.ignore`/git excludes, scores each file
/// against `q` (empty `q` = all files alphabetically up to `limit`), and returns
/// paths relative to `root`. Shared by the conversation-scoped and
/// directory-scoped search handlers.
pub(crate) fn search_files_in_root(
    root: &std::path::Path,
    query: &str,
    limit: usize,
) -> Vec<FileSearchEntry> {
    let q = query.to_lowercase();

    // Walk the directory tree with gitignore awareness
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false) // include dot-files unless gitignored
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .filter_entry(|e| e.file_name() != ".git") // .git/ is not gitignored, exclude explicitly
        .build();

    let mut items: Vec<(i32, FileSearchEntry)> = Vec::new();
    let mut matcher = nucleo_matcher::Matcher::new(nucleo_matcher::Config::DEFAULT);
    let mut buf: Vec<char> = Vec::new();

    for result in walker {
        let Ok(entry) = result else { continue };

        // Skip directories — only return files
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            continue;
        }

        let abs_path = entry.path();
        let rel_path = abs_path
            .strip_prefix(root)
            .unwrap_or(abs_path)
            .to_string_lossy()
            .to_string();

        let viewer = FileViewerKind::for_path(abs_path);

        if q.is_empty() {
            // No query: return all files up to limit
            items.push((
                0i32,
                FileSearchEntry {
                    path: rel_path,
                    viewer,
                },
            ));
            if items.len() >= limit {
                break;
            }
        } else {
            // Score the match using nucleo (path-aware fuzzy matching).
            // Prefer filename matches over deep path matches.
            let score = fuzzy_score_path(&rel_path, &q, &mut matcher, &mut buf);
            if let Some(s) = score {
                items.push((
                    s,
                    FileSearchEntry {
                        path: rel_path,
                        viewer,
                    },
                ));
            }
        }
    }

    // Sort by score (highest first) when query is present, alphabetically otherwise
    if q.is_empty() {
        items.sort_by(|a, b| a.1.path.cmp(&b.1.path));
    } else {
        items.sort_by_key(|item| std::cmp::Reverse(item.0));
        items.truncate(limit);
    }

    items.into_iter().map(|(_, entry)| entry).collect()
}

/// Score a file path against a fuzzy query using nucleo-matcher.
/// Returns None if the path doesn't match. Higher scores = better matches.
///
/// Scores each path segment individually and takes the best. All segments
/// get the same +1000 bonus so nucleo's match quality alone determines the
/// winner — an exact directory-name match (nucleo ≈ 244 → total 1244) beats
/// a scattered-char match in a long UUID filename (nucleo ≈ 142 → total 1142).
pub(crate) fn fuzzy_score_path(
    path: &str,
    query: &str,
    matcher: &mut nucleo_matcher::Matcher,
    buf: &mut Vec<char>,
) -> Option<i32> {
    use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};

    let pattern = Pattern::new(
        query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );

    let best_segment = path
        .split('/')
        .filter_map(|seg| {
            buf.clear();
            buf.extend(seg.chars());
            let haystack = nucleo_matcher::Utf32Str::Unicode(buf);
            pattern
                .score(haystack, matcher)
                .map(|s| i32::try_from(s).unwrap_or(i32::MAX).saturating_add(1000))
        })
        .max();

    if best_segment.is_some() {
        return best_segment;
    }

    // Nothing matched on any segment — try full path as last resort.
    buf.clear();
    buf.extend(path.chars());
    let haystack = nucleo_matcher::Utf32Str::Unicode(buf);
    pattern
        .score(haystack, matcher)
        .map(|s| i32::try_from(s).unwrap_or(i32::MAX))
}

const CODE_SEARCH_DEFAULT_LIMIT: usize = 50;
const CODE_SEARCH_MAX_LIMIT: usize = 100;
const CODE_SEARCH_MAX_FILE_BYTES: u64 = 1_000_000;
const CODE_SEARCH_MAX_SCANNED_FILES: usize = 5_000;
const CODE_SEARCH_MAX_SCANNED_BYTES: u64 = 32_000_000;

/// Gitignore-aware literal content search within the conversation's file root.
async fn search_conversation_code(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<CodeSearchQuery>,
) -> Result<Json<CodeSearchResponse>, AppError> {
    let q = query.q.trim();
    if q.is_empty() {
        return Ok(Json(CodeSearchResponse { items: Vec::new() }));
    }

    let conversation = state.runtime.db().get_conversation(&id).await?;

    let root = std::path::PathBuf::from(conversation.file_root());
    if !root.exists() {
        return Err(AppError::NotFound(
            "Conversation file root does not exist".to_string(),
        ));
    }

    let limit = query
        .limit
        .unwrap_or(CODE_SEARCH_DEFAULT_LIMIT)
        .clamp(1, CODE_SEARCH_MAX_LIMIT);
    let case_sensitive = q.chars().any(char::is_uppercase);
    let mut items = Vec::new();
    let mut scanned_files = 0usize;
    let mut scanned_bytes = 0u64;

    let walker = ignore::WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .filter_entry(|e| e.file_name() != ".git")
        .build();

    for result in walker {
        if items.len() >= limit
            || scanned_files >= CODE_SEARCH_MAX_SCANNED_FILES
            || scanned_bytes >= CODE_SEARCH_MAX_SCANNED_BYTES
        {
            break;
        }

        let Ok(entry) = result else { continue };
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            continue;
        }

        let abs_path = entry.path();
        // Only grep files the viewer would open as text; images and binaries
        // have no greppable text content.
        if !matches!(
            FileViewerKind::for_path(abs_path),
            FileViewerKind::Text { .. }
        ) {
            continue;
        }

        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let size = metadata.len();
        if size > CODE_SEARCH_MAX_FILE_BYTES {
            continue;
        }
        if scanned_bytes.saturating_add(size) > CODE_SEARCH_MAX_SCANNED_BYTES {
            break;
        }
        scanned_files += 1;
        scanned_bytes += size;

        let Ok(bytes) = fs::read(abs_path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(content) = String::from_utf8(bytes) else {
            continue;
        };
        let Ok(rel_path) = abs_path.strip_prefix(&root) else {
            continue;
        };
        let rel_path = rel_path.to_string_lossy().to_string();

        for (idx, raw_line) in content.lines().enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if let Some((match_start, match_end)) = find_literal_match(line, q, case_sensitive) {
                items.push(CodeSearchEntry {
                    path: rel_path.clone(),
                    line_number: idx + 1,
                    line_text: line.to_string(),
                    match_start,
                    match_end,
                });
                if items.len() >= limit {
                    break;
                }
            }
        }
    }

    Ok(Json(CodeSearchResponse { items }))
}

fn find_literal_match(line: &str, query: &str, case_sensitive: bool) -> Option<(usize, usize)> {
    if query.is_empty() {
        return None;
    }

    let line_chars: Vec<char> = line.chars().collect();
    let query_chars: Vec<char> = query.chars().collect();
    if query_chars.len() > line_chars.len() {
        return None;
    }

    for start in 0..=line_chars.len() - query_chars.len() {
        let matched = query_chars.iter().enumerate().all(|(offset, query_char)| {
            let line_char = line_chars[start + offset];
            if case_sensitive {
                line_char == *query_char
            } else {
                line_char.to_lowercase().eq(query_char.to_lowercase())
            }
        });
        if matched {
            return Some((start, start + query_chars.len()));
        }
    }
    None
}

/// Discover skills available for the conversation's working directory (REQ-IR-005).
///
/// Calls `discover_skills()` from `system_prompt.rs` and returns each skill's
/// name, description, and optional `argument_hint` for frontend autocomplete.
async fn list_conversation_skills(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<SkillsResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation(&id).await?;

    if conversation.runtime_role == crate::work_scope::RuntimeRole::Coordinator {
        if named_coordinator_name(&state, &conversation)
            .await?
            .is_some()
        {
            return Err(AppError::BadRequest(
                "Named Coordinator has no skills".to_string(),
            ));
        }
        return Ok(Json(SkillsResponse {
            skills: skill_entries_from_metadata(crate::skills::discover_user_skills(Some(
                state.runtime.runtime_home(),
            ))),
        }));
    }

    let cwd = std::path::PathBuf::from(&conversation.cwd);
    Ok(Json(SkillsResponse {
        skills: skill_entries_from_dir(&cwd),
    }))
}

/// Directory-scoped skill discovery for the new-conversation composer (REQ-IR-005).
///
/// Discovers skills from an explicit working directory rather than a
/// conversation's `cwd`, so the composer on the `/new` page — which has no
/// conversation yet — can offer the same `/skill` autocomplete.
async fn list_project_skills(
    Query(query): Query<ProjectSkillsQuery>,
) -> Result<Json<SkillsResponse>, AppError> {
    let cwd = std::path::PathBuf::from(&query.cwd);
    if !cwd.exists() || !cwd.is_dir() {
        return Err(AppError::BadRequest("Directory does not exist".to_string()));
    }
    Ok(Json(SkillsResponse {
        skills: skill_entries_from_dir(&cwd),
    }))
}

/// Discover skills available from `dir` and map them to API entries.
///
/// Walks the user's skill catalog (`discover_skills`) and flattens each
/// [`crate::system_prompt::SkillSource`] into a `(source, path)` pair for the
/// frontend. Shared by the
/// conversation-scoped and directory-scoped handlers.
fn skill_entries_from_dir(dir: &std::path::Path) -> Vec<SkillEntry> {
    skill_entries_from_metadata(crate::system_prompt::discover_skills(dir))
}

fn skill_entries_from_metadata(skills: Vec<crate::skills::SkillMetadata>) -> Vec<SkillEntry> {
    skills
        .into_iter()
        .map(|s| {
            let (source, path) = match &s.source {
                crate::system_prompt::SkillSource::Filesystem { path, source_dir } => {
                    (source_dir.clone(), path.to_string_lossy().to_string())
                }
                crate::system_prompt::SkillSource::Builtin { path } => {
                    ("builtin".to_string(), path.to_string_lossy().to_string())
                }
            };
            SkillEntry {
                name: s.name,
                description: s.description,
                argument_hint: s.argument_hint,
                source,
                path,
            }
        })
        .collect()
}

// ============================================================
// Tasks
// ============================================================

async fn task_entries_for_cwd(state: &AppState, cwd: &std::path::Path) -> Vec<TaskEntry> {
    let tasks_dir_name = taskmd_core::discover::discover_or_default(cwd)
        .to_string_lossy()
        .into_owned();
    let tasks_dir = cwd.join(&tasks_dir_name);

    let all_convs = state
        .runtime
        .db()
        .list_conversations()
        .await
        .unwrap_or_default();
    let target_project_id = state
        .runtime
        .db()
        .list_projects()
        .await
        .unwrap_or_default()
        .into_iter()
        .find(|p| std::path::Path::new(&p.canonical_path) == cwd)
        .map(|p| p.id);
    let task_to_slug: std::collections::HashMap<String, String> = all_convs
        .iter()
        .filter(|c| match target_project_id.as_deref() {
            Some(project_id) => c.project_id.as_deref() == Some(project_id),
            None => std::path::Path::new(&c.cwd) == cwd,
        })
        .filter_map(|c| {
            let task_id = c.conv_mode.task_id()?;
            let slug = c.slug.as_deref()?;
            Some((task_id.to_string(), slug.to_string()))
        })
        .collect();

    taskmd_core::tasks::list_tasks(&tasks_dir)
        .into_iter()
        .map(|t| {
            let conversation_slug = task_to_slug.get(&t.id).cloned();
            TaskEntry {
                id: t.id,
                priority: t.priority.to_string(),
                status: t.status.to_string(),
                slug: t.slug,
                path: t.path.to_string_lossy().into_owned(),
                source_ref: None,
                content: None,
                conversation_slug,
            }
        })
        .collect()
}

/// List task files from a project's tasks/ directory before a conversation exists.
async fn list_project_tasks(
    State(state): State<AppState>,
    Query(query): Query<ProjectTasksQuery>,
) -> Result<Json<TasksResponse>, AppError> {
    let cwd = std::path::PathBuf::from(&query.cwd);
    if !cwd.exists() || !cwd.is_dir() {
        return Err(AppError::BadRequest("Directory does not exist".to_string()));
    }
    Ok(Json(TasksResponse {
        tasks: task_entries_for_cwd(&state, &cwd).await,
    }))
}

/// List task files from the conversation's project tasks/ directory.
async fn list_conversation_tasks(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<TasksResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation(&id).await?;

    if conversation.runtime_role == crate::work_scope::RuntimeRole::Coordinator {
        return Err(AppError::BadRequest(
            "Coordinator has no filesystem environment".to_string(),
        ));
    }
    let cwd = std::path::PathBuf::from(&conversation.cwd);
    Ok(Json(TasksResponse {
        tasks: task_entries_for_cwd(&state, &cwd).await,
    }))
}

/// Status counts for a project's tasks/ directory. Scans the task files but
/// skips the conversation/project DB queries and slug mapping that
/// `task_entries_for_cwd` does — the collapsed header needs only the counts.
fn task_counts_for_cwd(cwd: &std::path::Path, current_task_id: Option<&str>) -> TaskCountResponse {
    let tasks_dir_name = taskmd_core::discover::discover_or_default(cwd)
        .to_string_lossy()
        .into_owned();
    let tasks_dir = cwd.join(&tasks_dir_name);

    let mut active = 0u32;
    let mut closed = 0u32;
    let mut blocked = 0u32;
    let mut current = false;
    for task in taskmd_core::tasks::list_tasks(&tasks_dir) {
        let status = task.status.to_string();
        if status == "done" || status == "wont-do" {
            closed += 1;
        } else {
            active += 1;
        }
        if status == "blocked" {
            blocked += 1;
        }
        if current_task_id.is_some_and(|id| id == task.id) {
            current = true;
        }
    }

    TaskCountResponse {
        active,
        closed,
        blocked,
        current,
    }
}

/// Lightweight task status counts for the conversation's project, for the Tasks
/// panel's collapsed header (full list fetched only on expand).
async fn get_conversation_task_count(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<TaskCountQuery>,
) -> Result<Json<TaskCountResponse>, AppError> {
    let conversation = state.runtime.db().get_conversation(&id).await?;

    if conversation.runtime_role == crate::work_scope::RuntimeRole::Coordinator {
        return Err(AppError::BadRequest(
            "Coordinator has no filesystem environment".to_string(),
        ));
    }
    let cwd = std::path::PathBuf::from(&conversation.cwd);
    Ok(Json(task_counts_for_cwd(
        &cwd,
        query.current_task_id.as_deref(),
    )))
}

/// Token usage totals for a conversation (own turns + root rollup including sub-agents).
async fn get_conversation_usage_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ConversationUsage>, AppError> {
    require_configured_owner_for_transcript(&state, &id).await?;
    let usage = state
        .db
        .get_conversation_usage(&id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(Json(usage))
}

// ============================================================
// Model Info (REQ-API-009)
// ============================================================

async fn list_models(State(state): State<AppState>) -> Json<ModelsResponse> {
    let models = state.llm_registry.available_model_info();
    let llm_configured = state.llm_registry.has_models();
    let helpers = state.llm_registry.unique_credential_helpers();

    let credential_status = if helpers.is_empty() {
        if llm_configured {
            CredentialStatusApi::Valid
        } else {
            CredentialStatusApi::NotConfigured
        }
    } else {
        let mut worst = CredentialStatusApi::Valid;
        for (helper, _) in &helpers {
            let status = credential_status_api(helper).await;
            if credential_status_severity(status) > credential_status_severity(worst) {
                worst = status;
            }
        }
        worst
    };

    let listing = state.llm_registry.listing_statuses();
    let mut access_plans = Vec::new();
    for plan in state.llm_registry.plan_statuses() {
        let plan_credential = match state
            .llm_registry
            .credential_helper_for_plan(plan.name.as_str())
        {
            Some(helper) => credential_status_api(&helper).await,
            None if plan.unavailable_reason.is_none() => CredentialStatusApi::Valid,
            None => CredentialStatusApi::NotConfigured,
        };
        access_plans.push(AccessPlanStatusApi {
            listing_status: listing
                .get(&plan.name)
                .copied()
                .unwrap_or(phoenix_llm::ListingStatus::NotConfigured),
            name: plan.name.to_string(),
            auth_kind: plan.auth_kind,
            unavailable_reason: plan.unavailable_reason,
            credential_status: plan_credential,
        });
    }

    Json(ModelsResponse {
        models,
        default: state.llm_registry.default_model_id(),
        llm_configured,
        credential_status,
        access_plans,
    })
}

async fn credential_status_api(helper: &phoenix_llm::CredentialHelper) -> CredentialStatusApi {
    use phoenix_llm::CredentialStatus;
    match helper.credential_status().await {
        CredentialStatus::Idle => CredentialStatusApi::Required,
        CredentialStatus::Running => CredentialStatusApi::Running,
        CredentialStatus::Valid => CredentialStatusApi::Valid,
        CredentialStatus::Failed => CredentialStatusApi::Failed,
    }
}

/// Aggregation order for the top-level status: failed > required > running > valid.
fn credential_status_severity(status: CredentialStatusApi) -> u8 {
    match status {
        CredentialStatusApi::NotConfigured | CredentialStatusApi::Valid => 0,
        CredentialStatusApi::Running => 1,
        CredentialStatusApi::Required => 2,
        CredentialStatusApi::Failed => 3,
    }
}

#[derive(Debug, Deserialize)]
struct CredentialHelperQuery {
    plan: Option<String>,
}

/// Run `plan`'s connectivity probe now, joining a check already in flight.
async fn check_plan_connectivity(
    State(state): State<AppState>,
    Path(plan): Path<String>,
) -> Response {
    if !state
        .llm_registry
        .plan_statuses()
        .iter()
        .any(|status| status.name.as_str() == plan)
    {
        return (
            StatusCode::NOT_FOUND,
            format!("unknown access plan '{plan}'"),
        )
            .into_response();
    }
    let response = match state.llm_registry.connectivity_checker_for_plan(&plan) {
        None => ConnectivityCheckResponse::NotConfigured,
        Some(checker) => match checker.check(phoenix_llm::CheckFreshness::Fresh).await {
            phoenix_llm::ProbeOutcome::Reachable => ConnectivityCheckResponse::Reachable,
            phoenix_llm::ProbeOutcome::Unreachable(failure) => {
                ConnectivityCheckResponse::Unreachable {
                    message: checker.user_message(&failure),
                }
            }
        },
    };
    Json(response).into_response()
}

/// The helper a credential endpoint acts on: the named plan's, or the only one.
#[allow(clippy::result_large_err)]
fn select_credential_helper(
    registry: &phoenix_llm::ModelRegistry,
    plan: Option<&str>,
) -> Result<std::sync::Arc<phoenix_llm::CredentialHelper>, axum::response::Response> {
    use axum::http::StatusCode;
    if let Some(plan) = plan {
        return registry.credential_helper_for_plan(plan).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                format!("access plan '{plan}' does not use a credential helper"),
            )
                .into_response()
        });
    }
    let mut helpers = registry.unique_credential_helpers();
    match helpers.len() {
        0 => Err((StatusCode::NOT_FOUND, "No credential helper configured").into_response()),
        1 => Ok(helpers.remove(0).0),
        _ => Err((
            StatusCode::BAD_REQUEST,
            "several access plans use a credential helper; pass ?plan=<name>",
        )
            .into_response()),
    }
}

// ============================================================
// Credential Helper
// ============================================================

/// SSE payload of one helper event. A failed run whose plan probe is
/// unreachable carries `connectivity_message`.
async fn credential_helper_event_json(
    event: &phoenix_llm::credential_helper::HelperEvent,
    checker: Option<&phoenix_llm::ConnectivityChecker>,
) -> serde_json::Value {
    use phoenix_llm::credential_helper::HelperEvent;
    match event {
        HelperEvent::Line(text) => serde_json::json!({ "type": "line", "text": text }),
        HelperEvent::Complete => serde_json::json!({ "type": "complete" }),
        HelperEvent::Error { exit_code, stderr } => {
            let mut data =
                serde_json::json!({ "type": "error", "exit_code": exit_code, "stderr": stderr });
            if let Some(checker) = checker {
                if let phoenix_llm::ProbeOutcome::Unreachable(failure) = checker
                    .check(phoenix_llm::CheckFreshness::ReuseRecent)
                    .await
                {
                    data["connectivity_message"] =
                        serde_json::Value::String(checker.user_message(&failure));
                }
            }
            data
        }
    }
}

/// Probe checker for a helper run: the named plan's, or, for a plan-less run
/// of the only helper, the first plan using that helper that declares a probe.
fn helper_run_checker(
    registry: &phoenix_llm::ModelRegistry,
    plan: Option<&str>,
    helper: &std::sync::Arc<phoenix_llm::CredentialHelper>,
) -> Option<std::sync::Arc<phoenix_llm::ConnectivityChecker>> {
    if let Some(plan) = plan {
        return registry.connectivity_checker_for_plan(plan);
    }
    registry
        .credential_helpers()
        .into_iter()
        .filter(|(_, candidate)| std::sync::Arc::ptr_eq(candidate, helper))
        .find_map(|(name, _)| registry.connectivity_checker_for_plan(name.as_str()))
}

async fn run_credential_helper(
    State(state): State<AppState>,
    Query(query): Query<CredentialHelperQuery>,
) -> impl IntoResponse {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use futures::StreamExt;
    use std::convert::Infallible;

    let hs = match select_credential_helper(&state.llm_registry, query.plan.as_deref()) {
        Ok(hs) => hs,
        Err(response) => return response,
    };

    let checker = helper_run_checker(&state.llm_registry, query.plan.as_deref(), &hs);
    let event_stream = hs.run_and_stream().await.then(move |ev| {
        let checker = checker.clone();
        async move {
            let data = credential_helper_event_json(&ev, checker.as_deref()).await;
            Ok::<Event, Infallible>(Event::default().event("message").data(data.to_string()))
        }
    });

    // Typed `ping` event with non-empty data so the client EventSource
    // observes the keep-alive (the previous `.text("ping")` form emitted an
    // SSE comment line that EventSource does NOT surface). See
    // specs/working-phase-visibility/ REQ-WPV-004 + design.md "Server
    // keep-alive observation."
    Sse::new(event_stream)
        .keep_alive(
            KeepAlive::new()
                .interval(std::time::Duration::from_secs(15))
                .event(Event::default().event("ping").data("ping")),
        )
        .into_response()
}

async fn invalidate_credential(
    State(state): State<AppState>,
    Query(query): Query<CredentialHelperQuery>,
) -> impl IntoResponse {
    use phoenix_llm::CredentialSource;

    let hs = match select_credential_helper(&state.llm_registry, query.plan.as_deref()) {
        Ok(hs) => hs,
        Err(response) => return response,
    };

    let was_valid = hs.invalidate().await;
    let status = if was_valid {
        "invalidated"
    } else {
        "already_idle"
    };
    tracing::info!(was_valid, "Credential manually invalidated via API");
    axum::Json(serde_json::json!({ "status": status })).into_response()
}

// ============================================================
// Environment Info
// ============================================================

async fn get_env(State(state): State<AppState>) -> Json<serde_json::Value> {
    let home = state.runtime_env.home().to_string_lossy().into_owned();
    Json(serde_json::json!({ "home_dir": home }))
}

// ============================================================
// Version
// ============================================================

async fn get_version() -> &'static str {
    concat!("phoenix-ide ", env!("CARGO_PKG_VERSION"))
}

fn version_json_payload(socket_activated: bool) -> serde_json::Value {
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "git_sha": env!("PHOENIX_GIT_SHA"),
        "socket_activated": socket_activated,
    })
}

async fn get_version_json() -> impl IntoResponse {
    Json(version_json_payload(
        crate::hot_restart::is_socket_activated(),
    ))
}

#[cfg(test)]
#[test]
fn version_json_reports_runtime_socket_activation() {
    let socket_activated = crate::hot_restart::is_socket_activated();
    assert_eq!(
        version_json_payload(socket_activated).get("socket_activated"),
        Some(&serde_json::Value::Bool(socket_activated))
    );
}

#[derive(Deserialize)]
struct McpStatusQuery {
    fresh_scope_slot: Option<String>,
    fresh_scope_predecessor: Option<phoenix_core::mcp_oauth_grant::McpOAuthGrantId>,
    broker_grant: Option<String>,
    ember_grant: Option<String>,
    consumer_slot: Option<String>,
    consumer_tool: Option<String>,
    consumer_product: Option<phoenix_core::domain::product_conversation::ProductConversationId>,
}

enum McpGrantInspection {
    Broker(String),
    Ember(String),
}

async fn mcp_review_response(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    let matched_path = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(axum::extract::MatchedPath::as_str);
    let receipt = matched_path == Some(MCP_OAUTH_RECEIPT_PATH);
    let ready_return = matched_path == Some(MCP_READY_RETURN_PATH);
    let inspection = matched_path == Some(MCP_SAVED_DESKTOP_GRANT_PATH)
        || (request.uri().path() == MCP_STATUS_PATH
            && Query::<McpStatusQuery>::try_from_uri(request.uri()).map_or(
                true,
                |Query(query)| {
                    query.ember_grant.is_some()
                        || query.fresh_scope_slot.is_some()
                        || query.fresh_scope_predecessor.is_some()
                        || query.consumer_slot.is_some()
                        || query.consumer_tool.is_some()
                        || query.consumer_product.is_some()
                },
            ));
    let denied = if state.password.is_some() {
        None
    } else if receipt || inspection {
        super::auth::reject_disallowed_passwordless_review_origin(
            &request,
            state.deployment.tls.enabled,
        )
    } else if ready_return {
        super::auth::reject_disallowed_browser_origin(&request, state.deployment.tls.enabled)
    } else {
        None
    };
    let response = match denied {
        Some(response) => response,
        None => next.run(request).await,
    };
    if receipt || ready_return {
        mcp_oauth_response(response)
    } else if inspection {
        mcp_inspection_response(response)
    } else {
        response
    }
}

fn mcp_direct_owner_local(
    state: &AppState,
    peer: Option<&axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: &axum::http::HeaderMap,
    ember_inspection: bool,
) -> bool {
    peer.is_some_and(|axum::Extension(axum::extract::ConnectInfo(peer))| {
        let peer = peer.ip().to_canonical();
        let listener = state.deployment.bind_address.ip().to_canonical();
        let direct_loopback = peer.is_loopback() && listener.is_loopback();
        let forwarded = headers.keys().any(|name| {
            let name = name.as_str();
            name == "forwarded"
                || name.starts_with("x-forwarded-")
                || (name == "x-real-ip" && ember_inspection)
        });
        !forwarded
            && super::local_reveal::client_is_local(peer, headers)
            && (direct_loopback || (state.deployment.tls.enabled && state.password.is_some()))
    })
}

fn mcp_consumer_reply(
    status: phoenix_core::domain::mcp_consumer_status::ConsumerStatus,
    expiry: phoenix_core::domain::mcp_permission_comparison::SavedExpiry,
) -> Response {
    use phoenix_core::domain::mcp_permission_comparison::SavedExpiry;
    let saved_expiry = match expiry {
        SavedExpiry::Unknown => "unknown",
        SavedExpiry::NotExpired => "not_expired",
        SavedExpiry::Expired => "expired",
    };
    Json(serde_json::json!({"status": status, "message": status.message(), "saved_expiry": saved_expiry})).into_response()
}

async fn mcp_consumer_status(state: &AppState, query: McpStatusQuery) -> Response {
    use phoenix_core::domain::{
        mcp_consent::IssuedScopeEvidence,
        mcp_consumer_status::ConsumerStatus,
        mcp_permission_comparison::{
            compare, Consumer, GrantBinding, RenewalEvidence, SavedExpiry, SavedFacts,
        },
    };
    let (Some(slot), Some(tool)) = (query.consumer_slot, query.consumer_tool) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if query.broker_grant.is_some()
        || query.ember_grant.is_some()
        || !phoenix_skills::external::is_valid_extension_name(&slot)
        || tool.is_empty()
        || tool.len() > 256
        || tool.chars().any(char::is_control)
        || query
            .consumer_product
            .as_ref()
            .is_some_and(|id| id.as_str().len() > 256 || id.as_str().chars().any(char::is_control))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(saved) = state.db.mcp_oauth_saved_status(&slot).await else {
        return mcp_consumer_reply(ConsumerStatus::Unavailable, SavedExpiry::Unknown);
    };
    let now = phoenix_time::utc_now().timestamp();
    let facts = saved.as_ref().map(|saved| SavedFacts {
        binding: GrantBinding {
            slot: &slot,
            resource: &saved.resource_uri,
            grant: saved.grant_id,
        },
        expires_at: Some(saved.expires_at),
        scopes: None,
        scope_evidence: IssuedScopeEvidence::Unproven,
        renewal_evidence: if saved.renewal_details_recorded {
            RenewalEvidence::CredentialAndTargetRecorded
        } else {
            RenewalEvidence::Unverified
        },
    });
    let ordinary = compare(Consumer::Ordinary, None, facts, &tool, now);
    let Some(product) = query.consumer_product else {
        use phoenix_mcp::CachedOrdinaryAccess;
        let (status, expiry) = match state
            .mcp_manager
            .observe_cached_ordinary_tool(
                &slot,
                &tool,
                saved
                    .as_ref()
                    .map(|row| (row.grant_id, row.resource_uri.as_str())),
            )
            .await
        {
            CachedOrdinaryAccess::Selected {
                saved_grant_matches,
            } => {
                let expiry = if saved_grant_matches {
                    ordinary.saved_expiry
                } else {
                    SavedExpiry::Unknown
                };
                let status = if expiry == SavedExpiry::Expired {
                    ConsumerStatus::CachedOrdinaryToolLoginExpired
                } else {
                    ConsumerStatus::CachedOrdinaryToolAvailable
                };
                (status, expiry)
            }
            CachedOrdinaryAccess::SharedReviewRequired => {
                (ConsumerStatus::ReviewAccess, SavedExpiry::Unknown)
            }
            CachedOrdinaryAccess::Unavailable => {
                (ConsumerStatus::Unavailable, SavedExpiry::Unknown)
            }
        };
        return mcp_consumer_reply(status, expiry);
    };
    mcp_named_consumer_status(
        state,
        &product,
        &slot,
        &tool,
        facts,
        now,
        ordinary.saved_expiry,
    )
    .await
}

async fn mcp_named_consumer_status(
    state: &AppState,
    product: &phoenix_core::domain::product_conversation::ProductConversationId,
    slot: &str,
    tool: &str,
    facts: Option<phoenix_core::domain::mcp_permission_comparison::SavedFacts<'_>>,
    now: i64,
    saved_expiry: phoenix_core::domain::mcp_permission_comparison::SavedExpiry,
) -> Response {
    use phoenix_core::domain::{
        mcp_consumer_status::{consumer_status, ConsumerStatus, LocalCheck, RecoveryStatus},
        mcp_permission_comparison::{
            compare, Consumer, GrantBinding, Review, ReviewComparison, SavedExpiry, ToolReference,
        },
    };
    use phoenix_db::named_coordinators::CoordinatorIdentity;
    let Ok(CoordinatorIdentity::Named { name }) = state.db.coordinator_identity(product).await
    else {
        return mcp_consumer_reply(ConsumerStatus::Unavailable, saved_expiry);
    };
    if !state.runtime.named_coordinator_enabled(&name) {
        return mcp_consumer_reply(ConsumerStatus::Unavailable, saved_expiry);
    }
    let extensions = state.runtime.coordinator_extensions_for(product);
    let pin = extensions
        .as_ref()
        .and_then(|extensions| extensions.policy().native_oauth_server(slot));
    let resource = pin.map(|pin| phoenix_mcp::oauth::canonical_resource(&pin.endpoint));
    let review = pin
        .zip(resource.as_deref())
        .map(|(pin, resource)| Review::Named {
            product: product.as_str(),
            reference: ToolReference {
                binding: GrantBinding {
                    slot,
                    resource,
                    grant: pin.grant_id,
                },
                tools: &pin.tools,
            },
        });
    let observation = compare(Consumer::Named(product.as_str()), review, facts, tool, now);
    let check = match observation.review {
        ReviewComparison::ReferenceMatches => {
            let Some(pin) = pin else {
                return mcp_consumer_reply(ConsumerStatus::Unavailable, observation.saved_expiry);
            };
            if observation.saved_expiry == SavedExpiry::Expired {
                if state
                    .mcp_manager
                    .observe_expired_named_binding(slot, pin)
                    .await
                {
                    LocalCheck::SignInRequired
                } else {
                    LocalCheck::Unavailable
                }
            } else if state
                .mcp_manager
                .observe_cached_named_tool(slot, tool, pin)
                .await
            {
                LocalCheck::LocallyCleared
            } else {
                LocalCheck::Unavailable
            }
        }
        ReviewComparison::MissingReview
        | ReviewComparison::DifferentGrant
        | ReviewComparison::DifferentResource
        | ReviewComparison::ToolNotSelected => LocalCheck::ReviewRequired,
        ReviewComparison::NoSavedGrant
        | ReviewComparison::NotRequiredByIndependentOrdinary
        | ReviewComparison::DifferentConsumer
        | ReviewComparison::ScopesUnavailable
        | ReviewComparison::DifferentScopes => LocalCheck::Unavailable,
    };
    mcp_consumer_reply(
        consumer_status(observation, check, RecoveryStatus::NotEstablished),
        observation.saved_expiry,
    )
}

async fn mcp_fresh_scope_ceiling(
    state: &AppState,
    query: McpStatusQuery,
    direct: bool,
) -> Response {
    if !direct {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (Some(slot), Some(predecessor)) = (query.fresh_scope_slot, query.fresh_scope_predecessor)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if query.broker_grant.is_some()
        || query.ember_grant.is_some()
        || query.consumer_slot.is_some()
        || query.consumer_tool.is_some()
        || query.consumer_product.is_some()
        || !phoenix_skills::external::is_valid_extension_name(&slot)
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    match state.mcp_manager.fresh_legacy_scope_ceiling(&slot, predecessor).await {
        Some(saved_scope_ceiling) => Json(serde_json::json!({"predecessor": predecessor, "saved_scope_ceiling": saved_scope_ceiling})).into_response(),
        None => StatusCode::CONFLICT.into_response(),
    }
}

/// Return ordinary status, or a local owner's exact-slot grant projection.
async fn mcp_status(
    State(state): State<AppState>,
    _owner: super::auth::OwnerAuthenticated,
    axum::Extension(ingress): axum::Extension<super::auth::OwnerIngress>,
    Query(query): Query<McpStatusQuery>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
) -> Response {
    use phoenix_mcp::NativeOAuthGrantReview;

    if query.fresh_scope_slot.is_some() || query.fresh_scope_predecessor.is_some() {
        let direct = matches!(ingress, super::auth::OwnerIngress::CredentialVerified)
            && mcp_direct_owner_local(&state, peer.as_ref(), &headers, true);
        return mcp_inspection_response(mcp_fresh_scope_ceiling(&state, query, direct).await);
    }

    if query.consumer_slot.is_some()
        || query.consumer_tool.is_some()
        || query.consumer_product.is_some()
    {
        if !matches!(ingress, super::auth::OwnerIngress::CredentialVerified)
            || !mcp_direct_owner_local(&state, peer.as_ref(), &headers, true)
        {
            return mcp_inspection_response(StatusCode::FORBIDDEN.into_response());
        }
        return mcp_inspection_response(mcp_consumer_status(&state, query).await);
    }

    let inspection = match (query.broker_grant, query.ember_grant) {
        (None, None) => {
            let direct_owner = matches!(ingress, super::auth::OwnerIngress::CredentialVerified)
                && mcp_direct_owner_local(&state, peer.as_ref(), &headers, true);
            let response = Json(
                state
                    .mcp_manager
                    .status_with_owner_replacement(direct_owner)
                    .await,
            )
            .into_response();
            return if direct_owner {
                mcp_inspection_response(response)
            } else {
                response
            };
        }
        (Some(_), Some(_)) => return StatusCode::BAD_REQUEST.into_response(),
        (Some(slot), None) => McpGrantInspection::Broker(slot),
        (None, Some(slot)) => McpGrantInspection::Ember(slot),
    };
    let slot = match &inspection {
        McpGrantInspection::Broker(slot) | McpGrantInspection::Ember(slot) => slot,
    };
    let direct_local = mcp_direct_owner_local(
        &state,
        peer.as_ref(),
        &headers,
        matches!(&inspection, McpGrantInspection::Ember(_)),
    );
    let response = if !direct_local {
        StatusCode::FORBIDDEN.into_response()
    } else if slot.is_empty() || slot.len() > 256 || slot.chars().any(char::is_control) {
        StatusCode::BAD_REQUEST.into_response()
    } else {
        match inspection {
            McpGrantInspection::Broker(slot) => {
                Json(crate::mcp_broker::inspect(&state.db, &state.mcp_manager, &slot).await)
                    .into_response()
            }
            McpGrantInspection::Ember(slot) => {
                if raw_query.is_none_or(|raw| raw.contains('&'))
                    || !phoenix_skills::external::is_valid_extension_name(&slot)
                {
                    return mcp_inspection_response(StatusCode::BAD_REQUEST.into_response());
                }
                let projection = match state.mcp_manager.review_native_oauth_grant(&slot).await {
                    NativeOAuthGrantReview::ReviewRequired(grant_id) => serde_json::json!({
                        "status": "review_required",
                        "grant_id": grant_id,
                    }),
                    NativeOAuthGrantReview::SavedManagementIneligible(grant_id) => {
                        serde_json::json!({
                            "status": "not_eligible",
                            "reason": "gmail_desktop_management_saved_ineligible",
                            "saved_grant_id": grant_id,
                        })
                    }
                    NativeOAuthGrantReview::ReauthorizationRequired => serde_json::json!({
                        "status": "not_eligible",
                        "reason": "native_oauth_reauthorization_required",
                    }),
                    NativeOAuthGrantReview::Unavailable => serde_json::json!({
                        "status": "not_eligible",
                        "reason": "native_oauth_grant_unavailable",
                    }),
                };
                Json(projection).into_response()
            }
        }
    };
    mcp_inspection_response(response)
}

async fn remove_mcp_desktop_grant(
    State(state): State<AppState>,
    _owner: super::auth::OwnerAuthenticated,
    axum::Extension(ingress): axum::Extension<super::auth::OwnerIngress>,
    Path((name, kind, grant_id)): Path<(
        String,
        phoenix_core::mcp_oauth_grant::RemovableGmailDesktopGrantKind,
        phoenix_core::mcp_oauth_grant::McpOAuthGrantId,
    )>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
) -> StatusCode {
    if !matches!(ingress, super::auth::OwnerIngress::CredentialVerified)
        || !mcp_direct_owner_local(&state, peer.as_ref(), &headers, true)
    {
        return StatusCode::FORBIDDEN;
    }
    if !phoenix_skills::external::is_valid_extension_name(&name) {
        return StatusCode::BAD_REQUEST;
    }
    match state
        .mcp_manager
        .remove_saved_gmail_desktop_grant(
            &name,
            phoenix_core::mcp_oauth_grant::RemovableGmailDesktopGrant { grant_id, kind },
        )
        .await
    {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::CONFLICT,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn mcp_inspection_response(mut response: Response) -> Response {
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

/// Reload MCP server configurations: disconnect removed servers,
/// connect newly added ones, leave existing ones untouched.
async fn reload_mcp(State(state): State<AppState>) -> impl IntoResponse {
    let result = match state.mcp_manager.reload().await {
        Ok(result) => result,
        Err(error) => {
            tracing::warn!(%error, "MCP configuration could not be reloaded");
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": error })),
            )
                .into_response();
        }
    };
    tracing::info!(
        added = ?result.added,
        removed = ?result.removed,
        restarted = ?result.restarted,
        failed = ?result.failed,
        unchanged = result.unchanged.len(),
        "MCP config reloaded"
    );
    Json(result).into_response()
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmMcpReplacement {
    replace_predecessor: phoenix_core::mcp_oauth_grant::McpOAuthGrantId,
    #[serde(default)]
    gmail_management: bool,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FreshMcpRequest {
    fresh_predecessor: phoenix_core::mcp_oauth_grant::McpOAuthGrantId,
    fresh_permissions: String,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum OwnerMcpReplacement {
    Confirmed(ConfirmMcpReplacement),
    Fresh(FreshMcpRequest),
}

async fn reauthorize_mcp_server(
    State(state): State<AppState>,
    _owner: super::auth::OwnerAuthenticated,
    axum::Extension(ingress): axum::Extension<super::auth::OwnerIngress>,
    Path(name): Path<String>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
    request: axum::extract::Request,
) -> Response {
    use axum::extract::FromRequest as _;

    let reviewed = if headers.contains_key(axum::http::header::CONTENT_TYPE) {
        match Json::<OwnerMcpReplacement>::from_request(request, &state).await {
            Ok(Json(body)) => Some(body),
            Err(_) => return mcp_inspection_response(StatusCode::BAD_REQUEST.into_response()),
        }
    } else {
        match axum::body::Bytes::from_request(request, &state).await {
            Ok(bytes) if bytes.is_empty() => None,
            _ => return mcp_inspection_response(StatusCode::BAD_REQUEST.into_response()),
        }
    };
    let response = if reviewed.is_some()
        && (!matches!(ingress, super::auth::OwnerIngress::CredentialVerified)
            || !mcp_direct_owner_local(&state, peer.as_ref(), &headers, true))
    {
        StatusCode::FORBIDDEN.into_response()
    } else if phoenix_skills::external::is_valid_extension_name(&name) {
        let result = match reviewed {
            Some(OwnerMcpReplacement::Fresh(body)) => {
                state
                    .mcp_manager
                    .begin_fresh_legacy_reauthorization(
                        &name,
                        body.fresh_predecessor,
                        &body.fresh_permissions,
                    )
                    .await
            }
            Some(OwnerMcpReplacement::Confirmed(body)) => {
                state
                    .mcp_manager
                    .begin_confirmed_reauthorization(
                        &name,
                        Some(body.replace_predecessor),
                        body.gmail_management,
                    )
                    .await
            }
            None => {
                state
                    .mcp_manager
                    .begin_ready_reauthorization(&name, None)
                    .await
            }
        };
        match result {
            Ok(started) => Json(started).into_response(),
            Err(error) => (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "error": error })),
            )
                .into_response(),
        }
    } else {
        StatusCode::BAD_REQUEST.into_response()
    };
    mcp_inspection_response(response)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct McpReadyReturnQuery {
    attempt_id: uuid::Uuid,
}

#[derive(serde::Serialize)]
struct McpReadyReturn {
    status: phoenix_mcp::ReadyReauthorizationResult,
}

async fn mcp_ready_reauthorization_result(
    State(state): State<AppState>,
    _owner: super::auth::OwnerAuthenticated,
    name: Result<Path<String>, axum::extract::rejection::PathRejection>,
    uri: axum::http::Uri,
) -> Response {
    let (Ok(Path(name)), Ok(Query(query))) =
        (name, Query::<McpReadyReturnQuery>::try_from_uri(&uri))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !phoenix_skills::external::is_valid_extension_name(&name) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let status = state
        .mcp_manager
        .ready_reauthorization_result(&name, query.attempt_id)
        .await;
    Json(McpReadyReturn { status }).into_response()
}

async fn persist_mcp_server_enabled(
    state: &AppState,
    name: &str,
    enabled: bool,
) -> Result<(), String> {
    let db = state.db.clone();
    let manager = Arc::clone(&state.mcp_manager);
    let name = name.to_owned();
    tokio::spawn(async move {
        manager
            .set_server_enabled(&name, enabled, async {
                if enabled {
                    db.enable_mcp_server(&name).await
                } else {
                    db.disable_mcp_server(&name).await
                }
            })
            .await
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Disable an MCP server: its tools are excluded from conversations.
/// The server stays connected for instant re-enable.
async fn disable_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = persist_mcp_server_enabled(&state, &name, false).await {
        tracing::warn!(server = %name, error = %e, "Failed to persist MCP server disable");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
            .into_response();
    }
    tracing::info!(server = %name, "MCP server disabled");
    Json(serde_json::json!({"ok": true})).into_response()
}

/// Query parameters of an OAuth authorization-code redirect (RFC 6749 §4.1.2
/// plus the `iss` of RFC 9207). Either `code` (success) or `error` (denial)
/// is present.
#[derive(serde::Deserialize)]
struct McpOAuthCallbackParams {
    code: Option<String>,
    state: Option<String>,
    iss: Option<String>,
    error: Option<String>,
}

/// Render the minimal page the operator's browser lands on after the
/// authorization server redirects. No app chrome: the tab's only job is to
/// report the outcome and be closed.
fn mcp_oauth_callback_page(title: &str, detail: &str) -> Html<String> {
    mcp_oauth_callback_page_with_receipt(title, detail, None)
}

fn mcp_oauth_callback_page_with_receipt(
    title: &str,
    detail: &str,
    receipt: Option<uuid::Uuid>,
) -> Html<String> {
    let title = html_escape(title);
    let detail = html_escape(detail);
    let receipt = receipt.map_or_else(String::new, |id| {
        format!(
            "<p><a href=\"/api/mcp/oauth/receipt/{id}\">Review this sign-in's saved grant</a></p>"
        )
    });
    Html(format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family: system-ui, sans-serif; margin: 4rem auto; max-width: 32rem;\">\
         <h1 style=\"font-size: 1.2rem;\">{title}</h1><p>{detail}</p>{receipt}\
         <p>You can close this tab and return to Phoenix.</p></body></html>"
    ))
}

fn mcp_oauth_authorization_error(code: &str) -> &'static str {
    match code {
        "access_denied" => "The provider denied sign-in. Check that you used the intended account and that your organization allows this app.",
        "invalid_scope" => "The provider rejected the requested permissions before issuing an authorization code. No new login was saved. Ask the connector administrator or provider to confirm the supported sign-in request before trying again.",
        "invalid_client" | "unauthorized_client" => "The provider did not accept this app for sign-in. Ask your administrator or the provider to check its OAuth client registration.",
        "invalid_request" | "unsupported_response_type" => "The provider rejected the sign-in request. Ask your administrator or the provider to check the app’s sign-in settings.",
        "login_required" | "interaction_required" | "consent_required" => "The provider requires sign-in or consent in its browser tab. Use the intended account and follow the provider’s instructions.",
        "server_error" | "temporarily_unavailable" => "The provider reported a problem with its sign-in service. Check the provider’s status before trying again.",
        _ => "The authorization server denied sign-in or reported an error.",
    }
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn mcp_oauth_receipt(
    State(state): State<AppState>,
    _owner: super::auth::OwnerAuthenticated,
    Path(id): Path<uuid::Uuid>,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let response = if !mcp_direct_owner_local(&state, peer.as_ref(), &headers, true) {
        StatusCode::FORBIDDEN.into_response()
    } else if let Some(grant_id) = state.mcp_manager.native_oauth_completion(id) {
        mcp_oauth_callback_page(
            "Sign-in receipt",
            &format!("Saved OAuth grant ID: {grant_id}"),
        )
        .into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            mcp_oauth_callback_page(
                "Receipt unavailable",
                "Start a fresh owner sign-in to obtain a new receipt.",
            ),
        )
            .into_response()
    };
    mcp_oauth_response(response)
}

/// The local OAuth redirect endpoint for MCP servers (REQ-MCP-011): validates
/// the callback against the pending flow (state nonce + iss), exchanges the
/// code, and reconnects the server in the background.
async fn mcp_oauth_callback(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    peer: Option<axum::Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Ok(Query(params)) = Query::<McpOAuthCallbackParams>::try_from_uri(&uri) else {
        return malformed_mcp_oauth_callback();
    };
    let Some(state_nonce) = params.state.as_deref().filter(|value| !value.is_empty()) else {
        return malformed_mcp_oauth_callback();
    };
    let failure = match (params.code.as_deref(), params.error.as_deref()) {
        (Some(code), None) if !code.is_empty() => {
            match state
                .mcp_manager
                .complete_oauth_authorization_with_grant(state_nonce, code, params.iss.as_deref())
                .await
            {
                Ok(completed) => {
                    let receipt = mcp_direct_owner_local(&state, peer.as_ref(), &headers, true)
                        .then(|| {
                            state
                                .mcp_manager
                                .remember_native_oauth_completion(&completed)
                        })
                        .flatten();
                    let (title, detail) = if completed.saved_management() {
                        (
                            "Gmail permissions saved",
                            "No tools are enabled by this sign-in. Review the exact grant and update the trusted shared tool selection before use.".to_owned(),
                        )
                    } else if completed.needs_ready_reconnect() {
                        (
                            "Authorization saved; connection not ready",
                            phoenix_mcp::oauth::OAuthCallbackError::ReadyReconnect.to_string(),
                        )
                    } else {
                        (
                            "Authorization complete",
                            format!(
                                "Phoenix is connecting to MCP server '{}'.",
                                completed.server_name
                            ),
                        )
                    };
                    return mcp_oauth_response(
                        mcp_oauth_callback_page_with_receipt(title, &detail, receipt)
                            .into_response(),
                    );
                }
                Err(error) => error,
            }
        }
        (None, Some(error)) if !error.is_empty() => {
            match state
                .mcp_manager
                .fail_oauth_authorization(state_nonce, params.iss.as_deref())
                .await
            {
                Ok(()) => {
                    return mcp_oauth_response(
                        (
                            StatusCode::BAD_REQUEST,
                            [
                                (axum::http::header::CACHE_CONTROL, "no-store"),
                                (axum::http::header::REFERRER_POLICY, "no-referrer"),
                            ],
                            mcp_oauth_callback_page(
                                "Authorization failed",
                                mcp_oauth_authorization_error(error),
                            ),
                        )
                            .into_response(),
                    );
                }
                Err(error) => error,
            }
        }
        _ => return malformed_mcp_oauth_callback(),
    };
    tracing::warn!(diagnostic = %failure, "MCP OAuth callback rejected");
    mcp_oauth_response(
        (
            StatusCode::BAD_REQUEST,
            mcp_oauth_callback_page("Authorization failed", &failure.to_string()),
        )
            .into_response(),
    )
}

fn mcp_oauth_response(mut response: Response) -> Response {
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response.headers_mut().insert(
        axum::http::header::REFERRER_POLICY,
        axum::http::HeaderValue::from_static("no-referrer"),
    );
    response
}

fn malformed_mcp_oauth_callback() -> Response {
    tracing::warn!("Malformed MCP OAuth callback");
    mcp_oauth_response(
        (
            StatusCode::BAD_REQUEST,
            mcp_oauth_callback_page(
                "Invalid callback",
                "The redirect must contain a state and exactly one authorization code or error.",
            ),
        )
            .into_response(),
    )
}

/// Re-enable a previously disabled MCP server.
async fn enable_mcp_server(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = persist_mcp_server_enabled(&state, &name, true).await {
        tracing::warn!(server = %name, error = %e, "Failed to persist MCP server enable");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
            .into_response();
    }
    tracing::info!(server = %name, "MCP server enabled");
    Json(serde_json::json!({"ok": true})).into_response()
}

// ============================================================
// Slug Generation (REQ-API-002)
// ============================================================

/// Slugify a human-readable label (e.g. "Shell integration setup (zsh)") into
/// a kebab-case slug (e.g. "shell-integration-setup-zsh"). Used for seeded
/// conversation titles when the LLM title generator would receive empty text.
/// Longest slug [`slugify_label`] emits; keeps branch names and URL slugs
/// derived from free-form titles under the 255-byte path-component limit.
pub(crate) const MAX_LABEL_SLUG_LEN: usize = 100;

pub(crate) fn slugify_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len().min(MAX_LABEL_SLUG_LEN));
    let mut prev_dash = true;
    for ch in label.chars() {
        if out.len() >= MAX_LABEL_SLUG_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_string()
}

pub(crate) fn generate_slug() -> String {
    let now = phoenix_time::local_now();

    // Day of week
    let day = match now.weekday() {
        chrono::Weekday::Mon => "monday",
        chrono::Weekday::Tue => "tuesday",
        chrono::Weekday::Wed => "wednesday",
        chrono::Weekday::Thu => "thursday",
        chrono::Weekday::Fri => "friday",
        chrono::Weekday::Sat => "saturday",
        chrono::Weekday::Sun => "sunday",
    };

    // Time of day
    let time = match now.hour() {
        6..=11 => "morning",
        12..=16 => "afternoon",
        17..=20 => "evening",
        _ => "night",
    };

    // Random words
    let words = &[
        "autumn",
        "river",
        "mountain",
        "forest",
        "meadow",
        "ocean",
        "desert",
        "valley",
        "sunrise",
        "sunset",
        "thunder",
        "lightning",
        "rainbow",
        "crystal",
        "shadow",
        "light",
        "ancient",
        "swift",
        "quiet",
        "brave",
        "golden",
        "silver",
        "azure",
        "emerald",
        "phoenix",
        "dragon",
        "falcon",
        "wolf",
        "raven",
        "tiger",
        "eagle",
        "fox",
        "dream",
        "spark",
        "flame",
        "frost",
        "storm",
        "breeze",
        "tide",
        "star",
    ];

    let mut rng = rand::rng();
    let adjective = words.choose(&mut rng).unwrap_or(&"blue");
    let noun = words.choose(&mut rng).unwrap_or(&"sky");

    format!("{day}-{time}-{adjective}-{noun}")
}

// ============================================================
// Share Mode (REQ-AUTH-004 through REQ-AUTH-008)
// ============================================================

/// Create a share token for a conversation (by slug) and redirect to the share URL.
///
/// REQ-AUTH-004: If a token already exists, reuses it. Always redirects to `/s/{token}`.
async fn create_or_redirect_share(
    State(state): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Redirect, AppError> {
    let conversation = state.runtime.db().get_conversation_by_slug(&slug).await?;
    if named_coordinator_name(&state, &conversation)
        .await?
        .is_some()
    {
        return Err(AppError::Forbidden(
            "Named Coordinator history cannot be shared".into(),
        ));
    }

    let token = state
        .db
        .create_share_token(&conversation.id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    Ok(Redirect::to(&format!("/s/{token}")))
}

/// Serve the SPA for a share link. The frontend handles rendering in read-only mode.
///
/// REQ-AUTH-005: Validates that the token exists before serving the page.
async fn serve_share_page(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    // Validate token exists
    state
        .db
        .get_share_token_by_token(&token)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(|| {
            AppError::NotFound("Share link not found or has been revoked".to_string())
        })?;

    match get_index_response() {
        Some(response) => Ok(response),
        None => Ok((
            StatusCode::NOT_FOUND,
            Html(
                "<h1>404 - UI not found. Build with: corepack pnpm --dir ui run build</h1>"
                    .to_string(),
            ),
        )
            .into_response()),
    }
}

/// Return conversation data + messages for a shared conversation.
///
/// REQ-AUTH-006: Validates share token instead of password.
async fn get_shared_conversation(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Json<ConversationWithMessagesResponse>, AppError> {
    let (conversation_id, _) = state
        .db
        .get_share_token_by_token(&token)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(|| AppError::NotFound("Invalid share token".to_string()))?;

    let conversation = state
        .runtime
        .db()
        .get_conversation(&conversation_id)
        .await?;

    let messages = state
        .runtime
        .db()
        .get_messages(&conversation_id)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let presentations = EventPresentations::load_shared(&state.db, &messages).await;
    let enriched_msgs: Vec<super::wire::EnrichedMessage> = messages
        .iter()
        .map(|message| presentations.enrich(message))
        .collect();

    let context_window_size = messages
        .iter()
        .filter_map(|m| m.usage_data.as_ref())
        .next_back()
        .map_or(0, crate::db::UsageData::context_window_used);

    Ok(Json(ConversationWithMessagesResponse {
        conversation: conversation_to_json_with_seed(&state, &conversation, false).await?,
        messages: enriched_msgs,
        agent_working: conversation.is_agent_working(),
        presentation_mode: conv_presentation_mode(&conversation).to_string(),
        context_window_size,
    }))
}

/// SSE stream for a shared conversation. Validates token, then subscribes.
///
/// REQ-AUTH-006 + REQ-AUTH-007: Token-validated, supports multiple simultaneous viewers.
#[allow(clippy::too_many_lines)]
async fn shared_sse_stream(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let (conversation_id, _) = state
        .db
        .get_share_token_by_token(&token)
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .ok_or_else(|| AppError::NotFound("Invalid share token".to_string()))?;

    // A read-only share viewer must never *start* a runtime: `shared_sse_stream`
    // is auth-exempt (token-gated), so calling `get_or_create` here would let an
    // unauthenticated caller spawn an executor and allocate server resources for
    // a conversation that is otherwise idle. Attach to a live runtime only if one
    // is already running; otherwise serve the static transcript from a fresh
    // broadcaster seeded at the last persisted sequence id (the DB messages below
    // carry the full history). Live events then begin only if/when an
    // authenticated path starts the runtime.
    let (broadcast_tx, broadcast_rx) =
        if let Some(handle) = state.runtime.try_get_handle(&conversation_id).await {
            let broadcast_rx = handle.broadcast_tx.subscribe();
            (handle.broadcast_tx, broadcast_rx)
        } else {
            let last_sequence_id = state
                .runtime
                .db()
                .get_last_sequence_id(&conversation_id)
                .await
                .unwrap_or(0);
            let broadcaster = crate::runtime::SseBroadcaster::new(1, last_sequence_id);
            let broadcast_rx = broadcaster.subscribe();
            (broadcaster, broadcast_rx)
        };

    let last_sequence_id = state
        .runtime
        .db()
        .get_last_sequence_id(&conversation_id)
        .await
        .unwrap_or(0);

    let (pending_anchor_sequence_id, pending_truncated, highest_pending_seq, pending_events) =
        broadcast_tx.snapshot_pending();

    let stable =
        stable_transcript_read(state.runtime.db(), &conversation_id, |db, id, _attempt| {
            Box::pin(async move {
                let generation = db
                    .get_conversation(id)
                    .await
                    .map_err(|error| AppError::Internal(error.to_string()))?
                    .transcript_generation;
                let messages = db
                    .get_messages(id)
                    .await
                    .map_err(|error| AppError::Internal(error.to_string()))?;
                #[cfg(test)]
                shared_stream_snapshot_tests::change_snapshot(db, id).await?;
                let opening = db
                    .read_continuation_opening_at_snapshot(
                        id,
                        generation,
                        messages.iter().map(|message| message.sequence_id).max(),
                    )
                    .await
                    .map_err(|error| match error {
                        crate::db::DbError::TranscriptSnapshotChanged => {
                            AppError::TranscriptSnapshotChanged
                        }
                        error => AppError::Internal(error.to_string()),
                    })?;
                let coverage = latest_stream_transcript_coverage(
                    &messages,
                    get_server_message_tail(db, id).await?,
                    false,
                );
                Ok((messages, coverage, opening))
            })
        })
        .await?;
    let conversation = stable.conversation;
    let (messages, transcript_coverage, opening) = stable.value;
    let highest_message_seq = messages.iter().map(|m| m.sequence_id).max().unwrap_or(0);
    let init_seq = std::cmp::max(
        std::cmp::max(last_sequence_id, highest_pending_seq),
        highest_message_seq,
    );
    broadcast_tx.observe_seq(init_seq);

    let context_window_size = messages
        .iter()
        .filter_map(|m| m.usage_data.as_ref())
        .next_back()
        .map_or(0, crate::db::UsageData::context_window_used);

    let project_name = if let Some(ref project_id) = conversation.project_id {
        state.db.get_project(project_id).await.ok().and_then(|p| {
            std::path::Path::new(&p.canonical_path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
    } else {
        None
    };

    let transcript = match transcript_coverage {
        crate::runtime::TranscriptCoverage::Complete => {
            crate::runtime::InitTranscript::Complete(messages)
        }
        crate::runtime::TranscriptCoverage::Tail => crate::runtime::InitTranscript::Tail(messages),
        crate::runtime::TranscriptCoverage::Preserve => crate::runtime::InitTranscript::Preserve,
    };
    let init_event = SseEvent::Init {
        opening: Some(opening.into()),
        sequence_id: init_seq,
        conversation: Box::new(enrich_conversation_with_seed(&state, &conversation, false).await?),
        runtime_stop: None,
        transcript_generation: conversation.transcript_generation,
        transcript,
        // Pending steering input is not part of the published transcript.
        steering_messages: Vec::new(),
        agent_working: conversation.is_agent_working(),
        presentation_mode: conv_presentation_mode(&conversation).to_string(),
        last_sequence_id: init_seq,
        stream_incarnation: broadcast_tx.stream_incarnation().to_string(),
        context_window_size,
        project_name,
        pending_anchor_sequence_id,
        pending_events,
        pending_truncated,
        sub_agent_activity: state
            .runtime
            .sub_agent_activity_snapshot(&conversation_id)
            .await,
    };

    Ok(sse_stream(
        state.runtime.db().clone(),
        conversation_id,
        init_event,
        broadcast_rx,
        None,
        crate::api::sse::SseStreamAudience::SharedTranscript,
    ))
}

#[cfg(test)]
mod shared_stream_snapshot_tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum SnapshotChange {
        Append,
        Mutate,
    }

    thread_local! {
        static CHANGE: std::cell::RefCell<Option<(String, SnapshotChange, usize)>> = const {
            std::cell::RefCell::new(None)
        };
    }

    pub(super) async fn change_snapshot(
        db: &crate::db::Database,
        id: &str,
    ) -> Result<(), AppError> {
        let change = CHANGE.with(|hook| {
            let mut hook = hook.borrow_mut();
            let (target, change, remaining) = hook.as_mut()?;
            if target != id {
                return None;
            }
            let change = *change;
            *remaining -= 1;
            if *remaining == 0 {
                *hook = None;
            }
            Some(change)
        });
        match change {
            Some(SnapshotChange::Append) => {
                db.add_message(
                    "shared-appended",
                    id,
                    &crate::db::MessageContent::user("appended"),
                    None,
                    None,
                )
                .await
                .map_err(|error| AppError::Internal(error.to_string()))?;
            }
            Some(SnapshotChange::Mutate) => {
                db.update_message_display_data(
                    "shared-initial",
                    &serde_json::json!({"race": true}),
                )
                .await
                .map_err(|error| AppError::Internal(error.to_string()))?;
            }
            None => {}
        }
        Ok(())
    }

    async fn shared_init(state: AppState, token: String) -> serde_json::Value {
        use futures::StreamExt as _;
        let response = shared_sse_stream(State(state), Path(token))
            .await
            .expect("shared stable init")
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let chunk = body.next().await.expect("init chunk").expect("init bytes");
        let chunk = std::str::from_utf8(&chunk).unwrap();
        assert!(chunk.lines().any(|line| line == "event: init"));
        let data = chunk
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap();
        serde_json::from_str(data).unwrap()
    }

    async fn assert_shared_snapshot_race(change: SnapshotChange) {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let id = "shared-snapshot-race";
        state
            .db
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .add_message(
                "shared-initial",
                id,
                &crate::db::MessageContent::user("initial"),
                None,
                None,
            )
            .await
            .unwrap();
        let token = state.db.create_share_token(id).await.unwrap();
        let before = state
            .db
            .get_conversation(id)
            .await
            .unwrap()
            .transcript_generation;
        CHANGE.with(|hook| *hook.borrow_mut() = Some((id.into(), change, 1)));
        let init = shared_init(state.clone(), token).await;
        assert!(CHANGE.with(|hook| hook.borrow().is_none()));
        assert_eq!(init["messages"][0]["message_id"], "shared-initial");
        assert_eq!(init["opening"], serde_json::json!({"status": "none"}));
        assert_eq!(init["transcript_coverage"], "complete");
        let persisted = state.db.get_messages(id).await.unwrap();
        assert_eq!(init["messages"].as_array().unwrap().len(), persisted.len());
        let tail = persisted
            .iter()
            .map(|message| message.sequence_id)
            .max()
            .unwrap();
        assert_eq!(init["sequence_id"], tail);
        assert_eq!(init["last_sequence_id"], tail);
        let generation = state
            .db
            .get_conversation(id)
            .await
            .unwrap()
            .transcript_generation;
        assert_eq!(init["transcript_generation"], generation);
        assert_eq!(init["conversation"]["transcript_generation"], generation);
        match change {
            SnapshotChange::Append => {
                assert_eq!(init["messages"][1]["message_id"], "shared-appended");
                assert_eq!(generation, before);
            }
            SnapshotChange::Mutate => {
                assert_eq!(init["messages"][0]["display_data"]["race"], true);
                assert_eq!(generation, before + 1);
            }
        }
        assert!(state.runtime.try_get_handle(id).await.is_none());
    }

    #[tokio::test]
    async fn shared_stream_retries_append_between_messages_and_opening() {
        assert_shared_snapshot_race(SnapshotChange::Append).await;
    }

    #[tokio::test]
    async fn shared_stream_retries_mutation_between_messages_and_opening() {
        assert_shared_snapshot_race(SnapshotChange::Mutate).await;
    }

    #[tokio::test]
    async fn opening_snapshot_retry_is_bounded() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let id = "shared-snapshot-exhausted";
        state
            .db
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .add_message(
                "shared-initial",
                id,
                &crate::db::MessageContent::user("initial"),
                None,
                None,
            )
            .await
            .unwrap();
        let token = state.db.create_share_token(id).await.unwrap();
        let before = state
            .db
            .get_conversation(id)
            .await
            .unwrap()
            .transcript_generation;
        CHANGE.with(|hook| {
            *hook.borrow_mut() = Some((
                id.into(),
                SnapshotChange::Mutate,
                STABLE_TRANSCRIPT_READ_MAX_ATTEMPTS,
            ));
        });
        let result = shared_sse_stream(State(state.clone()), Path(token)).await;
        assert!(matches!(result, Err(AppError::Internal(_))));
        assert!(CHANGE.with(|hook| hook.borrow().is_none()));
        let after = state
            .db
            .get_conversation(id)
            .await
            .unwrap()
            .transcript_generation;
        assert_eq!(
            after - before,
            i64::try_from(STABLE_TRANSCRIPT_READ_MAX_ATTEMPTS).unwrap()
        );
        assert!(state.runtime.try_get_handle(id).await.is_none());
    }
}

// ============================================================
// Error Handling
// ============================================================

#[derive(Debug)]
pub(crate) enum AppError {
    BadRequest(String),
    TypedBadRequest {
        message: String,
        error_type: String,
    },
    NotFound(String),
    /// 403 — the action is restricted to a caller on the server host.
    Forbidden(String),
    Internal(String),
    /// 503 — the database could not answer now; a retry may succeed.
    Unavailable(String),
    TranscriptSnapshotChanged,
    TypedInternal {
        message: String,
        error_type: String,
    },
    /// 409 — conflict (dirty worktree, merge conflicts, etc.). Boxed because
    /// `ConflictErrorResponse` is the largest variant and grew with
    /// `continuation_id` (REQ-BED-031) — boxing keeps `AppError` compact so
    /// `Result<_, AppError>` isn't needlessly heavy in every handler.
    Conflict(Box<ConflictErrorResponse>),
    /// 422 — expansion reference validation failure (REQ-IR-007)
    UnprocessableEntity(ExpansionErrorResponse),
}

impl std::fmt::Display for AppError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message: &str = match self {
            Self::BadRequest(message)
            | Self::NotFound(message)
            | Self::Forbidden(message)
            | Self::Internal(message)
            | Self::Unavailable(message)
            | Self::TypedBadRequest { message, .. }
            | Self::TypedInternal { message, .. } => message,
            Self::TranscriptSnapshotChanged => "transcript changed during opening observation read",
            Self::Conflict(detail) => &detail.error,
            Self::UnprocessableEntity(detail) => &detail.error,
        };
        formatter.write_str(message)
    }
}

/// The default answer to a failed database call. Clients act on a 404 as proof
/// that the conversation is gone, so only a missing row may become one.
impl From<DbError> for AppError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::ConversationNotFound(_) => Self::NotFound(error.to_string()),
            DbError::CreationCustodyContended => Self::Unavailable(error.to_string()),
            DbError::Sqlx(ref cause) if database_unavailable(cause) => {
                Self::Unavailable(error.to_string())
            }
            error => Self::Internal(error.to_string()),
        }
    }
}

fn database_unavailable(error: &sqlx::Error) -> bool {
    const SQLITE_BUSY: u32 = 5;
    const SQLITE_LOCKED: u32 = 6;
    match error {
        sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => true,
        sqlx::Error::Database(error) => error
            .code()
            .and_then(|code| code.parse::<u32>().ok())
            .is_some_and(|code| matches!(code & 0xff, SQLITE_BUSY | SQLITE_LOCKED)),
        _ => false,
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            AppError::BadRequest(ref msg) => {
                tracing::debug!(error = %msg, "400 Bad Request");
                (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse::new(msg.clone())),
                )
                    .into_response()
            }
            AppError::TypedBadRequest {
                message,
                error_type,
            } => {
                tracing::debug!(error = %message, error_type = %error_type, "400 Bad Request");
                (
                    StatusCode::BAD_REQUEST,
                    Json(ErrorResponse::typed(message, error_type)),
                )
                    .into_response()
            }
            AppError::NotFound(ref msg) => {
                tracing::debug!(error = %msg, "404 Not Found");
                (StatusCode::NOT_FOUND, Json(ErrorResponse::new(msg.clone()))).into_response()
            }
            AppError::Forbidden(ref msg) => {
                tracing::debug!(error = %msg, "403 Forbidden");
                (StatusCode::FORBIDDEN, Json(ErrorResponse::new(msg.clone()))).into_response()
            }
            AppError::TranscriptSnapshotChanged => {
                AppError::Internal("transcript changed during opening observation read".into())
                    .into_response()
            }
            AppError::Internal(ref msg) => {
                tracing::error!(error = %msg, "500 Internal Server Error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse::new(msg.clone())),
                )
                    .into_response()
            }
            AppError::Unavailable(message) => {
                tracing::error!(error = %message, "503 Service Unavailable");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(ErrorResponse::typed(message, "database_unavailable")),
                )
                    .into_response()
            }
            AppError::TypedInternal {
                message,
                error_type,
            } => {
                tracing::error!(error = %message, error_type = %error_type, "500 Internal Server Error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse::typed(message, error_type)),
                )
                    .into_response()
            }
            AppError::Conflict(detail) => {
                tracing::warn!(error_type = %detail.error_type, error = %detail.error, "409 Conflict");
                (StatusCode::CONFLICT, Json(*detail)).into_response()
            }
            AppError::UnprocessableEntity(ref detail) => {
                tracing::warn!(error = %detail.error, "422 Unprocessable Entity");
                (StatusCode::UNPROCESSABLE_ENTITY, Json(detail.clone())).into_response()
            }
        }
    }
}

// ============================================================
// Conversation cwd validation tests
// ============================================================
#[cfg(test)]
mod conversation_cwd_validation_tests {
    use super::*;
    use crate::api::types::CreateConversationRequest;

    fn create_request(cwd: String) -> CreateConversationRequest {
        CreateConversationRequest {
            conversation_id: None,
            cwd,
            model: "claude-sonnet-5-5".to_string(),
            effort: None,
            text: "hello".to_string(),
            message_id: uuid::Uuid::new_v4().to_string(),
            images: Vec::new(),
            files: Vec::new(),
            mode: Some("direct".to_string()),
            base_branch: None,
            seed_parent_id: None,
            checkout_ref: None,
            seed_label: None,
            access_plan: None,
        }
    }

    #[tokio::test]
    async fn create_conversation_accepts_root_cwd_for_async_validation() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let Json(response) =
            create_conversation_with_id(state, create_request("/".to_string()), Vec::new())
                .await
                .expect("root cwd is persisted before worker validation");
        assert_eq!(response.conversation["cwd"].as_str(), Some("/"));
        assert_eq!(
            response.conversation["state"]["type"].as_str(),
            Some("provisioning")
        );
    }

    #[tokio::test]
    async fn create_conversation_is_rejected_after_fatal_closure() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        state
            .runtime
            .signal_fatal_local_authority("test_conversation_creation");

        let result =
            create_conversation_with_id(state.clone(), create_request("/".to_string()), Vec::new())
                .await;

        assert!(matches!(
            result,
            Err(AppError::Internal(message))
                if message.contains("fatal local authority loss")
        ));
        assert!(state.db.list_conversations().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn continuation_attachments_allow_predecessor_and_reject_foreign_paths() {
        use crate::api::types::FileAttachment;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("attachments");
        let predecessor = root.join("predecessor");
        let unrelated = root.join("unrelated");
        tokio::fs::create_dir_all(&predecessor).await.unwrap();
        tokio::fs::create_dir_all(&unrelated).await.unwrap();
        let old_path = predecessor.join("notes.txt");
        let foreign_path = unrelated.join("foreign.txt");
        tokio::fs::write(&old_path, b"hello").await.unwrap();
        tokio::fs::write(&foreign_path, b"hello").await.unwrap();
        let file = FileAttachment {
            original_name: "notes.txt".to_string(),
            stored_path: old_path.display().to_string(),
            media_type: "text/plain".to_string(),
            size_bytes: 5,
        };
        let members = vec!["predecessor".to_string(), "successor".to_string()];
        let accepted =
            validate_submitted_attachments_at_roots(&root, &members, std::slice::from_ref(&file))
                .await
                .unwrap();
        assert_eq!(accepted[0].stored_path, old_path.display().to_string());
        let foreign = FileAttachment {
            stored_path: foreign_path.display().to_string(),
            ..file
        };
        assert!(matches!(
            validate_submitted_attachments_at_roots(&root, &members, &[foreign]).await,
            Err(AppError::BadRequest(message)) if message.contains("does not belong")
        ));
        #[cfg(unix)]
        {
            let escape = predecessor.join("escape.txt");
            std::os::unix::fs::symlink(&foreign_path, &escape).unwrap();
            let escaped = FileAttachment {
                original_name: "escape.txt".to_string(),
                stored_path: escape.display().to_string(),
                media_type: "text/plain".to_string(),
                size_bytes: 5,
            };
            assert!(matches!(
                validate_submitted_attachments_at_roots(&root, &members, &[escaped]).await,
                Err(AppError::BadRequest(message)) if message.contains("does not belong")
            ));
        }
    }

    #[tokio::test]
    async fn continuation_attachment_authorization_uses_persisted_chain_prefix() {
        use crate::api::types::FileAttachment;
        async fn make_attachment(root: &std::path::Path, id: &str) -> FileAttachment {
            let directory = root.join(id);
            tokio::fs::create_dir_all(&directory).await.unwrap();
            let path = directory.join("file.txt");
            tokio::fs::write(&path, b"hello").await.unwrap();
            FileAttachment {
                original_name: "file.txt".to_string(),
                stored_path: path.display().to_string(),
                media_type: "text/plain".to_string(),
                size_bytes: 5,
            }
        }
        let db = crate::db::Database::open_in_memory().await.unwrap();
        for id in ["root", "unrelated"] {
            db.create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
        }
        db.update_conversation_state(
            "root",
            &crate::state_machine::ConvState::ContextExhausted {
                summary: "continue".to_string(),
            },
        )
        .await
        .unwrap();
        let middle_id = match db.continue_conversation("root").await.unwrap() {
            crate::db::ContinueOutcome::Created(conversation) => conversation.id,
            other => panic!("expected persisted root continuation, got {other:?}"),
        };
        db.update_conversation_state(
            &middle_id,
            &crate::state_machine::ConvState::ContextExhausted {
                summary: "continue".to_string(),
            },
        )
        .await
        .unwrap();
        let latest_id = match db.continue_conversation(&middle_id).await.unwrap() {
            crate::db::ContinueOutcome::Created(conversation) => conversation.id,
            other => panic!("expected persisted middle continuation, got {other:?}"),
        };

        let root = tempfile::tempdir().unwrap();
        let root_file = make_attachment(root.path(), "root").await;
        let latest_file = make_attachment(root.path(), &latest_id).await;
        let unrelated_file = make_attachment(root.path(), "unrelated").await;

        validate_continuation_attachments_at_root(
            &db,
            root.path(),
            &latest_id,
            std::slice::from_ref(&root_file),
        )
        .await
        .expect("latest continuation accepts root attachment");
        assert!(matches!(
            validate_continuation_attachments_at_root(
                &db,
                root.path(),
                &middle_id,
                std::slice::from_ref(&latest_file),
            )
            .await,
            Err(AppError::BadRequest(message)) if message.contains("does not belong")
        ));
        assert!(matches!(
            validate_continuation_attachments_at_root(
                &db,
                root.path(),
                &latest_id,
                &[unrelated_file],
            )
            .await,
            Err(AppError::BadRequest(message)) if message.contains("does not belong")
        ));
    }

    #[tokio::test]
    async fn submitted_attachment_must_belong_to_creation_conversation() {
        let root = tempfile::tempdir().expect("attachment root");
        let other_dir = root.path().join("other-conversation");
        tokio::fs::create_dir_all(&other_dir)
            .await
            .expect("other dir");
        let stored_path = other_dir.join("file.txt");
        tokio::fs::write(&stored_path, b"hello")
            .await
            .expect("file");
        let file = crate::api::types::FileAttachment {
            original_name: "file.txt".to_string(),
            stored_path: stored_path.to_string_lossy().to_string(),
            media_type: "text/plain".to_string(),
            size_bytes: 5,
        };
        tokio::fs::create_dir_all(root.path().join("new-conversation"))
            .await
            .expect("expected dir");

        let error =
            validate_submitted_attachments_at_root(root.path(), "new-conversation", &[file])
                .await
                .expect_err("cross-conversation attachment must be rejected");
        assert!(
            matches!(error, AppError::BadRequest(message) if message.contains("does not belong"))
        );
    }

    #[tokio::test]
    async fn create_conversation_preserves_explicit_model_in_durable_intent() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let conversation_id = uuid::Uuid::new_v4().to_string();
        let mut request = create_request("/".to_string());
        request.conversation_id = Some(conversation_id.clone());
        request.mode = Some("direct".to_string());

        let _response = create_conversation_with_id(state.clone(), request, Vec::new())
            .await
            .expect("creation shell accepted");
        let job = state
            .runtime
            .db()
            .get_conversation_creation_job_for_conversation(&conversation_id)
            .await
            .expect("job lookup")
            .expect("creation job");

        assert_eq!(job.intent.model.as_deref(), Some("claude-sonnet-5-5"));
    }

    #[tokio::test]
    async fn create_conversation_preserves_raw_cwd_for_async_validation() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let Json(response) =
            create_conversation_with_id(state, create_request("/..".to_string()), Vec::new())
                .await
                .expect("raw cwd accepted");
        assert_eq!(response.conversation["cwd"].as_str(), Some("/.."));
    }

    #[tokio::test]
    async fn create_conversation_accepts_deep_cwd() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let deep = tmp.path().join("project/src");
        std::fs::create_dir_all(&deep).expect("deep dir");
        let state = hard_delete_cascade_tests::make_test_state().await;

        let Json(response) = create_conversation_with_id(
            state,
            create_request(deep.to_string_lossy().to_string()),
            Vec::new(),
        )
        .await
        .expect("deep cwd accepted");

        assert_eq!(
            response.conversation["cwd"].as_str(),
            Some(deep.to_str().unwrap())
        );
        assert_eq!(
            response.conversation["state"]["type"].as_str(),
            Some("provisioning")
        );
    }

    fn init_git_repo(path: &std::path::Path) {
        crate::git_ops::run_git(path, &["init", "--initial-branch=main"]).expect("git init");
        crate::git_ops::run_git(path, &["commit", "--allow-empty", "-m", "init"])
            .expect("git commit");
    }

    #[tokio::test]
    async fn new_creation_refuses_every_mode_but_direct() {
        for mode in ["managed", "branch", "auto", "approved_task", "other"] {
            let tmp = tempfile::tempdir().expect("tempdir");
            init_git_repo(tmp.path());
            let state = hard_delete_cascade_tests::make_test_state().await;
            let mut req = create_request(tmp.path().to_string_lossy().to_string());
            let id = uuid::Uuid::new_v4().to_string();
            req.conversation_id = Some(id.clone());
            req.mode = Some(mode.to_string());

            let error = create_conversation_with_id(state.clone(), req, Vec::new())
                .await
                .expect_err("removed mode");
            assert!(
                matches!(&error, AppError::BadRequest(message) if message.contains("was removed")),
                "{mode}: {error:?}"
            );
            assert!(state.db.get_conversation(&id).await.is_err(), "{mode}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stored_managed_job_fails_cleans_its_worktree_and_can_be_discarded() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().canonicalize().expect("repo");
        init_git_repo(&repo);
        let state = hard_delete_cascade_tests::make_test_state().await;
        let id = uuid::Uuid::new_v4().to_string();
        let mut req = create_request(repo.to_string_lossy().to_string());
        req.conversation_id = Some(id.clone());
        let _ = create_conversation_with_id(state.clone(), req, Vec::new())
            .await
            .expect("accept");
        sqlx::query(
            "UPDATE conversation_creation_jobs
             SET intent_json = json_set(intent_json, '$.mode', 'managed', '$.base_branch', 'main')
             WHERE conversation_id = ?1",
        )
        .bind(&id)
        .execute(state.db.pool())
        .await
        .expect("store an old-mode job");

        // The worker that materialized the worktree stopped; its lease expired.
        let then = phoenix_time::utc_now() - chrono::Duration::minutes(5);
        let crate::db::CreationClaimOutcome::Claimed(job) = state
            .db
            .claim_next_conversation_creation_job(
                &phoenix_core::domain::creation_protocol::CreationWorkerId("old".into()),
                &phoenix_core::domain::creation_protocol::CreationClaimToken("old".into()),
                then,
                chrono::Duration::seconds(30),
            )
            .await
            .expect("claim")
        else {
            panic!("job must be claimable")
        };
        let phoenix_core::domain::creation_protocol::CreationStatus::Claimed(claim) =
            job.protocol.status.clone()
        else {
            panic!("job must be claimed")
        };
        let worktree = repo.join(".phoenix/worktrees").join(&id);
        let branch = format!("task-pending-{}", id.chars().take(8).collect::<String>());
        let path = worktree.to_str().unwrap().to_string();
        let reserved = state
            .db
            .reserve_conversation_creation_resource(
                "old:worktree",
                &job.id,
                &claim,
                repo.to_str().unwrap(),
                &path,
                then,
            )
            .await
            .expect("reserve");
        assert!(!matches!(
            reserved,
            crate::db::CreationCasOutcome::ClaimLost
        ));
        std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
        crate::git_ops::run_git(&repo, &["worktree", "add", "-b", &branch, &path, "main"])
            .expect("worktree");
        let present = state
            .db
            .mark_creation_resource_present(&job.id, &claim, &path, then)
            .await
            .expect("present");
        assert!(!matches!(present, crate::db::CreationCasOutcome::ClaimLost));

        for _ in 0..2 {
            crate::runtime::creation_worker::drain_pending_jobs(&state.runtime)
                .await
                .expect("drain");
        }

        let conversation = state.db.get_conversation(&id).await.expect("shell");
        assert!(
            matches!(
                &conversation.state,
                ConvState::CreationFailed { error, .. } if error.contains("was removed")
            ),
            "{:?}",
            conversation.state
        );
        assert!(!worktree.exists());
        let refs = crate::git_ops::run_git(&repo, &["for-each-ref", "refs/heads"]).unwrap();
        assert!(!refs.contains(&branch), "{refs}");
        assert!(refs.contains("refs/heads/main"), "{refs}");
        let listed = crate::git_ops::run_git(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(!listed.contains(&id), "{listed}");

        let _ = discard_unfinished_creation(State(state.clone()), Path(id.clone()))
            .await
            .expect("discard");
        assert!(
            state
                .db
                .get_conversation(&id)
                .await
                .expect("shell")
                .archived
        );
    }

    #[tokio::test]
    async fn retry_existing_creation_shell_bypasses_git_preflight() {
        let tmp = tempfile::tempdir().expect("tempdir");
        init_git_repo(tmp.path());
        let state = hard_delete_cascade_tests::make_test_state().await;
        let conv_id = uuid::Uuid::new_v4().to_string();
        state
            .db
            .create_conversation(
                &conv_id,
                "conv-existing-shell",
                tmp.path().to_str().unwrap(),
                true,
                None,
                None,
            )
            .await
            .expect("existing shell");
        state
            .db
            .insert_conversation_creation_job(&crate::db::InsertConversationCreationJob {
                id: uuid::Uuid::new_v4().to_string(),
                conversation_id: conv_id.clone(),
                message_id: Some("msg-existing-shell".to_string()),
                intent: crate::db::ConversationCreationIntent {
                    access_plan: None,
                    cwd: tmp.path().to_string_lossy().to_string(),
                    model: None,
                    effort: None,
                    text: "retry".to_string(),
                    expansion_preflighted: false,
                    llm_text: None,
                    skill_invocation: None,
                    message_id: "msg-existing-shell".to_string(),
                    images: vec![],
                    files: vec![],
                    mode: Some("branch".to_string()),
                    base_branch: Some("does-not-exist".to_string()),
                    checkout_ref: None,
                    seed_parent_id: None,
                    seed_label: None,
                    approved_task: None,
                },
            })
            .await
            .expect("creation job");
        let mut req = create_request(tmp.path().to_string_lossy().to_string());
        req.conversation_id = Some(conv_id.clone());
        req.message_id = "msg-existing-shell".to_string();
        req.mode = Some("branch".to_string());
        req.base_branch = Some("does-not-exist".to_string());

        let Json(response) = create_conversation_with_id(state, req, Vec::new())
            .await
            .expect("idempotent retry returns existing shell before git checks");

        assert_eq!(response.conversation["id"].as_str(), Some(conv_id.as_str()));
    }

    #[tokio::test]
    async fn completed_creation_job_different_message_id_conflicts() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let conv_id = uuid::Uuid::new_v4().to_string();
        state
            .db
            .create_conversation(&conv_id, "completed-shell", "/tmp", true, None, None)
            .await
            .expect("existing conversation");
        state
            .db
            .insert_conversation_creation_job(&crate::db::InsertConversationCreationJob {
                id: "job-completed-shell".to_string(),
                conversation_id: conv_id.clone(),
                message_id: Some("msg-original".to_string()),
                intent: crate::db::ConversationCreationIntent {
                    access_plan: None,
                    cwd: "/tmp".to_string(),
                    model: None,
                    effort: None,
                    text: "original".to_string(),
                    expansion_preflighted: false,
                    llm_text: None,
                    skill_invocation: None,
                    message_id: "msg-original".to_string(),
                    images: vec![],
                    files: vec![],
                    mode: None,
                    base_branch: None,
                    checkout_ref: None,
                    seed_parent_id: None,
                    seed_label: None,
                    approved_task: None,
                },
            })
            .await
            .expect("insert job");
        let claimed = state
            .db
            .claim_next_conversation_creation_job(
                &phoenix_core::domain::creation_protocol::CreationWorkerId("test-worker".into()),
                &phoenix_core::domain::creation_protocol::CreationClaimToken("test-token".into()),
                phoenix_time::utc_now(),
                chrono::Duration::minutes(1),
            )
            .await
            .expect("claim job");
        let crate::db::CreationClaimOutcome::Claimed(job) = claimed else {
            panic!("expected claimed job");
        };
        let phoenix_core::domain::creation_protocol::CreationStatus::Claimed(claim) =
            job.protocol.status
        else {
            panic!("expected claim authority");
        };
        state
            .db
            .complete_conversation_creation_job(
                "job-completed-shell",
                &claim,
                phoenix_time::utc_now(),
            )
            .await
            .expect("complete job");
        let mut req = create_request("/tmp".to_string());
        req.conversation_id = Some(conv_id);
        req.message_id = "msg-different".to_string();

        let err = create_conversation_with_id(state, req, Vec::new())
            .await
            .expect_err("completed creation id reuse with a new message must conflict");

        match err {
            AppError::Conflict(detail) => assert_eq!(detail.error_type, "conversation_id_exists"),
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn existing_non_creation_conversation_id_conflict_is_typed() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let conv_id = uuid::Uuid::new_v4().to_string();
        state
            .db
            .create_conversation(&conv_id, "existing", "/tmp", true, None, None)
            .await
            .expect("existing conversation");
        let mut req = create_request("/tmp".to_string());
        req.conversation_id = Some(conv_id);

        let err = create_conversation_with_id(state, req, Vec::new())
            .await
            .expect_err("non-creation id reuse must conflict");

        match err {
            AppError::Conflict(detail) => {
                assert_eq!(detail.error_type, "conversation_id_exists");
                assert!(
                    detail.error.contains("existing conversation"),
                    "got: {}",
                    detail.error
                );
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn creation_intent_preserves_raw_cwd() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let raw_cwd = project.join("..").join("project");
        let state = hard_delete_cascade_tests::make_test_state().await;
        let mut req = create_request(raw_cwd.to_string_lossy().to_string());
        req.conversation_id = Some(uuid::Uuid::new_v4().to_string());
        let conv_id = req.conversation_id.clone().expect("id");

        let _ = create_conversation_with_id(state.clone(), req, Vec::new())
            .await
            .expect("create shell");

        let job = state
            .db
            .get_conversation_creation_job_for_conversation(&conv_id)
            .await
            .expect("load job")
            .expect("job exists");
        assert_eq!(job.intent.cwd, raw_cwd.to_string_lossy());
    }

    #[tokio::test]
    async fn validate_cwd_rejects_filesystem_root() {
        let state = hard_delete_cascade_tests::make_test_state().await;
        let Json(response) = validate_cwd(
            State(state),
            Query(PathQuery {
                path: "/".to_string(),
                cwd: None,
            }),
        )
        .await;

        assert!(!response.valid);
        assert!(!response.is_git);
        assert!(
            response
                .error
                .as_deref()
                .is_some_and(|e| e.contains("filesystem root")),
            "got: {:?}",
            response.error
        );
    }

    #[test]
    fn creation_recovery_shell_stream_does_not_start_runtime() {
        assert!(!stream_state_starts_runtime(&ConvState::CreationFailed {
            job_id: "job".to_string(),
            error: "failed".to_string(),
            error_kind: crate::db::ErrorKind::ServerError,
        }));
        assert!(!stream_state_starts_runtime(
            &ConvState::CreationCancelled {
                job_id: "job".to_string(),
            }
        ));
        assert!(!stream_state_starts_runtime(&ConvState::Completed {
            result: "done".to_string(),
        }));
        assert!(!stream_state_starts_runtime(&ConvState::Failed {
            error: "boom".to_string(),
            error_kind: crate::db::ErrorKind::SubAgentError,
        }));
        assert!(!stream_state_starts_runtime(&ConvState::Terminal));
        assert!(stream_state_starts_runtime(&ConvState::Idle));
    }

    #[tokio::test]
    async fn stream_conversation_serves_transcript_when_cwd_is_stale() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let stale_cwd = tmp.path().to_string_lossy().to_string();
        let state = hard_delete_cascade_tests::make_test_state().await;
        state
            .db
            .create_conversation("stale-cwd", "stale-cwd", &stale_cwd, true, None, None)
            .await
            .expect("create");
        drop(tmp);

        let response = stream_conversation(
            State(state),
            Path("stale-cwd".to_string()),
            Query(StreamConversationQuery::default()),
        )
        .await
        .expect("stale cwd should still stream transcript")
        .into_response();

        assert_eq!(response.status(), StatusCode::OK);
    }

    /// The SSE frames of a response, as (event, data) pairs, until `count`.
    pub(super) async fn sse_frames(
        response: Response,
        count: usize,
    ) -> Vec<(String, serde_json::Value)> {
        use futures::StreamExt as _;
        let mut body = response.into_body().into_data_stream();
        let mut text = String::new();
        let mut frames = Vec::new();
        while frames.len() < count {
            let chunk = body.next().await.expect("frame").expect("bytes");
            text.push_str(std::str::from_utf8(&chunk).unwrap());
            while let Some(end) = text.find("\n\n") {
                let frame: String = text.drain(..end + 2).collect();
                let event = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("event: "))
                    .expect("event line");
                let data = frame
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .expect("data line");
                frames.push((event.to_string(), serde_json::from_str(data).unwrap()));
            }
        }
        frames
    }

    async fn move_to_history(state: &AppState, conversation_id: &str) {
        sqlx::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history'
             WHERE id = (SELECT product_conversation_id FROM conversations WHERE id = ?1)",
        )
        .bind(conversation_id)
        .execute(state.db.pool())
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn list_stream_snapshot_matches_list_read_for_each_lifecycle() {
        use tower::ServiceExt as _;
        let state = hard_delete_cascade_tests::make_test_state().await;
        for id in ["parity-open", "parity-closed"] {
            state
                .db
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
        }
        move_to_history(&state, "parity-closed").await;
        state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let get = |uri: String| {
            create_router(state.clone()).oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
        };
        for query in ["", "?lifecycle=all", "?lifecycle=open"] {
            let list = get(format!("/api/product-conversations{query}"))
                .await
                .unwrap();
            assert_eq!(list.status(), StatusCode::OK, "{query}");
            let list: serde_json::Value = serde_json::from_slice(
                &axum::body::to_bytes(list.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            )
            .unwrap();
            let stream = get(format!("/api/product-conversations/events{query}"))
                .await
                .unwrap();
            assert_eq!(stream.status(), StatusCode::OK, "{query}");
            let frames = sse_frames(stream, 1).await;
            assert_eq!(frames[0].0, "product_conversations_snapshot", "{query}");
            assert!(frames[0].1["sequence_id"].is_i64(), "{query}");
            assert_eq!(frames[0].1["list"], list, "{query}");
        }
        let bad = get("/api/product-conversations/events?lifecycle=history".to_string())
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    }
}

// ============================================================
// Hard-delete cascade tests (REQ-BED-032)
// ============================================================
#[cfg(test)]
pub(crate) mod hard_delete_cascade_tests {
    use super::*;
    use crate::chain_qa::ChainQa;
    use crate::db::{Database, MessageContent};
    use crate::platform::PlatformCapability;
    use crate::runtime::RuntimeManager;
    use crate::state_machine::ConvState;
    use crate::tools::mcp::McpClientManager;
    use phoenix_llm::ModelRegistry;
    use std::sync::Arc;

    struct TestLlm;

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for TestLlm {
        async fn complete(
            &self,
            _request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            Ok(phoenix_llm::LlmResponse {
                provider_replay: None,
                content: vec![],
                end_turn: true,
                usage: phoenix_llm::Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            })
        }

        #[allow(clippy::unnecessary_literal_bound)]
        fn model_id(&self) -> &str {
            "claude-sonnet-5-5"
        }
    }

    #[test]
    fn automatic_retry_resumes_from_highest_durable_turn_phase() {
        use crate::send_chat_service::AutomaticRetryTurnState;
        use phoenix_core::domain::product_conversation::AutomaticContinuationPhase;

        assert_eq!(
            automatic_retry_phase_for_turn_state(
                AutomaticRetryTurnState::AlreadyAccepted,
                AutomaticContinuationPhase::SuccessorReserved,
            ),
            Some(AutomaticContinuationPhase::DispatchAccepted)
        );
        assert_eq!(
            automatic_retry_phase_for_turn_state(
                AutomaticRetryTurnState::NoAcceptedTurn,
                AutomaticContinuationPhase::SuccessorReserved,
            ),
            Some(AutomaticContinuationPhase::SuccessorReserved)
        );
        assert_eq!(
            automatic_retry_phase_for_turn_state(
                AutomaticRetryTurnState::RearmedWithAdmission,
                AutomaticContinuationPhase::SuccessorReserved,
            ),
            None
        );
    }

    #[test]
    fn continuation_dispatch_preserves_persisted_opening_authority() {
        use phoenix_core::domain::product_conversation::ContinuationOpeningAuthority;

        assert_eq!(
            continuation_expansion_policy(ContinuationOpeningAuthority::UserAuthorizedInstruction),
            crate::send_chat_service::MessageExpansionPolicy::LiteralText
        );
        assert_eq!(
            continuation_expansion_policy(
                ContinuationOpeningAuthority::GeneratedPredecessorContext
            ),
            crate::send_chat_service::MessageExpansionPolicy::GeneratedPredecessorContext
        );
    }

    /// Construct a minimal `AppState` backed by an in-memory database.
    /// The state machine handler is started so `runtime.try_get_handle`
    /// works when the test wants to verify SSE events; conversations
    /// are otherwise inert (no LLM calls fire).
    pub(crate) async fn make_test_state() -> AppState {
        make_test_state_with_llm(Arc::new(TestLlm)).await
    }

    pub(crate) async fn make_test_state_with_llm(
        llm: Arc<dyn phoenix_llm::LlmService>,
    ) -> AppState {
        let db = Database::open_in_memory().await.expect("open db");
        make_test_state_with_db_and_llm(db, llm)
    }

    pub(crate) fn make_test_state_with_db(db: Database) -> AppState {
        make_test_state_with_db_and_llm(db, Arc::new(TestLlm))
    }

    /// [`make_test_state`] with an owner password configured, so federation
    /// surfaces are enabled.
    pub(crate) async fn make_federated_test_state() -> AppState {
        let mut state = make_test_state().await;
        crate::api::federation::gate::enable_test_federation(&mut state);
        state
    }

    pub(crate) fn make_federated_test_state_with_db(db: Database) -> AppState {
        let mut state = make_test_state_with_db(db);
        crate::api::federation::gate::enable_test_federation(&mut state);
        state
    }

    pub(crate) fn make_test_state_with_db_and_llm(
        db: Database,
        llm: Arc<dyn phoenix_llm::LlmService>,
    ) -> AppState {
        let llm_registry = Arc::new(ModelRegistry::for_test_with_sonnet(llm));
        let platform = PlatformCapability::None {
            details: "test".into(),
        };
        let mcp_manager = Arc::new(McpClientManager::new());
        let runtime = Arc::new(RuntimeManager::new(
            db.clone(),
            llm_registry.clone(),
            platform.clone(),
            mcp_manager.clone(),
            None,
        ));
        let terminals = runtime.terminals.clone();
        let message_retriever: std::sync::Arc<dyn crate::db::MessageRetriever> =
            std::sync::Arc::new(db.fts_retriever());
        let chain_qa = ChainQa::new(db.clone(), llm_registry.clone(), message_retriever.clone());
        let sessions = super::super::auth::SessionStore::new(db.clone(), String::new());
        AppState {
            slack_gateway_access: crate::slack_gateway::access_gate(),
            runtime,
            llm_registry,
            db,
            platform,
            mcp_manager,
            password: None,
            sessions,
            login_throttle: super::super::auth::LoginThrottle::new(),
            terminals,
            chain_qa,
            message_retriever,
            federation_tls_trust:
                phoenix_core::domain::instance_identity::PeerTlsTrust::PlatformRoots,
            remote_message_admission: Arc::default(),
            codex_login: super::super::codex_login::CodexLoginManager::new(),
            deployment: Arc::new(super::super::deployment::DeploymentConfig::for_tests()),
            runtime_env: Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()),
            discovery: crate::discovery::start(crate::discovery::DiscoveryConfig {
                enabled: false,
                ..crate::discovery::DiscoveryConfig::from_env()
            }),
            resource_monitor: crate::api::resource_monitor::ResourceMonitor::new(),
        }
    }

    async fn conversation_scope(state: &AppState, id: &str) -> crate::work_scope::ResourceScopeKey {
        crate::work_scope::ResourceScopeKey::Work(
            state
                .db
                .get_conversation(id)
                .await
                .expect("get conversation")
                .attached_work_scope_id
                .expect("conversation has work scope"),
        )
    }

    async fn create_approved_explore(
        state: &AppState,
        id: &str,
    ) -> crate::work_scope::ResourceScopeKey {
        state
            .db
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .expect("create Explore conversation");
        state
            .db
            .persist_approved_task_authority(id, &crate::resource_authority::tests::approval())
            .await
            .expect("promote persisted scope authority");
        conversation_scope(state, id).await
    }

    #[tokio::test]
    async fn approved_explore_actor_is_work_for_inventory_and_stop_consumers() {
        let state = make_test_state().await;
        let id = "approved-explore-resource-consumers";
        let scope = create_approved_explore(&state, id).await;

        let inventory_actor = super::work_scope_actor(&state, &scope, id)
            .await
            .expect("inventory actor");
        assert_eq!(
            inventory_actor.authority(),
            crate::work_scope::ResourceAuthority::Work
        );

        let Json(response) = super::stop_work_scope_browser_session(
            State(state),
            Path(scope.stable_key()),
            Query(super::WorkScopeActorQuery {
                conversation_id: id.to_string(),
            }),
        )
        .await
        .expect("stop consumer");
        assert!(response.success);
    }

    #[tokio::test]
    async fn approved_explore_lifecycle_cleanup_uses_work_actor() {
        let state = make_test_state().await;
        let id = "approved-explore-lifecycle";
        create_approved_explore(&state, id).await;
        let conversation = state.db.get_conversation(id).await.expect("conversation");

        let deleting_conversation_ids = std::collections::HashSet::from([conversation.id.clone()]);
        super::run_runtime_resource_cleanup_cascade(
            &state.runtime,
            &conversation,
            &deleting_conversation_ids,
        )
        .await
        .expect("lifecycle cleanup");
    }

    fn bump_generation_after_next_stable_read_value(conversation_id: &'static str) {
        STABLE_TRANSCRIPT_READ_TEST_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |read_conversation_id| {
                read_conversation_id == conversation_id
            }));
        });
    }

    #[tokio::test]
    async fn accepted_message_reconciliation_finds_messages_outside_latest_history_window() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-reconcile", "reconcile", "/tmp", true, None, None)
            .await
            .expect("create conversation");

        for idx in 1..=105 {
            state
                .db
                .add_message(
                    &format!("reconcile-msg-{idx}"),
                    "conv-reconcile",
                    &crate::db::MessageContent::user(format!("m{idx}")),
                    None,
                    None,
                )
                .await
                .expect("add message");
        }

        state
            .db
            .update_steering_queue(
                "conv-reconcile",
                &[crate::state_machine::event::SteerEntry {
                    origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                    text: "queued".to_string(),
                    llm_text: None,
                    images: Vec::new(),
                    files: Vec::new(),
                    message_id: "still-queued".to_string(),
                    user_agent: None,
                    skill_invocation: None,
                }],
            )
            .await
            .expect("persist steering queue");

        let Json(response) = reconcile_accepted_messages(
            State(state),
            Path("conv-reconcile".to_string()),
            Json(ReconcileAcceptedMessagesRequest {
                message_ids: vec![
                    "reconcile-msg-1".to_string(),
                    "still-queued".to_string(),
                    "missing".to_string(),
                ],
            }),
        )
        .await
        .expect("reconcile messages");

        assert!(matches!(
            response.entries[0].disposition,
            AcceptedMessageDisposition::Persisted { .. }
        ));
        assert!(matches!(
            response.entries[1].disposition,
            AcceptedMessageDisposition::SteeringQueued
        ));
        assert!(matches!(
            response.entries[2].disposition,
            AcceptedMessageDisposition::Absent
        ));
    }

    #[tokio::test]
    async fn message_history_latest_and_range_endpoints_return_expected_shapes() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-history", "history", "/tmp", true, None, None)
            .await
            .expect("create conversation");

        for idx in 1..=5 {
            state
                .db
                .add_message(
                    &format!("hist-msg-{idx}"),
                    "conv-history",
                    &crate::db::MessageContent::user(format!("m{idx}")),
                    None,
                    None,
                )
                .await
                .expect("add message");
        }

        let Json(latest) = get_conversation_messages_latest(
            State(state.clone()),
            Path("conv-history".to_string()),
            Query(LatestMessagesQuery { limit: Some(2) }),
        )
        .await
        .expect("latest messages");
        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![4, 5]
        );
        assert!(latest.tombstones.is_empty());
        assert_eq!(latest.server_message_tail, Some(5));
        assert_eq!(latest.transcript_generation, Some(1));

        let Json(range) = get_conversation_message_range(
            State(state),
            Path("conv-history".to_string()),
            Query(MessageRangeQuery {
                start_message_sequence: 2,
                end_message_sequence: 6,
            }),
        )
        .await
        .expect("range messages");
        assert_eq!(
            range
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![2, 3, 4, 5]
        );
        assert_eq!(range.missing_sequences, vec![6]);
        assert!(range.tombstones.is_empty());
        assert_eq!(range.server_message_tail, Some(5));
    }

    #[tokio::test]
    async fn latest_message_slice_aligns_to_agent_turn_boundary_without_losing_has_older() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-history-latest-turn",
                "history-latest-turn",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");

        state
            .db
            .add_message(
                "turn-user-1",
                "conv-history-latest-turn",
                &crate::db::MessageContent::user("before"),
                None,
                None,
            )
            .await
            .expect("add user 1");
        state
            .db
            .add_message(
                "turn-user-2",
                "conv-history-latest-turn",
                &crate::db::MessageContent::user("prompt"),
                None,
                None,
            )
            .await
            .expect("add user 2");
        state
            .db
            .add_message(
                "turn-agent",
                "conv-history-latest-turn",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-a".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "foo"}),
                }]),
                None,
                None,
            )
            .await
            .expect("add agent");
        state
            .db
            .add_message(
                "turn-tool",
                "conv-history-latest-turn",
                &crate::db::MessageContent::tool("tool-a", "tool output", false),
                None,
                None,
            )
            .await
            .expect("add tool");

        let Json(latest) = get_conversation_messages_latest(
            State(state),
            Path("conv-history-latest-turn".to_string()),
            Query(LatestMessagesQuery { limit: Some(2) }),
        )
        .await
        .expect("latest messages");

        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert!(latest.has_older_messages);
    }

    #[tokio::test]
    async fn latest_message_slice_owner_backfill_reports_complete_when_owner_is_first() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-complete-owner",
                "complete-owner",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create");
        state
            .db
            .add_message(
                "complete-agent",
                "conv-complete-owner",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-complete".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({}),
                }]),
                None,
                None,
            )
            .await
            .expect("agent");
        state
            .db
            .add_message(
                "complete-tool",
                "conv-complete-owner",
                &crate::db::MessageContent::tool("tool-complete", "output", false),
                None,
                None,
            )
            .await
            .expect("tool");

        let Json(latest) = get_conversation_messages_latest(
            State(state),
            Path("conv-complete-owner".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect("latest");

        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(!latest.has_older_messages);
    }

    #[tokio::test]
    async fn latest_message_slice_backfills_agent_run_across_tool_and_continuation_agent_rows() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-agent-run-backfill",
                "agent-run-backfill",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create");
        state
            .db
            .add_message(
                "run-agent-1",
                "conv-agent-run-backfill",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-run".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({}),
                }]),
                None,
                None,
            )
            .await
            .expect("agent 1");
        state
            .db
            .add_message(
                "run-tool",
                "conv-agent-run-backfill",
                &crate::db::MessageContent::tool("tool-run", "output", false),
                None,
                None,
            )
            .await
            .expect("tool");
        state
            .db
            .add_message(
                "run-agent-2",
                "conv-agent-run-backfill",
                &crate::db::MessageContent::agent(vec![ContentBlock::Text {
                    text: "final".to_string(),
                }]),
                None,
                None,
            )
            .await
            .expect("agent 2");

        let Json(latest) = get_conversation_messages_latest(
            State(state),
            Path("conv-agent-run-backfill".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect("latest");

        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(!latest.has_older_messages);
    }

    #[tokio::test]
    async fn latest_message_slice_keeps_non_empty_system_inside_agent_run() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-agent-run-system",
                "agent-run-system",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create");
        state
            .db
            .add_message(
                "run-system-agent-1",
                "conv-agent-run-system",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-run-system".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({}),
                }]),
                None,
                None,
            )
            .await
            .expect("agent 1");
        state
            .db
            .add_message(
                "run-system-system",
                "conv-agent-run-system",
                &crate::db::MessageContent::system("checkpoint"),
                None,
                None,
            )
            .await
            .expect("system");
        state
            .db
            .add_message(
                "run-system-tool",
                "conv-agent-run-system",
                &crate::db::MessageContent::tool("tool-run-system", "output", false),
                None,
                None,
            )
            .await
            .expect("tool");
        state
            .db
            .add_message(
                "run-system-agent-2",
                "conv-agent-run-system",
                &crate::db::MessageContent::agent(vec![ContentBlock::Text {
                    text: "final".to_string(),
                }]),
                None,
                None,
            )
            .await
            .expect("agent 2");

        let Json(latest) = get_conversation_messages_latest(
            State(state),
            Path("conv-agent-run-system".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect("latest");

        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert!(!latest.has_older_messages);
    }

    #[tokio::test]
    async fn system_user_transcript_preserves_full_latest_and_before_boundaries() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-system-user", "system-user", "/tmp", true, None, None)
            .await
            .expect("create");
        state
            .db
            .add_message(
                "system-user-system",
                "conv-system-user",
                &crate::db::MessageContent::system("preamble"),
                None,
                None,
            )
            .await
            .expect("system");
        state
            .db
            .add_message(
                "system-user-user",
                "conv-system-user",
                &crate::db::MessageContent::user("prompt"),
                None,
                None,
            )
            .await
            .expect("user");

        let Json(full) = get_conversation(
            State(state.clone()),
            Path("conv-system-user".to_string()),
            Query(GetConversationQuery {
                after_sequence: None,
            }),
        )
        .await
        .expect("full conversation");
        assert_eq!(
            full.messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );

        let Json(latest) = get_conversation_messages_latest(
            State(state.clone()),
            Path("conv-system-user".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect("latest");
        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![2]
        );
        assert!(latest.has_older_messages);

        let Json(before) = get_conversation_messages(
            State(state),
            Path("conv-system-user".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: Some(2),
                after_message_sequence: None,
                limit: Some(1),
            }),
        )
        .await
        .expect("before");
        assert_eq!(
            before
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert!(!before.has_older_messages);
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn user_and_skill_boundaries_stop_agent_run_backfill() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-boundary-stops-backfill",
                "boundary-stops-backfill",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create");
        state
            .db
            .add_message(
                "stop-agent-1",
                "conv-boundary-stops-backfill",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-stop".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({}),
                }]),
                None,
                None,
            )
            .await
            .expect("agent 1");
        state
            .db
            .add_message(
                "stop-tool",
                "conv-boundary-stops-backfill",
                &crate::db::MessageContent::tool("tool-stop", "output", false),
                None,
                None,
            )
            .await
            .expect("tool");
        state
            .db
            .add_message(
                "stop-user",
                "conv-boundary-stops-backfill",
                &crate::db::MessageContent::user("next prompt"),
                None,
                None,
            )
            .await
            .expect("user");
        state
            .db
            .add_message(
                "stop-skill",
                "conv-boundary-stops-backfill",
                &crate::db::MessageContent::Skill(crate::db::SkillContent {
                    name: "skill".to_string(),
                    body: "/skill body".to_string(),
                    trigger: "/skill".to_string(),
                    files: vec![],
                }),
                None,
                None,
            )
            .await
            .expect("skill");
        state
            .db
            .add_message(
                "stop-agent-2",
                "conv-boundary-stops-backfill",
                &crate::db::MessageContent::agent(vec![ContentBlock::Text {
                    text: "final".to_string(),
                }]),
                None,
                None,
            )
            .await
            .expect("agent 2");

        let Json(latest) = get_conversation_messages_latest(
            State(state.clone()),
            Path("conv-boundary-stops-backfill".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect("latest");
        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![5]
        );
        assert!(latest.has_older_messages);

        let Json(before) = get_conversation_messages(
            State(state),
            Path("conv-boundary-stops-backfill".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: Some(5),
                after_message_sequence: None,
                limit: Some(1),
            }),
        )
        .await
        .expect("before");
        assert_eq!(
            before
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![4]
        );
        assert!(before.has_older_messages);
    }

    #[test]
    fn stable_render_unit_start_matches_ui_conceptual_sequences() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let now = phoenix_time::utc_now();
        let messages = vec![
            crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                sequence_id: 1,
                message_id: "u1".to_string(),
                conversation_id: "conv".to_string(),
                content: crate::db::MessageContent::user("prompt"),
                message_type: crate::db::MessageType::User,
                display_data: None,
                usage_data: None,
                created_at: now,
            },
            crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
                sequence_id: 2,
                message_id: "a1".to_string(),
                conversation_id: "conv".to_string(),
                content: crate::db::MessageContent::agent(vec![ContentBlock::Text {
                    text: "first".to_string(),
                }]),
                message_type: crate::db::MessageType::Agent,
                display_data: None,
                usage_data: None,
                created_at: now,
            },
            crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::SystemGenerated,
                sequence_id: 3,
                message_id: "sys".to_string(),
                conversation_id: "conv".to_string(),
                content: crate::db::MessageContent::system("checkpoint"),
                message_type: crate::db::MessageType::System,
                display_data: None,
                usage_data: None,
                created_at: now,
            },
            crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                sequence_id: 4,
                message_id: "a2".to_string(),
                conversation_id: "conv".to_string(),
                content: crate::db::MessageContent::agent(vec![ContentBlock::Text {
                    text: "second".to_string(),
                }]),
                message_type: crate::db::MessageType::Agent,
                display_data: None,
                usage_data: None,
                created_at: now,
            },
            crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                sequence_id: 5,
                message_id: "skill".to_string(),
                conversation_id: "conv".to_string(),
                content: crate::db::MessageContent::Skill(crate::db::SkillContent {
                    name: "skill".to_string(),
                    body: "/skill body".to_string(),
                    trigger: "/skill".to_string(),
                    files: vec![],
                }),
                message_type: crate::db::MessageType::Skill,
                display_data: None,
                usage_data: None,
                created_at: now,
            },
            crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                sequence_id: 6,
                message_id: "a3".to_string(),
                conversation_id: "conv".to_string(),
                content: crate::db::MessageContent::agent(vec![ContentBlock::Text {
                    text: "third".to_string(),
                }]),
                message_type: crate::db::MessageType::Agent,
                display_data: None,
                usage_data: None,
                created_at: now,
            },
        ];

        assert_eq!(stable_render_unit_start_index(&messages, 2, true), Some(1));
        assert_eq!(stable_render_unit_start_index(&messages, 3, true), Some(1));
        assert_eq!(stable_render_unit_start_index(&messages, 4, true), Some(1));
        assert_eq!(stable_render_unit_start_index(&messages, 5, true), Some(4));
        assert_eq!(stable_render_unit_start_index(&messages, 6, true), Some(5));
    }

    #[tokio::test]
    async fn whitespace_only_system_message_remains_non_boundary_for_latest_and_before_slices() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-whitespace-system-non-boundary",
                "whitespace-system-non-boundary",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create");
        state
            .db
            .add_message(
                "whitespace-agent",
                "conv-whitespace-system-non-boundary",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-whitespace".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({}),
                }]),
                None,
                None,
            )
            .await
            .expect("agent");
        state
            .db
            .add_message(
                "whitespace-tool",
                "conv-whitespace-system-non-boundary",
                &crate::db::MessageContent::tool("tool-whitespace", "output", false),
                None,
                None,
            )
            .await
            .expect("tool");
        state
            .db
            .add_message(
                "whitespace-system",
                "conv-whitespace-system-non-boundary",
                &crate::db::MessageContent::system("   "),
                None,
                None,
            )
            .await
            .expect("system");
        state
            .db
            .add_message(
                "whitespace-user",
                "conv-whitespace-system-non-boundary",
                &crate::db::MessageContent::user("next prompt"),
                None,
                None,
            )
            .await
            .expect("user");

        let Json(latest) = get_conversation_messages_latest(
            State(state.clone()),
            Path("conv-whitespace-system-non-boundary".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect("latest");
        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![4]
        );
        assert!(latest.has_older_messages);

        let Json(before) = get_conversation_messages(
            State(state),
            Path("conv-whitespace-system-non-boundary".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: Some(4),
                after_message_sequence: None,
                limit: Some(1),
            }),
        )
        .await
        .expect("before");
        assert_eq!(
            before
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(!before.has_older_messages);
    }

    #[tokio::test]
    async fn latest_message_slice_preserves_standalone_prefix_at_transcript_start() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-standalone-prefix",
                "standalone-prefix",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create");
        state
            .db
            .add_message(
                "standalone-prefix-system",
                "conv-standalone-prefix",
                &crate::db::MessageContent::system("preamble"),
                None,
                None,
            )
            .await
            .expect("system");
        state
            .db
            .add_message(
                "standalone-prefix-tool",
                "conv-standalone-prefix",
                &crate::db::MessageContent::tool("orphan-tool", "output", false),
                None,
                None,
            )
            .await
            .expect("tool");

        let Json(latest) = get_conversation_messages_latest(
            State(state),
            Path("conv-standalone-prefix".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect("latest");

        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(!latest.has_older_messages);
    }

    #[derive(Clone, Copy)]
    enum CeilingFixture {
        Exact,
        Over,
    }

    impl CeilingFixture {
        fn conversation_id(self) -> &'static str {
            match self {
                Self::Exact => "conv-history-exact-ceiling-prefix",
                Self::Over => "conv-history-over-ceiling-turn",
            }
        }
    }

    async fn latest_message_ceiling_fixture(kind: CeilingFixture) -> AppState {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        let conversation_id = kind.conversation_id();
        state
            .db
            .create_conversation(conversation_id, conversation_id, "/tmp", true, None, None)
            .await
            .expect("create conversation");

        let first = match kind {
            CeilingFixture::Exact => crate::db::MessageContent::system("preamble"),
            CeilingFixture::Over => crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                id: "tool-over-ceiling".to_string(),
                name: "read_file".to_string(),
                input: serde_json::json!({"path": "foo"}),
            }]),
        };
        let first_type = first.message_type().to_string();
        let first_json = serde_json::to_string(&first.to_stored_json()).expect("serialize first");
        let tool = crate::db::MessageContent::tool("tool-over-ceiling", "tool output", false);
        let tool_json = serde_json::to_string(&tool.to_stored_json()).expect("serialize tool");
        let mut tx = state.db.pool().begin().await.expect("begin fixture load");
        for idx in 0..MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES {
            let sequence_id = i64::try_from(idx).expect("fixture index fits i64") + 1;
            let (message_type, content) = if idx == 0 && matches!(kind, CeilingFixture::Exact) {
                (first_type.as_str(), first_json.as_str())
            } else {
                ("tool", tool_json.as_str())
            };
            sqlx::query(
                "INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .bind(format!("{conversation_id}-{idx}"))
            .bind(conversation_id)
            .bind(sequence_id)
            .bind(message_type)
            .bind(content)
            .bind("2025-01-01T00:00:00Z")
            .execute(&mut *tx)
            .await
            .expect("insert ceiling message");
        }
        if matches!(kind, CeilingFixture::Over) {
            let next_sequence = i64::try_from(MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES)
                .expect("fixture size fits i64")
                + 1;
            sqlx::query(
                "INSERT INTO messages (message_id, conversation_id, sequence_id, message_type, content, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .bind(format!("{conversation_id}-first"))
            .bind(conversation_id)
            .bind(next_sequence)
            .bind(first_type)
            .bind(first_json)
            .bind("2025-01-01T00:00:00Z")
            .execute(&mut *tx)
            .await
            .expect("insert over-ceiling final message");
        }
        tx.commit().await.expect("commit fixture load");
        state
    }

    #[tokio::test]
    async fn latest_message_slice_accepts_exact_ceiling_when_no_older_rows_exist() {
        let state = latest_message_ceiling_fixture(CeilingFixture::Exact).await;

        let Json(latest) = get_conversation_messages_latest(
            State(state),
            Path("conv-history-exact-ceiling-prefix".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect("exact-ceiling aligned slice should be accepted");

        assert_eq!(
            latest.messages.len(),
            MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES
        );
        assert_eq!(latest.messages.first().map(|m| m.sequence_id), Some(1));
        assert_eq!(
            latest.messages.last().map(|m| m.sequence_id),
            Some(
                i64::try_from(MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES).expect("ceiling fits i64")
            )
        );
        assert!(!latest.has_older_messages);
    }

    #[tokio::test]
    async fn latest_message_slice_backfills_contiguous_tool_run_past_chunk_cutoff() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-history-latest-long-turn",
                "history-latest-long-turn",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");

        state
            .db
            .add_message(
                "long-user",
                "conv-history-latest-long-turn",
                &crate::db::MessageContent::user("prompt"),
                None,
                None,
            )
            .await
            .expect("add user");
        state
            .db
            .add_message(
                "long-agent",
                "conv-history-latest-long-turn",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-long".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "foo"}),
                }]),
                None,
                None,
            )
            .await
            .expect("add agent");
        for idx in 0..600 {
            state
                .db
                .add_message(
                    &format!("long-tool-{idx}"),
                    "conv-history-latest-long-turn",
                    &crate::db::MessageContent::tool(
                        "tool-long",
                        format!("tool output {idx}"),
                        false,
                    ),
                    None,
                    None,
                )
                .await
                .expect("add tool");
        }

        let Json(latest) = get_conversation_messages_latest(
            State(state),
            Path("conv-history-latest-long-turn".to_string()),
            Query(LatestMessagesQuery { limit: Some(50) }),
        )
        .await
        .expect("latest messages");

        let sequence_ids = latest
            .messages
            .iter()
            .map(|m| m.sequence_id)
            .collect::<Vec<_>>();
        assert_eq!(sequence_ids, (2..=602).collect::<Vec<_>>());
        assert!(latest.has_older_messages);
    }

    #[tokio::test]
    async fn before_message_slice_aligns_to_agent_turn_boundary_without_losing_has_older() {
        use phoenix_core::domain::llm_types::ContentBlock;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-history-before-turn",
                "history-before-turn",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");

        state
            .db
            .add_message(
                "before-user-1",
                "conv-history-before-turn",
                &crate::db::MessageContent::user("older"),
                None,
                None,
            )
            .await
            .expect("add user 1");
        state
            .db
            .add_message(
                "before-user-2",
                "conv-history-before-turn",
                &crate::db::MessageContent::user("prompt"),
                None,
                None,
            )
            .await
            .expect("add user 2");
        state
            .db
            .add_message(
                "before-agent",
                "conv-history-before-turn",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-b".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "bar"}),
                }]),
                None,
                None,
            )
            .await
            .expect("add agent");
        state
            .db
            .add_message(
                "before-tool",
                "conv-history-before-turn",
                &crate::db::MessageContent::tool("tool-b", "tool output", false),
                None,
                None,
            )
            .await
            .expect("add tool");
        state
            .db
            .add_message(
                "before-user-3",
                "conv-history-before-turn",
                &crate::db::MessageContent::user("tail"),
                None,
                None,
            )
            .await
            .expect("add user 3");

        let Json(before) = get_conversation_messages(
            State(state),
            Path("conv-history-before-turn".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: Some(5),
                after_message_sequence: None,
                limit: Some(2),
            }),
        )
        .await
        .expect("before messages");

        assert_eq!(
            before
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert!(before.has_older_messages);
    }

    #[tokio::test]
    async fn oversized_render_unit_rejects_rest_slice_but_not_sse_init() {
        let state = latest_message_ceiling_fixture(CeilingFixture::Over).await;

        let err = get_conversation_messages_latest(
            State(state.clone()),
            Path("conv-history-over-ceiling-turn".to_string()),
            Query(LatestMessagesQuery { limit: Some(1) }),
        )
        .await
        .expect_err("over-ceiling aligned slice should fail explicitly");

        match err {
            AppError::TypedBadRequest {
                error_type,
                message,
            } => {
                assert_eq!(error_type, "message_slice_render_unit_ceiling_exceeded");
                assert!(message.contains(&MAX_RENDER_UNIT_ALIGNED_RESPONSE_MESSAGES.to_string()));
            }
            other => panic!("expected typed bad request, got {other:?}"),
        }

        let (_last_sequence_id, selection, stream_messages, _, coverage) =
            read_stream_init_messages_with_tail(
                state.runtime.db(),
                "conv-history-over-ceiling-turn",
                &StreamConversationQuery::default(),
                false,
                1,
                get_stream_last_sequence_id(state.runtime.db(), "conv-history-over-ceiling-turn")
                    .await,
            )
            .await
            .expect("SSE init falls back to a bounded unaligned suffix");
        assert_eq!(selection, StreamDbMessageSelection::Latest);
        assert_eq!(coverage, crate::runtime::TranscriptCoverage::Tail);
        assert_eq!(
            stream_messages.len(),
            usize::try_from(DEFAULT_MESSAGE_HISTORY_LIMIT).unwrap()
        );
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn repeated_older_page_traversal_returns_each_sequence_exactly_once() {
        use phoenix_core::domain::llm_types::ContentBlock;
        use std::collections::HashSet;

        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-history-page-each-once",
                "history-page-each-once",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");

        state
            .db
            .add_message(
                "page-user-1",
                "conv-history-page-each-once",
                &crate::db::MessageContent::user("older prompt"),
                None,
                None,
            )
            .await
            .expect("add older user");
        state
            .db
            .add_message(
                "page-agent-1",
                "conv-history-page-each-once",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-page-1".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "older"}),
                }]),
                None,
                None,
            )
            .await
            .expect("add older agent");
        for idx in 0..90 {
            state
                .db
                .add_message(
                    &format!("page-tool-1-{idx}"),
                    "conv-history-page-each-once",
                    &crate::db::MessageContent::tool(
                        "tool-page-1",
                        format!("older tool output {idx}"),
                        false,
                    ),
                    None,
                    None,
                )
                .await
                .expect("add older tool");
        }
        state
            .db
            .add_message(
                "page-user-2",
                "conv-history-page-each-once",
                &crate::db::MessageContent::user("newer prompt"),
                None,
                None,
            )
            .await
            .expect("add newer user");
        state
            .db
            .add_message(
                "page-agent-2",
                "conv-history-page-each-once",
                &crate::db::MessageContent::agent(vec![ContentBlock::ToolUse {
                    id: "tool-page-2".to_string(),
                    name: "read_file".to_string(),
                    input: serde_json::json!({"path": "newer"}),
                }]),
                None,
                None,
            )
            .await
            .expect("add newer agent");
        for idx in 0..45 {
            state
                .db
                .add_message(
                    &format!("page-tool-2-{idx}"),
                    "conv-history-page-each-once",
                    &crate::db::MessageContent::tool(
                        "tool-page-2",
                        format!("newer tool output {idx}"),
                        false,
                    ),
                    None,
                    None,
                )
                .await
                .expect("add newer tool");
        }

        let mut pages = Vec::new();
        let Json(latest) = get_conversation_messages_latest(
            State(state.clone()),
            Path("conv-history-page-each-once".to_string()),
            Query(LatestMessagesQuery { limit: Some(20) }),
        )
        .await
        .expect("latest messages");
        pages.push(latest);

        while pages.last().is_some_and(|page| page.has_older_messages) {
            let before_sequence = pages
                .last()
                .and_then(|page| page.messages.first())
                .map(|message| message.sequence_id)
                .expect("non-empty page");
            let Json(older) = get_conversation_messages(
                State(state.clone()),
                Path("conv-history-page-each-once".to_string()),
                Query(MessageHistoryQuery {
                    before_message_sequence: Some(before_sequence),
                    after_message_sequence: None,
                    limit: Some(20),
                }),
            )
            .await
            .expect("older messages");
            pages.push(older);
        }

        let mut chronological = Vec::new();
        for page in pages.iter().rev() {
            chronological.extend(page.messages.iter().map(|message| message.sequence_id));
        }

        let expected = (1..=139).collect::<Vec<_>>();
        assert_eq!(chronological, expected);
        assert_eq!(
            chronological.iter().copied().collect::<HashSet<_>>().len(),
            chronological.len()
        );
    }

    #[tokio::test]
    async fn message_history_before_after_and_around_use_explicit_query_names() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-history-2", "history-2", "/tmp", true, None, None)
            .await
            .expect("create conversation");

        for idx in 1..=6 {
            state
                .db
                .add_message(
                    &format!("hist2-msg-{idx}"),
                    "conv-history-2",
                    &crate::db::MessageContent::user(format!("m{idx}")),
                    None,
                    None,
                )
                .await
                .expect("add message");
        }

        let Json(before) = get_conversation_messages(
            State(state.clone()),
            Path("conv-history-2".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: Some(5),
                after_message_sequence: None,
                limit: Some(2),
            }),
        )
        .await
        .expect("before query");
        assert_eq!(
            before
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert_eq!(before.server_message_tail, Some(6));

        let Json(after) = get_conversation_messages(
            State(state.clone()),
            Path("conv-history-2".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: None,
                after_message_sequence: Some(2),
                limit: Some(2),
            }),
        )
        .await
        .expect("after query");
        assert_eq!(
            after
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert_eq!(after.server_message_tail, Some(6));

        let Json(around) = get_conversation_messages_around(
            State(state.clone()),
            Path(("conv-history-2".to_string(), 4)),
            Query(AroundMessagesQuery {
                before: Some(2),
                after: Some(1),
            }),
        )
        .await
        .expect("around query");
        assert_eq!(
            around
                .before
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(
            around
                .after
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![5]
        );
        assert!(around.tombstones.is_empty());
        assert_eq!(around.server_message_tail, Some(6));

        let err = get_conversation_messages(
            State(state),
            Path("conv-history-2".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: Some(5),
                after_message_sequence: Some(2),
                limit: Some(2),
            }),
        )
        .await
        .expect_err("ambiguous query should fail");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn message_history_limit_zero_is_bad_request_for_latest_before_after_and_around() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-history-zero-limit",
                "history-zero-limit",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");
        state
            .db
            .add_message(
                "zero-limit-msg-1",
                "conv-history-zero-limit",
                &crate::db::MessageContent::user("m1"),
                None,
                None,
            )
            .await
            .expect("add message");

        let latest_err = get_conversation_messages_latest(
            State(state.clone()),
            Path("conv-history-zero-limit".to_string()),
            Query(LatestMessagesQuery { limit: Some(0) }),
        )
        .await
        .expect_err("latest limit=0 should fail");
        assert!(matches!(latest_err, AppError::BadRequest(_)));

        let before_err = get_conversation_messages(
            State(state.clone()),
            Path("conv-history-zero-limit".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: Some(1),
                after_message_sequence: None,
                limit: Some(0),
            }),
        )
        .await
        .expect_err("before limit=0 should fail");
        assert!(matches!(before_err, AppError::BadRequest(_)));

        let after_err = get_conversation_messages(
            State(state.clone()),
            Path("conv-history-zero-limit".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: None,
                after_message_sequence: Some(1),
                limit: Some(0),
            }),
        )
        .await
        .expect_err("after limit=0 should fail");
        assert!(matches!(after_err, AppError::BadRequest(_)));

        let around_before_err = get_conversation_messages_around(
            State(state.clone()),
            Path(("conv-history-zero-limit".to_string(), 1)),
            Query(AroundMessagesQuery {
                before: Some(0),
                after: Some(1),
            }),
        )
        .await
        .expect_err("around before=0 should fail");
        assert!(matches!(around_before_err, AppError::BadRequest(_)));

        let around_after_err = get_conversation_messages_around(
            State(state),
            Path(("conv-history-zero-limit".to_string(), 1)),
            Query(AroundMessagesQuery {
                before: Some(1),
                after: Some(0),
            }),
        )
        .await
        .expect_err("around after=0 should fail");
        assert!(matches!(around_after_err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn latest_message_slice_retries_when_transcript_generation_changes_mid_read() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-history-latest-race",
                "latest-race",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");

        for idx in 1..=3 {
            state
                .db
                .add_message(
                    &format!("latest-race-msg-{idx}"),
                    "conv-history-latest-race",
                    &crate::db::MessageContent::user(format!("m{idx}")),
                    None,
                    None,
                )
                .await
                .expect("add message");
        }

        bump_generation_after_next_stable_read_value("conv-history-latest-race");
        let Json(latest) = get_conversation_messages_latest(
            State(state),
            Path("conv-history-latest-race".to_string()),
            Query(LatestMessagesQuery { limit: Some(2) }),
        )
        .await
        .expect("latest messages");

        assert_eq!(
            latest
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(latest.transcript_generation, Some(2));
        assert_eq!(latest.server_message_tail, Some(3));
    }

    #[tokio::test]
    async fn before_message_slice_retries_when_transcript_generation_changes_mid_read() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-history-before-race",
                "before-race",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");

        for idx in 1..=4 {
            state
                .db
                .add_message(
                    &format!("before-race-msg-{idx}"),
                    "conv-history-before-race",
                    &crate::db::MessageContent::user(format!("m{idx}")),
                    None,
                    None,
                )
                .await
                .expect("add message");
        }

        bump_generation_after_next_stable_read_value("conv-history-before-race");
        let Json(before) = get_conversation_messages(
            State(state),
            Path("conv-history-before-race".to_string()),
            Query(MessageHistoryQuery {
                before_message_sequence: Some(4),
                after_message_sequence: None,
                limit: Some(2),
            }),
        )
        .await
        .expect("before messages");

        assert_eq!(
            before
                .messages
                .iter()
                .map(|m| m.sequence_id)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(before.transcript_generation, Some(2));
        assert_eq!(before.server_message_tail, Some(4));
    }

    #[tokio::test]
    async fn message_history_range_rejects_inverted_bounds() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "conv-history-range-invalid",
                "history-range-invalid",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");

        let err = get_conversation_message_range(
            State(state),
            Path("conv-history-range-invalid".to_string()),
            Query(MessageRangeQuery {
                start_message_sequence: 4,
                end_message_sequence: 3,
            }),
        )
        .await
        .expect_err("inverted range should fail");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn stream_query_prefers_after_event_sequence_and_ignores_legacy_after_sequence() {
        let state = make_test_state().await;

        state
            .db
            .create_conversation("stream-query", "Query test", "/tmp", true, None, None)
            .await
            .expect("create conversation");

        let handle = state
            .runtime
            .get_or_create("stream-query")
            .await
            .expect("runtime handle");
        let _sub = handle.broadcast_tx.subscribe();

        let persisted = state
            .db
            .add_message(
                "stream-msg-1",
                "stream-query",
                &crate::db::MessageContent::agent(vec![phoenix_llm::ContentBlock::text(
                    "persisted",
                )]),
                None,
                None,
            )
            .await
            .expect("persisted message");
        handle
            .broadcast_tx
            .send_persisted_message(persisted.clone())
            .expect("broadcast persisted message");
        handle
            .broadcast_tx
            .send_seq(|seq| SseEvent::Token {
                sequence_id: seq,
                text: "token-a".to_string(),
                request_id: "req".to_string(),
            })
            .expect("token-a");
        handle
            .broadcast_tx
            .send_seq(|seq| SseEvent::Token {
                sequence_id: seq,
                text: "token-b".to_string(),
                request_id: "req".to_string(),
            })
            .expect("token-b");

        let (
            pending_anchor_sequence_id,
            pending_truncated,
            highest_pending_seq,
            pending_events,
            cursor_replay_served,
        ) = snapshot_pending_for_stream(
            &handle.broadcast_tx,
            &StreamConversationQuery {
                after_event_sequence: Some(persisted.sequence_id + 1),
                after_sequence: Some(999_999),
                transcript_generation: None,
                open_id: None,
            },
        );

        assert!(!pending_truncated);
        assert!(cursor_replay_served);
        assert_eq!(highest_pending_seq, persisted.sequence_id + 2);
        assert_eq!(pending_anchor_sequence_id, persisted.sequence_id);
        assert_eq!(
            pending_events.len(),
            1,
            "replay should start after explicit event cursor"
        );
        match &pending_events[0] {
            SseEvent::Token { text, .. } => assert_eq!(text, "token-b"),
            other => panic!("expected token replay, got {other:?}"),
        }
    }

    #[test]
    fn transcript_coverage_reports_complete_for_empty_and_exact_tail_snapshots() {
        let empty = latest_stream_transcript_coverage(&[], None, false);
        assert_eq!(empty, crate::runtime::TranscriptCoverage::Complete);

        let exact = latest_stream_transcript_coverage(
            &[crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                message_id: "m1".to_string(),
                conversation_id: "c".to_string(),
                sequence_id: 1,
                message_type: crate::db::MessageType::User,
                content: crate::db::MessageContent::user("hi"),
                created_at: phoenix_time::utc_now(),
                display_data: None,
                usage_data: None,
            }],
            Some(1),
            false,
        );
        assert_eq!(exact, crate::runtime::TranscriptCoverage::Complete);
    }

    #[test]
    fn transcript_coverage_reports_tail_for_short_long_and_oversized_fallback_snapshots() {
        let short = latest_stream_transcript_coverage(
            &[crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                message_id: "m1".to_string(),
                conversation_id: "c".to_string(),
                sequence_id: 2,
                message_type: crate::db::MessageType::User,
                content: crate::db::MessageContent::user("hi"),
                created_at: phoenix_time::utc_now(),
                display_data: None,
                usage_data: None,
            }],
            Some(3),
            false,
        );
        assert_eq!(short, crate::runtime::TranscriptCoverage::Tail);

        let long = latest_stream_transcript_coverage(
            &[crate::db::Message {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                message_id: "m2".to_string(),
                conversation_id: "c".to_string(),
                sequence_id: 99,
                message_type: crate::db::MessageType::User,
                content: crate::db::MessageContent::user("hi"),
                created_at: phoenix_time::utc_now(),
                display_data: None,
                usage_data: None,
            }],
            Some(99),
            true,
        );
        assert_eq!(long, crate::runtime::TranscriptCoverage::Tail);
    }

    #[test]
    fn cursor_replay_without_db_messages_preserves_existing_transcript_coverage() {
        let preserved = preserved_stream_transcript_coverage();
        assert_eq!(preserved, crate::runtime::TranscriptCoverage::Preserve);
    }

    #[test]
    fn cursored_stream_omits_db_messages_only_when_cursor_covers_db_tail() {
        assert_eq!(
            db_message_selection_for_stream(
                true,
                &StreamConversationQuery {
                    after_event_sequence: Some(10),
                    after_sequence: None,
                    transcript_generation: Some(1),
                    open_id: None,
                },
                10,
                1,
            ),
            StreamDbMessageSelection::None
        );
        assert_eq!(
            db_message_selection_for_stream(
                true,
                &StreamConversationQuery {
                    after_event_sequence: Some(10),
                    after_sequence: None,
                    transcript_generation: None,
                    open_id: None,
                },
                10,
                1,
            ),
            StreamDbMessageSelection::Latest,
            "a covering event cursor cannot omit DB messages unless the client also proves it is on the current transcript generation"
        );
        assert_eq!(
            db_message_selection_for_stream(
                true,
                &StreamConversationQuery {
                    after_event_sequence: Some(10),
                    after_sequence: None,
                    transcript_generation: Some(2),
                    open_id: None,
                },
                10,
                3,
            ),
            StreamDbMessageSelection::Latest,
            "a served cursor covering the DB tail cannot omit DB messages when the supplied transcript generation is stale"
        );
        assert_eq!(
            db_message_selection_for_stream(
                true,
                &StreamConversationQuery {
                    after_event_sequence: Some(9),
                    after_sequence: None,
                    transcript_generation: None,
                    open_id: None,
                },
                10,
                1,
            ),
            StreamDbMessageSelection::Latest
        );
        assert_eq!(
            db_message_selection_for_stream(
                false,
                &StreamConversationQuery {
                    after_event_sequence: Some(10),
                    after_sequence: None,
                    transcript_generation: None,
                    open_id: None,
                },
                10,
                1,
            ),
            StreamDbMessageSelection::Latest
        );
    }

    async fn create_generation_race_history(state: &AppState, conversation_id: &str) {
        state
            .db
            .create_conversation(conversation_id, conversation_id, "/tmp", true, None, None)
            .await
            .expect("create conversation");
        for sequence in 1..=3 {
            state
                .db
                .add_message(
                    &format!("{conversation_id}-message-{sequence}"),
                    conversation_id,
                    &crate::db::MessageContent::user(format!("message {sequence}")),
                    None,
                    None,
                )
                .await
                .expect("add message");
        }
    }

    #[tokio::test]
    async fn exact_range_read_retries_after_generation_race() {
        let state = make_test_state().await;
        create_generation_race_history(&state, "range-read-race").await;

        bump_generation_after_next_stable_read_value("range-read-race");
        let Json(response) = get_conversation_message_range(
            State(state),
            Path("range-read-race".to_string()),
            Query(MessageRangeQuery {
                start_message_sequence: 1,
                end_message_sequence: 2,
            }),
        )
        .await
        .expect("stable exact-range read");

        assert_eq!(response.transcript_generation, Some(2));
        assert_eq!(
            response
                .messages
                .iter()
                .map(|message| message.sequence_id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(response.server_message_tail, Some(3));
    }

    #[tokio::test]
    async fn around_history_read_retries_after_generation_race() {
        let state = make_test_state().await;
        create_generation_race_history(&state, "around-read-race").await;

        bump_generation_after_next_stable_read_value("around-read-race");
        let Json(response) = get_conversation_messages_around(
            State(state),
            Path(("around-read-race".to_string(), 2)),
            Query(AroundMessagesQuery {
                before: Some(1),
                after: Some(1),
            }),
        )
        .await
        .expect("stable around-history read");

        assert_eq!(response.transcript_generation, Some(2));
        assert_eq!(response.before[0].sequence_id, 1);
        assert_eq!(response.after[0].sequence_id, 3);
        assert_eq!(response.server_message_tail, Some(3));
    }

    #[tokio::test]
    async fn full_conversation_read_retries_after_generation_race() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("full-read-race", "full-read-race", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        state
            .db
            .add_message(
                "full-read-race-message",
                "full-read-race",
                &crate::db::MessageContent::user("message"),
                None,
                None,
            )
            .await
            .expect("add message");

        bump_generation_after_next_stable_read_value("full-read-race");
        let Json(response) = get_conversation(
            State(state),
            Path("full-read-race".to_string()),
            Query(GetConversationQuery {
                after_sequence: None,
            }),
        )
        .await
        .expect("stable full conversation read");

        assert_eq!(response.conversation["transcript_generation"], 2);
        assert_eq!(response.messages.len(), 1);
    }

    #[tokio::test]
    async fn full_conversation_by_slug_read_retries_after_generation_race() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("slug-read-race", "slug-read-race", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        state
            .db
            .add_message(
                "slug-read-race-message",
                "slug-read-race",
                &crate::db::MessageContent::user("message"),
                None,
                None,
            )
            .await
            .expect("add message");

        bump_generation_after_next_stable_read_value("slug-read-race");
        let Json(response) = get_by_slug(State(state), Path("slug-read-race".to_string()))
            .await
            .expect("stable slug conversation read");

        assert_eq!(response.conversation["transcript_generation"], 2);
        assert_eq!(response.messages.len(), 1);
    }

    #[tokio::test]
    async fn stable_read_retries_typed_opening_snapshot_mismatch() {
        let db = crate::db::Database::open_in_memory().await.unwrap();
        db.create_conversation(
            "opening-snapshot-retry",
            "opening-snapshot-retry",
            "/tmp",
            true,
            None,
            None,
        )
        .await
        .unwrap();
        let stable = stable_transcript_read(&db, "opening-snapshot-retry", |db, id, attempt| {
            Box::pin(async move {
                let generation = db
                    .get_conversation(id)
                    .await
                    .map_err(|error| AppError::Internal(error.to_string()))?
                    .transcript_generation;
                db.read_continuation_opening_at_snapshot(
                    id,
                    generation,
                    if attempt == 1 { Some(1) } else { None },
                )
                .await
                .map_err(|error| match error {
                    crate::db::DbError::TranscriptSnapshotChanged => {
                        AppError::TranscriptSnapshotChanged
                    }
                    error => AppError::Internal(error.to_string()),
                })?;
                Ok(attempt)
            })
        })
        .await
        .unwrap();
        assert_eq!(stable.attempts, 2);
        assert_eq!(stable.value, 2);
    }

    #[tokio::test]
    async fn stable_stream_read_keeps_latest_selection_after_none_generation_race() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("stream-none-race", "none-race", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        for idx in 1..=2 {
            state
                .db
                .add_message(
                    &format!("stream-none-race-msg-{idx}"),
                    "stream-none-race",
                    &crate::db::MessageContent::user(format!("m{idx}")),
                    None,
                    None,
                )
                .await
                .expect("add message");
        }
        let query = StreamConversationQuery {
            after_event_sequence: Some(2),
            after_sequence: None,
            transcript_generation: Some(1),
            open_id: None,
        };

        bump_generation_after_next_stable_read_value("stream-none-race");
        let stable =
            stable_transcript_read(state.runtime.db(), "stream-none-race", |db, id, attempt| {
                let query = query.clone();
                Box::pin(async move {
                    let (_, selection, messages, _, _) = read_stream_init_messages_with_tail(
                        db,
                        id,
                        &query,
                        true,
                        attempt,
                        get_stream_last_sequence_id(db, id).await,
                    )
                    .await?;
                    Ok((selection, messages))
                })
            })
            .await
            .expect("stable stream read");

        let (selection, messages) = stable.value;
        assert_eq!(stable.attempts, 2);
        assert_eq!(stable.conversation.transcript_generation, 2);
        assert_eq!(selection, StreamDbMessageSelection::Latest);
        assert_eq!(
            messages.iter().map(|m| m.sequence_id).collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[tokio::test]
    async fn latest_stream_selection_is_bounded_to_newest_messages() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("stream-bounded-latest", "bounded", "/tmp", true, None, None)
            .await
            .expect("create conversation");
        for idx in 1..=DEFAULT_MESSAGE_HISTORY_LIMIT + 7 {
            state
                .db
                .add_message(
                    &format!("stream-bounded-latest-{idx}"),
                    "stream-bounded-latest",
                    &crate::db::MessageContent::user(format!("m{idx}")),
                    None,
                    None,
                )
                .await
                .expect("add message");
        }

        let (last_sequence_id, selection, messages, server_message_tail, coverage) =
            read_stream_init_messages_with_tail(
                state.runtime.db(),
                "stream-bounded-latest",
                &StreamConversationQuery::default(),
                false,
                1,
                get_stream_last_sequence_id(state.runtime.db(), "stream-bounded-latest").await,
            )
            .await
            .expect("bounded stream read");

        assert_eq!(last_sequence_id, DEFAULT_MESSAGE_HISTORY_LIMIT + 7);
        assert_eq!(selection, StreamDbMessageSelection::Latest);
        assert_eq!(server_message_tail, Some(DEFAULT_MESSAGE_HISTORY_LIMIT + 7));
        assert_eq!(coverage, crate::runtime::TranscriptCoverage::Tail);
        assert_eq!(
            messages.len(),
            usize::try_from(DEFAULT_MESSAGE_HISTORY_LIMIT).unwrap()
        );
        assert_eq!(messages.first().map(|message| message.sequence_id), Some(8));
        assert_eq!(
            messages.last().map(|message| message.sequence_id),
            Some(DEFAULT_MESSAGE_HISTORY_LIMIT + 7)
        );
    }

    #[tokio::test]
    async fn stream_init_tail_read_failure_aborts_before_db_message_selection() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation(
                "stream-tail-read-fails",
                "tail-read-fails",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create conversation");
        state
            .db
            .add_message(
                "stream-tail-read-fails-msg-1",
                "stream-tail-read-fails",
                &crate::db::MessageContent::user("m1"),
                None,
                None,
            )
            .await
            .expect("add message");

        let result = read_stream_init_messages_with_tail(
            state.runtime.db(),
            "stream-tail-read-fails",
            &StreamConversationQuery {
                after_event_sequence: Some(1),
                after_sequence: None,
                transcript_generation: Some(1),
                open_id: None,
            },
            true,
            1,
            Err(stream_last_sequence_read_failed(
                "stream-tail-read-fails",
                "fault-injected tail read failure",
            )),
        )
        .await;

        match result {
            Err(AppError::TypedInternal {
                message,
                error_type,
            }) => {
                assert_eq!(error_type, STREAM_LAST_SEQUENCE_READ_FAILED);
                assert!(message.contains("fault-injected tail read failure"));
            }
            other => panic!("expected typed stream tail failure, got {other:?}"),
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn single_conversation_response_includes_cached_pr_for_primary_work_scope_association() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().join("repo");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(&cwd).expect("cwd");
        std::fs::create_dir_all(&worktree).expect("worktree");
        let state = make_test_state().await;
        let mode = crate::db::ConvMode::Work {
            branch_name: crate::db::NonEmptyString::new("task-36002".to_string()).unwrap(),
            worktree_path: crate::db::NonEmptyString::new(worktree.to_string_lossy().to_string())
                .unwrap(),
            base_branch: crate::db::NonEmptyString::new("main".to_string()).unwrap(),
            task_id: crate::db::NonEmptyString::new("36002".to_string()).unwrap(),
            task_title: crate::db::NonEmptyString::new("Seed PR badge".to_string()).unwrap(),
        };
        state
            .db
            .create_conversation_with_project(
                "c-cached-pr",
                "cached-pr",
                cwd.to_str().unwrap(),
                true,
                None,
                None,
                None,
                &mode,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create conversation");
        let work_scope_id = state
            .db
            .get_conversation("c-cached-pr")
            .await
            .expect("conversation")
            .attached_work_scope_id
            .expect("work scope id");
        state
            .db
            .upsert_work_scope_pr_observations(
                &work_scope_id,
                &[crate::db::WorkScopePrObservation {
                    repo_owner: "example".to_string(),
                    repo_name: "repo".to_string(),
                    pr_number: 44,
                    title: "Cached PR".to_string(),
                    url: "https://github.com/example/repo/pull/44".to_string(),
                    state: "OPEN".to_string(),
                    draft: false,
                    display_state: phoenix_core::domain::pr_display_state::PrDisplayState::Open,
                    base: "main".to_string(),
                    head: "task-36002".to_string(),
                    github_updated_at: Some("2026-01-01T00:00:00Z".to_string()),
                }],
            )
            .await
            .expect("upsert pr association");

        let conv = state
            .db
            .get_conversation("c-cached-pr")
            .await
            .expect("conversation");
        let enriched = enrich_conversation_with_seed(&state, &conv, true)
            .await
            .expect("enriched conversation");
        let init_cached_pr = enriched.cached_pr.expect("init cached_pr");
        assert_eq!(init_cached_pr.number, 44);

        let token = state
            .db
            .create_share_token("c-cached-pr")
            .await
            .expect("share token");
        let Json(shared_response) = get_shared_conversation(State(state.clone()), Path(token))
            .await
            .expect("shared conversation");
        assert!(
            shared_response.conversation.get("cached_pr").is_none(),
            "share payload must not expose private PR metadata"
        );

        let Json(response) = get_conversation(
            State(state),
            Path("c-cached-pr".to_string()),
            Query(GetConversationQuery {
                after_sequence: None,
            }),
        )
        .await
        .expect("get conversation");

        let cached_pr = response.conversation.get("cached_pr").expect("cached_pr");
        assert_eq!(cached_pr["number"], serde_json::json!(44));
        assert_eq!(cached_pr["title"], serde_json::json!("Cached PR"));
        assert_eq!(
            cached_pr["url"],
            serde_json::json!("https://github.com/example/repo/pull/44")
        );
        assert_eq!(cached_pr["display_state"], serde_json::json!("open"));
        assert_eq!(cached_pr["base"], serde_json::json!("main"));
        assert_eq!(cached_pr["head"], serde_json::json!("task-36002"));
    }

    #[tokio::test]
    async fn mcp_oauth_callback_distinguishes_malformed_and_unmatched_without_echoing_input() {
        let state = make_test_state().await;
        for (query, expected) in [
            ("code=private-code&state=private-state", "state mismatch"),
            ("error=private-error&state=private-state", "state mismatch"),
            ("code=private-code", "Invalid callback"),
            ("code=&state=private-state", "Invalid callback"),
            ("code=private-code&state=", "Invalid callback"),
            (
                "code=private-code&error=private-error&state=private-state",
                "Invalid callback",
            ),
            (
                "code=private-code&state=private-state&state=private-other",
                "Invalid callback",
            ),
        ] {
            let uri = format!("/api/mcp/oauth/callback?{query}").parse().unwrap();
            let response = super::mcp_oauth_callback(
                State(state.clone()),
                uri,
                None,
                axum::http::HeaderMap::new(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let body = std::str::from_utf8(&body).unwrap();
            assert!(body.contains(expected));
            assert!(!body.contains("private-"));
        }
    }

    #[tokio::test]
    async fn coordinator_language_is_independent_and_requires_idle_head() {
        use phoenix_core::llm_language::LlmLanguage;
        let state = make_test_state().await;
        assert!(super::get_coordinator_language(State(state.clone()))
            .await
            .is_err());
        let coordinator = state
            .db
            .get_or_create_coordinator(None, LlmLanguage::Caveman)
            .await
            .unwrap();
        let Json(initial) = super::get_coordinator_language(State(state.clone()))
            .await
            .unwrap();
        assert_eq!(initial.language, "caveman");
        let global = state.db.get_default_llm_language().await.unwrap();
        let Json(saved) = super::update_coordinator_language(
            State(state.clone()),
            Json(super::LlmLanguageSettingRequest {
                language: "adhd".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(saved.language, "adhd");
        assert_eq!(
            state
                .db
                .get_conversation(&coordinator.id)
                .await
                .unwrap()
                .llm_language,
            LlmLanguage::Adhd
        );
        assert_eq!(state.db.get_default_llm_language().await.unwrap(), global);
        let Json(prompt) =
            super::get_system_prompt(State(state.clone()), Path(coordinator.id.clone()))
                .await
                .unwrap();
        assert!(prompt.system_prompt.contains(
            phoenix_core::llm_language::response_style_guidance(LlmLanguage::Adhd)
        ));
        assert!(super::update_coordinator_language(
            State(state.clone()),
            Json(super::LlmLanguageSettingRequest {
                language: "unknown".into()
            })
        )
        .await
        .is_err());
        state
            .db
            .update_conversation_state(&coordinator.id, &ConvState::LlmRequesting { attempt: 1 })
            .await
            .unwrap();
        let refused = super::update_coordinator_language(
            State(state.clone()),
            Json(super::LlmLanguageSettingRequest {
                language: "caveman".into(),
            }),
        )
        .await;
        assert!(matches!(refused, Err(AppError::Conflict(_))));
        assert_eq!(
            state
                .db
                .get_conversation(&coordinator.id)
                .await
                .unwrap()
                .llm_language,
            LlmLanguage::Adhd
        );
        assert!(!state
            .db
            .set_idle_coordinator_language("missing", LlmLanguage::Caveman)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn coordinator_language_save_recreates_warm_runtime() {
        use phoenix_core::llm_language::LlmLanguage;
        let state = make_test_state().await;
        let home = tempfile::tempdir().unwrap();
        state
            .db
            .initialize_coordinator_work_scope(home.path().to_str().unwrap())
            .await
            .unwrap();
        let coordinator = state
            .db
            .get_or_create_coordinator(None, LlmLanguage::Caveman)
            .await
            .unwrap();
        let before = state.runtime.get_or_create(&coordinator.id).await.unwrap();
        let Json(saved) = super::update_coordinator_language(
            State(state.clone()),
            Json(super::LlmLanguageSettingRequest {
                language: "adhd".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(saved.language, "adhd");
        assert!(state
            .runtime
            .try_get_handle(&coordinator.id)
            .await
            .is_none());
        let after = state.runtime.get_or_create(&coordinator.id).await.unwrap();
        assert!(!before.event_tx.same_channel(&after.event_tx));
        assert_eq!(after.state_rx.borrow().phase, ConvState::Idle);
        assert!(state
            .db
            .get_messages(&coordinator.id)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn coordinator_cannot_be_deleted() {
        let state = make_test_state().await;
        let coordinator = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .expect("coordinator");

        assert!(super::discard_unfinished_creation(
            State(state.clone()),
            Path(coordinator.id.clone())
        )
        .await
        .is_err());
        let preserved = state
            .db
            .get_conversation(&coordinator.id)
            .await
            .expect("Coordinator history must remain durable");
        assert!(!preserved.archived);
        assert!(state
            .db
            .is_coordinator_conversation(&coordinator.id)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn coordinator_cached_pr_summary_is_absent() {
        let state = make_test_state().await;
        let coordinator = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .expect("coordinator");

        assert!(
            super::cached_pr_summary_for_conversation(&state, &coordinator)
                .await
                .expect("cached PR lookup")
                .is_none()
        );
    }

    #[tokio::test]
    async fn work_scope_inventory_empty_scope_returns_empty_inventory() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-empty", "empty", "/tmp", true, None, None)
            .await
            .expect("conversation");
        let conv = state
            .db
            .get_conversation("conv-empty")
            .await
            .expect("conversation");
        let scope =
            crate::work_scope::ResourceScopeKey::Work(conv.attached_work_scope_id.expect("scope"));
        let Json(inv) = super::get_work_scope_inventory(
            State(state),
            Path(scope.stable_key()),
            Query(super::WorkScopeActorQuery {
                conversation_id: "conv-empty".into(),
            }),
        )
        .await
        .expect("inventory");
        assert_eq!(inv.scope_key, scope.stable_key());
        assert!(inv.bash.is_empty());
        assert!(inv.tmux.is_none());
        assert!(inv.browser.is_none());
    }

    #[tokio::test]
    async fn work_scope_load_admits_attached_only_and_current_global_across_scopes() {
        let state = make_test_state().await;
        let first = create_inspector_actor(&state, "load-first", "Load first").await;
        let second = create_inspector_actor(&state, "load-second", "Load second").await;
        super::load_request_scope(&state, "load-first", Some(&first))
            .await
            .unwrap();
        assert!(matches!(
            super::load_request_scope(&state, "load-first", Some(&second)).await,
            Err(super::AppError::Forbidden(_))
        ));
        assert!(matches!(
            super::load_request_scope(&state, "load-first", None).await,
            Err(super::AppError::Forbidden(_))
        ));
        let global = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        super::load_request_scope(&state, &global.id, Some(&second))
            .await
            .unwrap();
        super::load_request_scope(&state, &global.id, None)
            .await
            .unwrap();
        assert!(matches!(
            super::get_work_scope_load(
                State(state.clone()),
                Path("work:does-not-exist".into()),
                Query(super::WorkScopeActorQuery {
                    conversation_id: global.id.clone()
                }),
            )
            .await,
            Err(super::AppError::NotFound(_))
        ));
        let Json(empty) = super::get_work_scope_load(
            State(state.clone()),
            Path(first.stable_key()),
            Query(super::WorkScopeActorQuery {
                conversation_id: "load-first".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(empty.memory_bytes, Some(0));
        assert!(empty.cpu_one_minute.sampled_seconds.abs() < f64::EPSILON);
        assert_eq!(empty.live_jobs, 0);
        assert_eq!(empty.cpu_cores_latest, Some(0.0));
        assert_eq!(
            serde_json::to_value(&empty).unwrap()["measurement_basis"],
            "live_tracked_bash_groups"
        );
        let Json(all) = super::get_all_work_scope_load(
            State(state),
            Query(super::WorkScopeActorQuery {
                conversation_id: global.id,
            }),
        )
        .await
        .unwrap();
        assert!(all
            .iter()
            .any(|summary| summary.scope_key == first.stable_key()));
        assert!(all
            .iter()
            .any(|summary| summary.scope_key == second.stable_key()));
    }

    #[tokio::test]
    async fn work_scope_load_http_routes_enforce_actor_authority() {
        use tower::ServiceExt;
        let state = make_test_state().await;
        let first = create_inspector_actor(&state, "http-load-first", "Load first").await;
        let second = create_inspector_actor(&state, "http-load-second", "Load second").await;
        let global = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        let router = super::create_router(state);
        for (path, expected) in [
            (
                format!(
                    "/api/work-scope/{}/load?conversation_id=http-load-first",
                    first.stable_key()
                ),
                StatusCode::OK,
            ),
            (
                format!(
                    "/api/work-scope/{}/load?conversation_id=http-load-first",
                    second.stable_key()
                ),
                StatusCode::FORBIDDEN,
            ),
            (
                "/api/work-scopes/load?conversation_id=http-load-first".into(),
                StatusCode::FORBIDDEN,
            ),
            (
                format!(
                    "/api/work-scope/{}/load?conversation_id={}",
                    second.stable_key(),
                    global.id
                ),
                StatusCode::OK,
            ),
            (
                format!("/api/work-scopes/load?conversation_id={}", global.id),
                StatusCode::OK,
            ),
            (
                "/api/work-scopes/load?conversation_id=unknown".into(),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let response = router
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(&path)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{path}");
        }
    }

    #[tokio::test]
    async fn work_scope_inventory_reports_a_live_bash_handle() {
        use phoenix_core::domain::work_scope_inventory::BashHandleState;
        use phoenix_tools::bash::handle::{Handle, HandleId};
        use phoenix_tools::bash::ring::RING_BUFFER_BYTES;

        let state = make_test_state().await;
        let actor_id = "conv-live";
        let scope = create_inspector_actor(&state, actor_id, "Inventory live").await;

        // Insert a live handle directly into the ResourceScopeKey-keyed registry.
        let handle = Handle::new_live(
            scope.clone(),
            HandleId::new("b-1"),
            "npm run dev".into(),
            Some("dev".into()),
            std::path::PathBuf::from("/tmp"),
            4321,
            1234,
            RING_BUFFER_BYTES,
        );
        state
            .runtime
            .bash_handles()
            .register_existing_handle(&scope, handle)
            .await;

        let Json(inv) = super::get_work_scope_inventory(
            State(state),
            Path(scope.stable_key()),
            Query(super::WorkScopeActorQuery {
                conversation_id: actor_id.into(),
            }),
        )
        .await
        .expect("inventory");

        assert_eq!(inv.bash.len(), 1);
        let h = &inv.bash[0];
        assert_eq!(h.handle_id, "b-1");
        assert_eq!(h.label.as_deref(), Some("dev"));
        assert_eq!(h.state, BashHandleState::Running);
        assert_eq!(h.pid, Some(1234));
        assert_eq!(h.pgid, Some(4321));
        assert!(h.duration_ms.is_none());
    }

    #[tokio::test]
    async fn work_scope_inventory_rejects_malformed_key() {
        let state = make_test_state().await;
        let err = super::get_work_scope_inventory(
            State(state),
            Path("bogus-no-namespace".into()),
            Query(super::WorkScopeActorQuery {
                conversation_id: "unused".into(),
            }),
        )
        .await
        .expect_err("malformed key must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn stop_conversation_browser_session_rejects_missing_conversation() {
        let state = make_test_state().await;
        let err = super::stop_conversation_browser_session(
            State(state),
            Path("missing-conversation".into()),
        )
        .await
        .expect_err("missing conversation must be rejected");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn stop_work_scope_browser_session_rejects_malformed_key() {
        let state = make_test_state().await;
        let err = super::stop_work_scope_browser_session(
            State(state),
            Path("bogus-no-namespace".into()),
            Query(super::WorkScopeActorQuery {
                conversation_id: "unused".into(),
            }),
        )
        .await
        .expect_err("malformed key must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn stop_work_scope_browser_session_absent_session_is_successful_noop() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-no-browser", "empty", "/tmp", true, None, None)
            .await
            .expect("conversation");
        let conv = state
            .db
            .get_conversation("conv-no-browser")
            .await
            .expect("conversation");
        let scope =
            crate::work_scope::ResourceScopeKey::Work(conv.attached_work_scope_id.expect("scope"));

        let Json(resp) = super::stop_work_scope_browser_session(
            State(state.clone()),
            Path(scope.stable_key()),
            Query(super::WorkScopeActorQuery {
                conversation_id: "conv-no-browser".into(),
            }),
        )
        .await
        .expect("absent browser stop should succeed");

        assert!(resp.success);
        assert!(!state.runtime.browser_sessions().is_active(&scope).await);
    }

    // ----------------------------------------------------------------
    // Process inspector endpoint (specs/process-inspector/ REQ-PINSP-*)
    // ----------------------------------------------------------------

    async fn create_inspector_actor(
        state: &AppState,
        actor_id: &str,
        title: &str,
    ) -> crate::work_scope::ResourceScopeKey {
        let mode = crate::db::ConvMode::Work {
            branch_name: crate::db::NonEmptyString::new(actor_id.to_string()).unwrap(),
            worktree_path: crate::db::NonEmptyString::new("/tmp".to_string()).unwrap(),
            base_branch: crate::db::NonEmptyString::new("main".to_string()).unwrap(),
            task_id: crate::db::NonEmptyString::new(actor_id.to_string()).unwrap(),
            task_title: crate::db::NonEmptyString::new(title.to_string()).unwrap(),
        };
        let actor = state
            .db
            .create_conversation_with_project(
                actor_id,
                actor_id,
                "/tmp",
                true,
                None,
                None,
                None,
                &mode,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create actor conversation");
        crate::work_scope::ResourceScopeKey::Work(
            actor.attached_work_scope_id.expect("actor work scope"),
        )
    }

    /// REQ-PINSP-001/002/003/004: a live handle's inspection reports identity
    /// and state, an output window (with the appended line), and — on the host
    /// platform — a non-null resource sample. The handle wraps a REAL spawned
    /// child in its own process group so the macOS `proc_listpgrppids` /
    /// `proc_pid_rusage` (and Linux `/proc`) reads find live members.
    #[cfg(unix)]
    #[tokio::test]
    // `pid` and `pgid` are the canonical Unix process/process-group names.
    #[allow(clippy::similar_names)]
    async fn inspect_live_handle_reports_state_output_and_resources() {
        use phoenix_core::domain::work_scope_inventory::BashHandleState;
        use phoenix_tools::bash::handle::{Handle, HandleId, HandleState};
        use phoenix_tools::bash::ring::RING_BUFFER_BYTES;
        use std::os::unix::process::CommandExt as _;
        use std::process::Stdio;

        let state = make_test_state().await;
        let actor_id = "conv-inspect-live";
        let scope = create_inspector_actor(&state, actor_id, "Inspect live").await;

        // Spawn a real, long-lived child as its own process-group leader so the
        // sampler has a live group to read. setpgid(0,0) makes pgid == pid.
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            cmd.pre_exec(|| {
                if libc::setpgid(0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn().expect("spawn sleep");
        let pid = child.id();
        #[allow(clippy::cast_possible_wrap)]
        let pgid = pid as i32;

        let handle = Handle::new_live(
            scope.clone(),
            HandleId::new("b-1"),
            "sleep 30".into(),
            Some("sleeper".into()),
            std::path::PathBuf::from("/tmp"),
            pgid,
            pid,
            RING_BUFFER_BYTES,
        );
        // Seed the ring with a line so the output window is non-empty.
        if let HandleState::Live(live) = handle.state().await.as_ref() {
            live.ring.lock().await.append(b"hello from inspector\n");
        }
        state
            .runtime
            .bash_handles()
            .register_existing_handle(&scope, handle)
            .await;

        let Json(inspection) = super::inspect_bash_handle(
            State(state),
            Path("b-1".to_string()),
            Query(super::InspectQuery {
                conversation_id: actor_id.into(),
                since: None,
            }),
        )
        .await
        .expect("inspection");

        assert_eq!(inspection.handle_id, "b-1");
        assert_eq!(inspection.label.as_deref(), Some("sleeper"));
        assert_eq!(inspection.state, BashHandleState::Running);
        assert_eq!(inspection.pid, Some(pid));
        assert_eq!(inspection.pgid, Some(pgid));
        assert!(inspection.duration_ms.is_none());
        // Output window carries the seeded line.
        assert!(
            inspection
                .output
                .lines
                .iter()
                .any(|l| l.bytes.contains("hello from inspector")),
            "output window must include the seeded ring line"
        );
        // Resource sample present and populated on the host platform.
        let resources = inspection
            .resources
            .expect("live handle must carry a resource sample");
        assert!(
            resources.process_count.is_some_and(|c| c >= 1),
            "process_count must see the live group: {:?}",
            resources.process_count
        );
        assert!(
            resources.memory_bytes.is_some_and(|m| m > 0),
            "memory_bytes must be a real proportional figure: {:?}",
            resources.memory_bytes
        );
        assert!(
            resources.cpu_pct.is_some(),
            "cpu_pct must be a real (possibly 0.0) sample, not null"
        );

        // Clean up the spawned child.
        unsafe {
            let _ = libc::kill(-pgid, libc::SIGKILL);
        }
        let _ = child.wait();
    }

    /// REQ-PINSP-002/003/004: a terminal handle reports the exit cause and
    /// duration, serves its output from the tombstone tail, and carries NO
    /// resource sample (`resources: None`).
    #[tokio::test]
    async fn inspect_terminal_handle_has_no_resources_and_serves_tombstone_output() {
        use phoenix_core::domain::work_scope_inventory::BashHandleState;
        use phoenix_tools::bash::handle::{FinalCause, Handle, HandleId, HandleState};
        use phoenix_tools::bash::ring::RING_BUFFER_BYTES;

        let state = make_test_state().await;
        let actor_id = "conv-inspect-term";
        let scope = create_inspector_actor(&state, actor_id, "Inspect terminal").await;

        let handle = Handle::new_live(
            scope.clone(),
            HandleId::new("b-1"),
            "echo bye".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            7,
            7,
            RING_BUFFER_BYTES,
        );
        // Seed output, then demote so the tombstone retains the tail.
        if let HandleState::Live(live) = handle.state().await.as_ref() {
            live.ring.lock().await.append(b"final line\n");
        }
        handle
            .transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                std::time::Duration::from_millis(21),
                phoenix_time::SystemTime::now(),
                phoenix_tools::bash::handle::TOMBSTONE_TAIL_LINES,
            )
            .await;
        state
            .runtime
            .bash_handles()
            .register_existing_handle(&scope, handle)
            .await;

        let Json(inspection) = super::inspect_bash_handle(
            State(state),
            Path("b-1".to_string()),
            Query(super::InspectQuery {
                conversation_id: actor_id.into(),
                since: None,
            }),
        )
        .await
        .expect("inspection");

        assert_eq!(inspection.state, BashHandleState::Tombstoned);
        assert_eq!(inspection.exit_code, Some(0));
        assert_eq!(inspection.duration_ms, Some(21));
        assert!(inspection.pid.is_none());
        assert!(inspection.pgid.is_none());
        assert!(
            inspection.resources.is_none(),
            "a terminal handle has no process group — resources must be None"
        );
        assert!(
            inspection
                .output
                .lines
                .iter()
                .any(|l| l.bytes.contains("final line")),
            "tombstone output tail must include the final line"
        );
    }

    #[test]
    fn coordinator_stop_preserves_not_found_and_signaling_failures() {
        let not_found = super::coordinator_stop_error(
            "b-missing",
            phoenix_tools::bash::BashError::HandleNotFound {
                handle_id: "b-missing".into(),
            },
        );
        assert!(matches!(not_found, AppError::NotFound(_)));

        let signaling_failure = super::coordinator_stop_error(
            "b-live",
            phoenix_tools::bash::BashError::SpawnFailed {
                error_message: "pidfd_send_signal failed".into(),
            },
        );
        assert!(
            matches!(signaling_failure, AppError::Internal(message) if message.contains("pidfd_send_signal failed"))
        );
    }

    #[tokio::test]
    async fn coordinator_can_inspect_coordinator_controlled_handle() {
        use phoenix_tools::bash::handle::{FinalCause, Handle, HandleId};
        use phoenix_tools::bash::ring::RING_BUFFER_BYTES;

        let state = make_test_state().await;
        let coordinator = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .expect("coordinator");
        let owner = crate::scope("coordinator-handle-owner");
        let handle = Handle::new_live_for_actor(
            crate::work_scope::ResourceScopeKey::Coordinator,
            HandleId::new("b-coordinator"),
            coordinator.id.clone(),
            crate::work_scope::ResourceAuthority::Restricted,
            "printf coordinator-output".into(),
            None,
            std::path::PathBuf::from("/tmp"),
            7,
            7,
            RING_BUFFER_BYTES,
        );
        handle
            .transition_to_terminal(
                FinalCause::Exited { exit_code: Some(0) },
                std::time::Duration::from_millis(1),
                phoenix_time::SystemTime::now(),
                phoenix_tools::bash::handle::TOMBSTONE_TAIL_LINES,
            )
            .await;
        state
            .runtime
            .bash_handles()
            .register_existing_handle(&owner, handle)
            .await;

        let Json(inspection) = super::inspect_bash_handle(
            State(state),
            Path("b-coordinator".to_string()),
            Query(super::InspectQuery {
                conversation_id: coordinator.id,
                since: None,
            }),
        )
        .await
        .expect("Coordinator-controlled handle must be visible to the Coordinator");

        assert_eq!(inspection.handle_id, "b-coordinator");
    }

    #[tokio::test]
    async fn inspect_unknown_handle_is_not_found() {
        let state = make_test_state().await;
        let scope = crate::scope("conv-inspect-missing");
        // Scope with a table but no such handle.
        let _ = state.runtime.bash_handles().get_or_create(&scope).await;
        let err = super::inspect_bash_handle(
            State(state),
            Path("b-404".to_string()),
            Query(super::InspectQuery {
                conversation_id: "conv-inspect".into(),
                since: None,
            }),
        )
        .await
        .expect_err("unknown handle must be not-found");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    /// REQ-WSUI-007 / REQ-WSUI-008: a work-scope change for a scope with a
    /// live runtime handle broadcasts a `WorkScopeUpdate` carrying the full
    /// refreshed inventory to that conversation's SSE stream. Mirrors
    /// `broadcasts_hard_deleted_event_to_existing_subscribers` — exercises the
    /// bridge's assemble + scope-routed broadcast directly via
    /// `broadcast_work_scope_update`, the path both the bash and browser
    /// signal arms funnel through.
    #[tokio::test]
    async fn work_scope_update_broadcast_carries_inventory_for_live_bash_handle() {
        use phoenix_core::domain::work_scope_inventory::BashHandleState;
        use phoenix_tools::bash::handle::{Handle, HandleId};
        use phoenix_tools::bash::ring::RING_BUFFER_BYTES;

        let state = make_test_state().await;
        let actor_id = "c-ws";
        let scope = create_inspector_actor(&state, actor_id, "Inventory SSE live").await;

        // Insert a live bash handle into the scope's registry table so the
        // assembled inventory has something to report.
        let table = state.runtime.bash_handles().get_or_create(&scope).await;
        table.write().await.insert(Handle::new_live(
            scope.clone(),
            HandleId::new("b-1"),
            "npm run dev".into(),
            Some("dev".into()),
            std::path::PathBuf::from("/tmp"),
            4321,
            1234,
            RING_BUFFER_BYTES,
        ));

        // Force a runtime handle (so a broadcaster exists) and subscribe
        // before the bridge fires.
        let mut rx = state.runtime.subscribe(actor_id).await.expect("subscribe");

        state.runtime.broadcast_work_scope_update(&scope).await;

        let mut saw_update = false;
        while let Ok(event) =
            phoenix_time::timer::timeout(std::time::Duration::from_millis(200), rx.recv()).await
        {
            match event {
                Ok(SseEvent::WorkScopeUpdate { inventory, .. }) => {
                    assert_eq!(inventory.scope_key, scope.stable_key());
                    assert_eq!(inventory.bash.len(), 1);
                    let h = &inventory.bash[0];
                    assert_eq!(h.handle_id, "b-1");
                    assert_eq!(h.label.as_deref(), Some("dev"));
                    assert_eq!(h.state, BashHandleState::Running);
                    assert_eq!(h.pid, Some(1234));
                    saw_update = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(
            saw_update,
            "WorkScopeUpdate SSE event must be broadcast to the scope's conversation"
        );
    }

    #[tokio::test]
    async fn sse_init_db_read_after_replay_snapshot_covers_persist_between_old_reads() {
        let state = make_test_state().await;
        let conv_id = "c-sse-gap";
        state
            .db
            .create_conversation(conv_id, "sse-gap", "/tmp", true, None, None)
            .await
            .expect("create conversation");

        let handle = state.runtime.get_or_create(conv_id).await.expect("handle");
        let mut broadcast_rx = handle.broadcast_tx.subscribe();

        let last_sequence_id_before_persist = state
            .db
            .get_last_sequence_id(conv_id)
            .await
            .expect("initial last seq");
        let (pending_anchor_sequence_id, _, highest_pending_seq, _) =
            handle.broadcast_tx.snapshot_pending();
        let init_seq_before_db_read =
            std::cmp::max(last_sequence_id_before_persist, highest_pending_seq);

        let seq = handle.broadcast_tx.next_seq();
        let msg = state
            .db
            .add_message_with_seq(
                "local-user-1",
                conv_id,
                seq,
                &MessageContent::User(crate::db::UserContent::new("hello")),
                None,
                None,
            )
            .await
            .expect("persist message");
        handle
            .broadcast_tx
            .send_persisted_message(msg.clone())
            .expect("subscribed receiver observes broadcast");

        let messages = state.db.get_messages(conv_id).await.expect("messages");
        let highest_message_seq = messages.iter().map(|m| m.sequence_id).max().unwrap_or(0);
        let init_seq = std::cmp::max(init_seq_before_db_read, highest_message_seq);

        assert_eq!(pending_anchor_sequence_id, 0);
        assert!(
            messages.iter().any(|m| m.message_id == "local-user-1"),
            "DB snapshot is taken after replay snapshot, so the raced persist is durable in init"
        );
        assert_eq!(init_seq, seq);

        let live = broadcast_rx
            .recv()
            .await
            .expect("live message after subscribe");
        match live {
            SseEvent::Message { message, .. } => assert_eq!(message.message_id, msg.message_id),
            other => panic!("expected live message event, got {other:?}"),
        }
    }

    async fn accept_unmaterialized_direct_turn(state: &AppState, conversation_id: &str) {
        use phoenix_core::domain::sm_event::{
            PreparedDirectTurnDelivery, PreparedDirectTurnPayload,
            SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnIdentity,
        };
        use phoenix_workflow::{
            AcceptedDisposition, ClientTurnKey, ConversationAuthority, PreparedTurn, Timestamp,
        };

        let payload = PreparedDirectTurnPayload::from_parts(
            SubmittedDirectTurnIdentity {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                text: "pending".to_string(),
                images: vec![],
                files: vec![],
                message_id: "pending-message".to_string(),
                user_agent: None,
                skill_invocation: None,
                expansion_policy: SubmittedDirectTurnExpansionPolicy::LiteralText,
            },
            PreparedDirectTurnDelivery {
                text: "pending".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![],
                user_agent: None,
                skill_invocation: None,
            },
        );
        let target = ConversationAuthority(conversation_id.to_string());
        let prepared = PreparedTurn::from_exact_payload(
            &target,
            payload.to_exact_bytes().expect("encode prepared payload"),
        );
        state
            .db
            .workflow_repository()
            .accept_authoritative_turn(
                &phoenix_db::workflow::direct_turn::AcceptAuthoritativeTurn {
                    client_key: ClientTurnKey::new("pending-message").expect("client key"),
                    prepared,
                    disposition: AcceptedDisposition::Runtime,
                    accepted_at: Timestamp(1),
                },
            )
            .await
            .established()
            .expect("acceptance durability is established")
            .expect("accept direct turn");
    }

    #[tokio::test]
    async fn stop_route_persists_only_server_proven_ingress_on_unmaterialized_turn() {
        use phoenix_workflow::{
            CancellationSource, ConversationAuthority, TurnLifecycle, TurnTerminal,
        };
        use tower::ServiceExt as _;

        for (password_protected, source) in [
            (false, CancellationSource::OwnerChannelStop),
            (true, CancellationSource::OwnerAuthenticatedStop),
        ] {
            let mut state = make_test_state().await;
            if password_protected {
                state.password = Some(
                    phoenix_core::domain::instance_identity::OwnerPassword::parse(
                        "test-password".into(),
                    )
                    .unwrap(),
                );
            }
            let id = "stop-source";
            state
                .db
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
            accept_unmaterialized_direct_turn(&state, id).await;
            let repo = state.db.workflow_repository();
            let turn = repo
                .load_active_runtime_turn(&ConversationAuthority(id.into()))
                .await
                .unwrap()
                .unwrap();
            let app = create_router(state.clone());
            let request = || {
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/conversations/stop-source/cancel")
            };
            if password_protected {
                let rejected = app
                    .clone()
                    .oneshot(request().body(axum::body::Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
                assert_eq!(
                    repo.load_authoritative_turn(turn.id).await.unwrap(),
                    Some(turn.clone())
                );
            }
            let mut request = request();
            if password_protected {
                request = request.header("authorization", "Bearer test-password");
            }
            let response = app
                .clone()
                .oneshot(request.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let settled = repo
                .load_authoritative_turn(turn.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(settled.generation, turn.generation + 1);
            assert!(matches!(settled.lifecycle, TurnLifecycle::Terminal {
                terminal: TurnTerminal::CancelledWithSource { source: actual }, ..
            } if actual == source));
            let (status, receipt) = stop_receipt_request(&app, id, password_protected).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(receipt["kind"], "explicit_stop");
        }
    }

    struct PendingStopTestLlm(tokio::sync::Notify);

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for PendingStopTestLlm {
        async fn complete(
            &self,
            _request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            self.0.notify_one();
            std::future::pending().await
        }

        #[allow(clippy::unnecessary_literal_bound)]
        fn model_id(&self) -> &str {
            "claude-sonnet-5-5"
        }
    }

    #[derive(Default)]
    struct SuccessorStopTestLlm {
        started: tokio::sync::Notify,
        finish_first: tokio::sync::Notify,
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for SuccessorStopTestLlm {
        async fn complete(
            &self,
            _request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            let call = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.started.notify_one();
            if call != 0 {
                return std::future::pending().await;
            }
            phoenix_time::timer::timeout(
                std::time::Duration::from_secs(60),
                self.finish_first.notified(),
            )
            .await
            .expect("test must release A before it can finish");
            Ok(phoenix_llm::LlmResponse {
                provider_replay: None,
                content: vec![phoenix_llm::ContentBlock::Text {
                    text: "A completed normally".into(),
                }],
                end_turn: true,
                usage: phoenix_llm::Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            })
        }

        #[allow(clippy::unnecessary_literal_bound)]
        fn model_id(&self) -> &str {
            "claude-sonnet-5-5"
        }
    }

    async fn stop_receipt_request(
        app: &Router,
        id: &str,
        authenticated: bool,
    ) -> (StatusCode, serde_json::Value) {
        use tower::ServiceExt as _;

        let mut request = axum::http::Request::builder().uri(format!(
            "/api/conversations/{id}/last-direct-turn-cancellation"
        ));
        if authenticated {
            request = request.header("authorization", "Bearer test-password");
        }
        let response = app
            .clone()
            .oneshot(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        if status == StatusCode::OK {
            assert_eq!(
                response.headers()[axum::http::header::CACHE_CONTROL],
                "no-store"
            );
        }
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // The assertions follow the same admitted occurrence end to end.
    async fn materialized_cancellation_receipt_follows_exact_settlement() {
        use crate::api::ChatExpansionPolicy;
        use crate::state_machine::event::CancelCause;
        use phoenix_workflow::{CancellationSource, ConversationAuthority, Materialization};
        use tower::ServiceExt as _;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("stopped.db");
        let path = path.to_str().unwrap();
        let db = Database::open_migrated_for_test(path).await.unwrap();
        let llm = Arc::new(PendingStopTestLlm(tokio::sync::Notify::new()));
        let mut state = make_test_state_with_db_and_llm(db.clone(), llm.clone());
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse("test-password".into())
                .unwrap(),
        );
        state.runtime.start_sub_agent_handler().await;
        let app = create_router(state.clone());
        let repo = db.workflow_repository();
        state.runtime.start_direct_turn_worker().await.unwrap();
        let timeout = std::time::Duration::from_secs(60);

        for (id, cause, expected_kind) in [
            ("explicit", None, "explicit_stop"),
            (
                "cap",
                Some(CancelCause::RuntimeToolCycleCap),
                "runtime_interruption",
            ),
            ("timeout", Some(CancelCause::Timeout), "unknown"),
        ] {
            let conv = db
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
            db.watch_product_conversation(&conv.product_conversation_id)
                .await
                .unwrap();
            let mut updates = state.runtime.subscribe(id).await.unwrap();
            let mut live_state = state.runtime.subscribe_state(id).await.unwrap();
            let reply = send_chat(
                State(state.clone()),
                Path(id.into()),
                Json(ChatRequest {
                    text: "hold the request open".into(),
                    expansion_policy: ChatExpansionPolicy::ExpandReferences,
                    message_id: uuid::Uuid::new_v4().to_string(),
                    images: vec![],
                    files: vec![],
                    user_agent: None,
                }),
            )
            .await
            .unwrap();
            assert!(reply.0.queued);
            phoenix_time::timer::timeout(timeout, llm.0.notified())
                .await
                .expect("provider must be reached before Stop");
            let turn = repo
                .load_active_runtime_turn(&ConversationAuthority(id.into()))
                .await
                .unwrap()
                .unwrap();
            assert!(!matches!(
                turn.materialization,
                Materialization::Unmaterialized
            ));
            assert_eq!(
                stop_receipt_request(&app, id, true).await,
                (StatusCode::OK, serde_json::Value::Null)
            );

            let stop = |authenticated| {
                let mut request =
                    axum::http::Request::post(format!("/api/conversations/{id}/cancel"));
                if authenticated {
                    request = request.header("authorization", "Bearer test-password");
                }
                app.clone()
                    .oneshot(request.body(axum::body::Body::empty()).unwrap())
            };
            match cause {
                Some(CancelCause::Timeout) => {
                    crate::drive_turn::cancel_timed_out_turn(
                        &state.runtime,
                        &db,
                        id,
                        &mut live_state,
                    )
                    .await
                    .unwrap();
                }
                Some(cause) => {
                    state
                        .runtime
                        .send_event(
                            id,
                            Event::UserCancel {
                                reason: None,
                                cause,
                            },
                        )
                        .await
                        .unwrap();
                }
                None => {
                    assert_eq!(
                        stop(false).await.unwrap().status(),
                        StatusCode::UNAUTHORIZED
                    );
                    assert!(stop_receipt_request(&app, id, true).await.1.is_null());
                    assert_eq!(stop(true).await.unwrap().status(), StatusCode::OK);
                }
            }
            phoenix_time::timer::timeout(timeout, async {
                loop {
                    if matches!(updates.recv().await.unwrap(), SseEvent::AgentDone { .. }) {
                        break;
                    }
                }
            })
            .await
            .expect("the settled cancellation must publish AgentDone");

            let (status, receipt) = stop_receipt_request(&app, id, true).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                receipt,
                serde_json::json!({
                    "kind": expected_kind,
                    "transcript_id": id,
                    "turn_id": turn.id.0.to_string(),
                    "settled_generation": (turn.generation + 1).to_string(),
                })
            );
            assert_eq!(
                stop_receipt_request(&app, id, false).await.0,
                StatusCode::UNAUTHORIZED
            );

            if cause.is_none() {
                drop(
                    phoenix_time::timer::timeout(
                        timeout,
                        live_state.wait_for(|state| matches!(state.phase, ConvState::Idle)),
                    )
                    .await
                    .unwrap()
                    .unwrap(),
                );
                let late = stop(true).await.unwrap();
                assert_eq!(late.status(), StatusCode::OK);
                let body = axum::body::to_bytes(late.into_body(), usize::MAX)
                    .await
                    .unwrap();
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap()["no_op"],
                    true
                );
                let events = db.pending_coordinator_watch_events(10).await.unwrap();
                let [event] = events.as_slice() else {
                    panic!("expected one terminal watch event")
                };
                assert_eq!(event.source_occurrence_id, turn.id.0.to_string());
                assert_eq!(event.source_transcript_id, id);
                assert_eq!(
                    u64::try_from(event.source_generation).unwrap(),
                    turn.generation
                );
                let sql = format!(
                    "SELECT cancellation_source FROM coordinator_watch_events WHERE event_id = '{}'",
                    event.event_id
                );
                let result = db.coordinator_query(&sql).await.unwrap();
                assert_eq!(
                    serde_json::to_value(result.rows).unwrap(),
                    serde_json::json!([[{
                        "type": "text", "value": CancellationSource::OwnerAuthenticatedStop.code(),
                    }]])
                );
                assert!(db
                    .coordinator_query_for(&sql, phoenix_db::CoordinatorQueryAudience::Peer)
                    .await
                    .is_err());
                assert_eq!(stop_receipt_request(&app, id, true).await.1, receipt);

                let share_token = db.create_share_token(id).await.unwrap();
                for (uri, expected, surface) in [
                    (
                        format!("/api/share/{share_token}/conversation"),
                        StatusCode::OK,
                        "shared conversation",
                    ),
                    (
                        format!("/api/share/{share_token}/last-direct-turn-cancellation"),
                        StatusCode::FORBIDDEN,
                        "unavailable share receipt",
                    ),
                    (
                        format!("/api/conversations/{id}/last-direct-turn-cancellation"),
                        StatusCode::UNAUTHORIZED,
                        "owner receipt with a share token",
                    ),
                ] {
                    let response = app
                        .clone()
                        .oneshot(
                            axum::http::Request::get(uri)
                                .header("authorization", format!("Bearer {share_token}"))
                                .body(axum::body::Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    assert_eq!(response.status(), expected, "{surface}");
                }

                db.update_conversation_state(
                    id,
                    &ConvState::ContextExhausted {
                        summary: "continue".into(),
                    },
                )
                .await
                .unwrap();
                let crate::db::ContinueOutcome::Created(successor) =
                    db.continue_conversation(id).await.unwrap()
                else {
                    panic!("expected persisted continuation");
                };
                let reopened = Database::open(path).await.unwrap();
                let mut reopened = make_test_state_with_db(reopened);
                reopened.password.clone_from(&state.password);
                let reopened_app = create_router(reopened);
                assert_eq!(
                    stop_receipt_request(&reopened_app, &successor.id, true)
                        .await
                        .1,
                    receipt
                );
            }
        }
    }

    #[tokio::test]
    async fn delayed_transcript_only_stop_targets_the_currently_active_successor() {
        exercise_delayed_stop(false).await;
    }

    #[tokio::test]
    async fn delayed_bound_stop_cannot_cancel_the_currently_active_successor() {
        exercise_delayed_stop(true).await;
    }

    #[tokio::test]
    async fn rendered_stop_reaches_only_its_execution() {
        use phoenix_workflow::{ConversationAuthority, TurnLifecycle, TurnTerminal};

        if std::env::var("PHOENIX_CHECK_RENDERED_STOP").as_deref() != Ok("1") {
            return;
        }
        assert!(
            !matches!(
                std::env::var("PHOENIX_SKIP_BROWSER_TESTS").as_deref(),
                Ok("1" | "true")
            ),
            "explicitly enabled rendered Stop fixture cannot skip Chromium"
        );
        let chromium = std::env::var_os("PHOENIX_CHROME_EXECUTABLE")
            .expect("rendered Stop fixture requires PHOENIX_CHROME_EXECUTABLE");
        let dir = tempfile::tempdir().unwrap();
        let db =
            Database::open_migrated_for_test(dir.path().join("browser-stop.db").to_str().unwrap())
                .await
                .unwrap();
        let llm = Arc::new(SuccessorStopTestLlm::default());
        let mut state = make_test_state_with_db_and_llm(db.clone(), llm.clone());
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse("test-password".into())
                .unwrap(),
        );
        let id = "rendered-exact-stop";
        db.create_conversation(id, id, dir.path().to_str().unwrap(), true, None, None)
            .await
            .unwrap();
        let ember = db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();
        state.runtime.start_sub_agent_handler().await;
        state.runtime.start_direct_turn_worker().await.unwrap();
        let runtime = state.runtime.clone();
        let repo = db.workflow_repository();
        let app = create_router(state).route(
            "/api/__test/release-first-stop-turn",
            axum::routing::post(move || async move {
                let mut updates = runtime.subscribe(id).await.unwrap();
                let first = repo
                    .load_active_runtime_turn(&ConversationAuthority(id.into()))
                    .await
                    .unwrap()
                    .unwrap();
                llm.finish_first.notify_one();
                while !matches!(updates.recv().await.unwrap(), SseEvent::AgentDone { .. }) {}
                let completed = repo
                    .load_authoritative_turn(first.id)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    completed.lifecycle,
                    TurnLifecycle::Terminal {
                        terminal: TurnTerminal::Completed,
                        ..
                    }
                ));
                StatusCode::NO_CONTENT
            }),
        );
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
        let ui = std::env::current_dir().unwrap().join("../../ui");
        let result = phoenix_time::timer::timeout(
            std::time::Duration::from_secs(150),
            tokio::process::Command::new("node")
                .current_dir(ui)
                .arg("scripts/check-exact-stop.mjs")
                .arg(address.port().to_string())
                .arg(id)
                .arg(ember.id)
                .arg(chromium)
                .kill_on_drop(true)
                .status(),
        )
        .await;
        server.abort();
        assert!(result
            .expect("browser fixture timed out")
            .unwrap()
            .success());
        assert_rendered_stop_settlement(&db, id).await;
    }

    async fn assert_rendered_stop_settlement(db: &Database, id: &str) {
        use std::io::Write as _;

        let receipt = db
            .workflow_repository()
            .last_direct_turn_cancellation(id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt.source,
            Some(phoenix_workflow::CancellationSource::OwnerAuthenticatedStop)
        );
        // Write past libtest's capture into the hosted per-test evidence log.
        writeln!(
            std::io::stderr(),
            "rendered Stop verified: stale request was a no-op and matching owner Stop settled durably; ordinary and Ember load/update/reconnect did not request or render cancellation history"
        )
        .unwrap();
    }

    #[allow(clippy::too_many_lines)] // Keep both ordinary admissions and the delayed HTTP Stop in one fixture.
    async fn exercise_delayed_stop(bind_occurrence: bool) {
        use phoenix_workflow::{ConversationAuthority, TurnLifecycle, TurnTerminal};
        use tower::ServiceExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("successor-stop.db");
        let db = Database::open_migrated_for_test(path.to_str().unwrap())
            .await
            .unwrap();
        let llm = Arc::new(SuccessorStopTestLlm::default());
        let mut state = make_test_state_with_db_and_llm(db.clone(), llm.clone());
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse("test-password".into())
                .unwrap(),
        );
        let id = "delayed-stop";
        db.create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        let mut updates = state.runtime.subscribe(id).await.unwrap();
        state.runtime.start_sub_agent_handler().await;
        state.runtime.start_direct_turn_worker().await.unwrap();
        let app = create_router(state.clone());
        let repo = db.workflow_repository();
        let authority = ConversationAuthority(id.into());
        let bound = std::time::Duration::from_secs(60);
        let admit = |text: &'static str| {
            app.clone().oneshot(
                axum::http::Request::post(format!("/api/conversations/{id}/chat"))
                    .header("authorization", "Bearer test-password")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::json!({
                            "text": text,
                            "message_id": uuid::Uuid::new_v4().to_string(),
                            "expansion_policy": "literal_text",
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
        };
        let mut wait_for_done = async || loop {
            if matches!(updates.recv().await.unwrap(), SseEvent::AgentDone { .. }) {
                break;
            }
        };

        assert_eq!(admit("A").await.unwrap().status(), StatusCode::OK);
        phoenix_time::timer::timeout(bound, llm.started.notified())
            .await
            .expect("A must reach the provider");
        let a = repo
            .load_active_runtime_turn(&authority)
            .await
            .unwrap()
            .unwrap();
        let read_init_stop = async || {
            let response = app
                .clone()
                .oneshot(
                    axum::http::Request::get(format!("/api/conversations/{id}/stream"))
                        .header("authorization", "Bearer test-password")
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let frames = phoenix_time::timer::timeout(
                bound,
                super::conversation_cwd_validation_tests::sse_frames(response, 1),
            )
            .await
            .expect("owner stream init");
            assert_eq!(frames[0].0, "init");
            frames[0].1["conversation"]["state"]["stop_occurrence"]
                .as_str()
                .expect("cancellable owner phase carries the occurrence")
                .to_owned()
        };
        let bound_stop = |occurrence: String| {
            serde_json::json!({ "expected_occurrence": occurrence }).to_string()
        };
        let stop_request = |body: Option<String>| {
            let request = axum::http::Request::post(format!("/api/conversations/{id}/cancel"))
                .header("authorization", "Bearer test-password");
            match body {
                Some(body) => request
                    .header("content-type", super::EXACT_STOP_CONTENT_TYPE)
                    .body(axum::body::Body::from(body)),
                None => request.body(axum::body::Body::empty()),
            }
            .unwrap()
        };
        let delayed_stop = if bind_occurrence {
            let occurrence = read_init_stop().await;
            assert_eq!(occurrence, format!("{}:{}", a.id.0, a.generation));
            stop_request(Some(bound_stop(occurrence)))
        } else {
            stop_request(None)
        };

        llm.finish_first.notify_one();
        phoenix_time::timer::timeout(bound, wait_for_done())
            .await
            .expect("A must finish before admitting B");
        let completed = repo.load_authoritative_turn(a.id).await.unwrap().unwrap();
        assert!(matches!(
            completed.lifecycle,
            TurnLifecycle::Terminal {
                terminal: TurnTerminal::Completed,
                ..
            }
        ));
        assert_eq!(admit("B").await.unwrap().status(), StatusCode::OK);
        phoenix_time::timer::timeout(bound, llm.started.notified())
            .await
            .expect("B must reach the provider in the same transcript");
        let b = repo
            .load_active_runtime_turn(&authority)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(
            stop_receipt_request(&app, id, true).await,
            (StatusCode::OK, serde_json::Value::Null)
        );

        let read_stop = async |request: axum::http::Request<axum::body::Body>| {
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()
        };
        let delayed = read_stop(delayed_stop).await;
        assert_eq!(delayed["ok"], true);
        if bind_occurrence {
            assert_eq!(delayed["no_op"], true);
            for invalid in ["", "{}", r#"{"expected_occurrence":"bad"}"#] {
                let response = app
                    .clone()
                    .oneshot(stop_request(Some(invalid.into())))
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            }
            assert_eq!(
                repo.load_active_runtime_turn(&authority).await.unwrap(),
                Some(b.clone())
            );
            assert_eq!(
                stop_receipt_request(&app, id, true).await,
                (StatusCode::OK, serde_json::Value::Null)
            );
            let occurrence = read_init_stop().await;
            assert_eq!(occurrence, format!("{}:{}", b.id.0, b.generation));
            let share = db.create_share_token(id).await.unwrap();
            let shared_stream = app
                .clone()
                .oneshot(
                    axum::http::Request::get(format!("/api/share/{share}/events"))
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(shared_stream.status(), StatusCode::OK);
            let frames = phoenix_time::timer::timeout(
                bound,
                super::conversation_cwd_validation_tests::sse_frames(shared_stream, 1),
            )
            .await
            .expect("shared stream init");
            assert_eq!(frames[0].0, "init");
            let shared_state = frames[0].1["conversation"]["state"].as_object().unwrap();
            assert!(!shared_state.contains_key("stop_occurrence"));

            let mut unauthorized = stop_request(Some(bound_stop(occurrence.clone())));
            unauthorized.headers_mut().insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {share}").parse().unwrap(),
            );
            assert_eq!(
                app.clone().oneshot(unauthorized).await.unwrap().status(),
                StatusCode::UNAUTHORIZED,
            );
            assert_eq!(
                repo.load_active_runtime_turn(&authority).await.unwrap(),
                Some(b.clone()),
            );
            let stop = read_stop(stop_request(Some(bound_stop(occurrence)))).await;
            assert_eq!(stop["ok"], true);
            assert_ne!(stop["no_op"], true);
        } else {
            assert_ne!(delayed["no_op"], true);
        }
        phoenix_time::timer::timeout(bound, wait_for_done())
            .await
            .expect("the matching or legacy Stop was applied to B");
        assert_eq!(
            stop_receipt_request(&app, id, true).await,
            (
                StatusCode::OK,
                serde_json::json!({
                    "kind": "explicit_stop",
                    "transcript_id": id,
                    "turn_id": b.id.0.to_string(),
                    "settled_generation": (b.generation + 1).to_string(),
                })
            ),
        );
        assert_eq!(
            repo.load_authoritative_turn(a.id).await.unwrap().unwrap(),
            completed
        );
    }

    #[tokio::test]
    async fn admission_endpoints_map_missing_targets_to_not_found() {
        let state = make_test_state().await;

        let cancel_error = cancel_conversation(
            State(state.clone()),
            Path("missing-cancel-target".to_string()),
        )
        .await
        .expect_err("missing cancellation target");
        assert!(matches!(cancel_error, AppError::NotFound(_)));

        let delete_error =
            discard_unfinished_creation(State(state), Path("missing-delete-target".to_string()))
                .await
                .expect_err("missing delete target");
        assert!(matches!(delete_error, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn admission_endpoints_map_storage_failures_to_internal() {
        for operation in ["cancel", "delete"] {
            let state = make_test_state().await;
            let id = format!("storage-error-{operation}-target");
            state
                .db
                .create_conversation(&id, &id, "/tmp", true, None, None)
                .await
                .expect("create target");
            sqlx::query("ALTER TABLE product_conversations RENAME TO broken_product_conversations")
                .execute(state.db.pool())
                .await
                .expect("break admission storage");

            let error = if operation == "cancel" {
                cancel_conversation(State(state), Path(id))
                    .await
                    .expect_err("cancellation storage failure")
            } else {
                discard_unfinished_creation(State(state), Path(id))
                    .await
                    .expect_err("delete storage failure")
            };
            assert!(matches!(error, AppError::Internal(_)));
        }
    }

    #[tokio::test]
    async fn cancel_uses_live_idle_state_over_stale_busy_database_projection() {
        let state = make_test_state().await;
        let conversation_id = "c-stale-busy-projection";
        state
            .db
            .create_conversation(conversation_id, "stale", "/tmp", true, None, None)
            .await
            .expect("create");
        let handle = state
            .runtime
            .get_or_create(conversation_id)
            .await
            .expect("materialize idle runtime");
        assert!(matches!(handle.state_rx.borrow().phase, ConvState::Idle));
        state
            .db
            .update_conversation_state(conversation_id, &ConvState::LlmRequesting { attempt: 0 })
            .await
            .expect("install stale database projection");

        let Json(response) =
            cancel_conversation(State(state.clone()), Path(conversation_id.to_string()))
                .await
                .expect("cancel against live idle runtime");

        assert!(response.ok);
        assert!(response.no_op);
        assert!(matches!(handle.state_rx.borrow().phase, ConvState::Idle));
    }

    #[tokio::test]
    async fn cancel_endpoint_rejects_history_targets_without_side_effects() {
        for (id, expected_error) in [("cancel-history", "target_unavailable")] {
            let state = make_test_state().await;
            state
                .db
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .expect("create");
            let conversation = state.db.get_conversation(id).await.expect("load");
            sqlx::query(
                "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
            )
            .bind(conversation.product_conversation_id.as_str())
            .execute(state.db.pool())
            .await
            .expect("mark history");

            let error = cancel_conversation(State(state.clone()), Path(id.to_string()))
                .await
                .expect_err("lifecycle admission rejects cancellation");
            assert!(matches!(
                error,
                AppError::Conflict(detail) if detail.error_type == expected_error
            ));
            assert!(matches!(
                state
                    .db
                    .get_conversation(id)
                    .await
                    .expect("still present")
                    .state,
                ConvState::Idle
            ));
        }
    }

    #[tokio::test]
    async fn cancel_idle_conversation_terminalizes_unmaterialized_direct_turn() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("c-pending-turn", "pending", "/tmp", true, None, None)
            .await
            .expect("create");
        accept_unmaterialized_direct_turn(&state, "c-pending-turn").await;

        let Json(response) =
            cancel_conversation(State(state.clone()), Path("c-pending-turn".to_string()))
                .await
                .expect("cancel pending direct turn");

        assert!(response.ok);
        assert!(!response.no_op);
        let active = state
            .db
            .workflow_repository()
            .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
                "c-pending-turn".to_string(),
            ))
            .await
            .expect("load active turn");
        assert!(active.is_none());
        assert!(
            state
                .runtime
                .try_get_handle("c-pending-turn")
                .await
                .is_none(),
            "cancelling with no deferred steering must not create an idle runtime"
        );
    }

    #[tokio::test]
    async fn cancelling_unmaterialized_direct_turn_wakes_deferred_steering() {
        let state = make_test_state().await;
        let conversation_id = "c-cancel-direct-wakes-steering";
        state
            .db
            .create_conversation(conversation_id, "pending", "/tmp", true, None, None)
            .await
            .expect("create");
        accept_unmaterialized_direct_turn(&state, conversation_id).await;
        let handle = state
            .runtime
            .get_or_create(conversation_id)
            .await
            .expect("materialize idle runtime");
        let entry = crate::state_machine::event::SteerEntry {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            text: "run after cancellation".to_string(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            message_id: "deferred-steering".to_string(),
            user_agent: None,
            skill_invocation: None,
        };
        state
            .db
            .update_steering_queue(conversation_id, std::slice::from_ref(&entry))
            .await
            .expect("persist steering queue");
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let (_retirement_tx, retirement_rx) = tokio::sync::oneshot::channel();
        handle
            .acknowledged_event_tx
            .send(crate::runtime::AcknowledgedRuntimeRequest::Event(Box::new(
                crate::runtime::AcknowledgedEventRequest {
                    event: Event::SteerMessage {
                        origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                        text: entry.text.clone(),
                        llm_text: entry.llm_text.clone(),
                        images: entry.images.clone(),
                        files: entry.files.clone(),
                        message_id: entry.message_id.clone(),
                        user_agent: entry.user_agent.clone(),
                        skill_invocation: entry.skill_invocation.clone(),
                    },
                    acknowledgement: ack_tx,
                    retirement: retirement_rx,
                },
            )))
            .await
            .expect("notify runtime of queued steering");
        ack_rx
            .await
            .expect("runtime acknowledges steering notification")
            .expect("steering notification defers cleanly");
        assert!(matches!(handle.state_rx.borrow().phase, ConvState::Idle));
        assert_eq!(
            state
                .db
                .get_steering_queue(conversation_id)
                .await
                .expect("load deferred queue")
                .len(),
            1
        );

        let Json(response) =
            cancel_conversation(State(state.clone()), Path(conversation_id.to_string()))
                .await
                .expect("cancel pending direct turn");

        assert!(response.ok);
        assert!(!response.no_op);
        phoenix_time::timer::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let queue_empty = state
                    .db
                    .get_steering_queue(conversation_id)
                    .await
                    .expect("load steering queue")
                    .is_empty();
                let message_persisted = state
                    .db
                    .get_messages(conversation_id)
                    .await
                    .expect("load messages")
                    .iter()
                    .any(|message| message.message_id == entry.message_id);
                if queue_empty && message_persisted {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("deferred steering drains after cancellation");
    }

    #[tokio::test]
    async fn later_idle_cancel_repairs_failed_deferred_steering_wake() {
        let state = make_test_state().await;
        let conversation_id = "c-retry-cancel-wake";
        state
            .db
            .create_conversation(conversation_id, "pending", "/tmp", true, None, None)
            .await
            .expect("create");
        accept_unmaterialized_direct_turn(&state, conversation_id).await;
        let entry = crate::state_machine::event::SteerEntry {
            origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
            text: "survive failed wake".to_string(),
            llm_text: None,
            images: Vec::new(),
            files: Vec::new(),
            message_id: "retry-deferred-steering".to_string(),
            user_agent: None,
            skill_invocation: None,
        };
        state
            .db
            .update_steering_queue(conversation_id, std::slice::from_ref(&entry))
            .await
            .expect("persist steering queue");

        let first_cancellation = cancel_active_direct_turn(&state, conversation_id)
            .await
            .expect("commit direct-turn cancellation");
        assert!(matches!(
            first_cancellation,
            Some(phoenix_workflow::Materialization::Unmaterialized)
        ));
        assert!(
            state
                .runtime
                .try_get_handle(conversation_id)
                .await
                .is_none(),
            "simulated first attempt stopped before waking a runtime"
        );

        let Json(response) =
            cancel_conversation(State(state.clone()), Path(conversation_id.to_string()))
                .await
                .expect("later idle cancellation wakes deferred steering");

        assert!(response.ok);
        assert!(response.no_op, "the direct turn was already terminal");
        phoenix_time::timer::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let queue_empty = !state
                    .db
                    .has_steering_entries(conversation_id)
                    .await
                    .expect("check steering queue");
                let message_persisted = state
                    .db
                    .get_messages(conversation_id)
                    .await
                    .expect("load messages")
                    .iter()
                    .any(|message| message.message_id == entry.message_id);
                if queue_empty && message_persisted {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("later idle cancellation repairs deferred steering wake");
    }

    #[tokio::test]
    async fn cancel_rejects_awaiting_continuation_without_changing_state() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("c-continuation", "continuation", "/tmp", true, None, None)
            .await
            .expect("create");
        state
            .db
            .update_conversation_state(
                "c-continuation",
                &ConvState::AwaitingContinuation {
                    request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                        operation_id: "cancel-test-op".to_string(),
                        rejected_tool_calls: vec![],
                        attempt: 1,
                    },
                },
            )
            .await
            .expect("update state");

        let err = cancel_conversation(State(state.clone()), Path("c-continuation".to_string()))
            .await
            .expect_err("awaiting continuation cancel should be rejected");

        match err {
            AppError::Conflict(detail) => assert_eq!(detail.error_type, "cannot_cancel_state"),
            other => panic!("expected conflict, got {other:?}"),
        }

        let conv = state
            .db
            .get_conversation("c-continuation")
            .await
            .expect("conversation still exists");
        assert!(matches!(
            conv.state,
            ConvState::AwaitingContinuation { request } if request.attempt == 1
        ));
    }

    #[tokio::test]
    async fn cancel_rejects_awaiting_user_response_without_dispatching_invalid_transition() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("c-question", "question", "/tmp", true, None, None)
            .await
            .expect("create");
        state
            .db
            .update_conversation_state(
                "c-question",
                &ConvState::AwaitingUserResponse {
                    ask_message_id: None,
                    questions: vec![],
                    tool_use_id: "tool-question".to_string(),
                    request_authority: crate::state_machine::state::QuestionRequestAuthority::new(),
                },
            )
            .await
            .expect("update state");

        let err = cancel_conversation(State(state.clone()), Path("c-question".to_string()))
            .await
            .expect_err("question response prompt is dismissed through its dedicated endpoint");

        match err {
            AppError::Conflict(detail) => assert_eq!(detail.error_type, "cannot_cancel_state"),
            other => panic!("expected conflict, got {other:?}"),
        }

        let conv = state
            .db
            .get_conversation("c-question")
            .await
            .expect("conversation still exists");
        assert!(matches!(conv.state, ConvState::AwaitingUserResponse { .. }));
    }

    #[tokio::test]
    async fn search_conversation_files_resolves_against_cwd_not_worktree() {
        // File search resolves against the conversation's `cwd` — the same root
        // `message_expander::expand` uses for `@file` references at send time —
        // even for Work-mode conversations that also have a worktree. A
        // worktree-only file must NOT autocomplete, because it would fail to
        // expand.
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().join("repo");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(cwd.join("src")).expect("cwd dirs");
        std::fs::create_dir_all(worktree.join("src")).expect("worktree dirs");
        std::fs::write(cwd.join("src/in_cwd.rs"), "fn in_cwd() {}\n").expect("cwd file");
        std::fs::write(worktree.join("src/in_worktree.rs"), "fn in_worktree() {}\n")
            .expect("worktree file");

        let state = make_test_state().await;
        let mode = crate::db::ConvMode::Work {
            branch_name: crate::db::NonEmptyString::new("task-93001").unwrap(),
            worktree_path: crate::db::NonEmptyString::new(worktree.to_string_lossy().to_string())
                .unwrap(),
            base_branch: crate::db::NonEmptyString::new("main").unwrap(),
            task_id: crate::db::NonEmptyString::new("93001").unwrap(),
            task_title: crate::db::NonEmptyString::new("Restore Cmd P").unwrap(),
        };
        state
            .db
            .create_conversation_with_project(
                "c-file-root",
                "file-root",
                cwd.to_str().unwrap(),
                true,
                None,
                None,
                None,
                &mode,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create");

        // Unfiltered search returns the cwd file and not the worktree-only file.
        let Json(response) = search_conversation_files(
            State(state),
            Path("c-file-root".to_string()),
            Query(FileSearchQuery {
                q: String::new(),
                limit: Some(10),
            }),
        )
        .await
        .expect("search");

        let paths: Vec<_> = response.items.into_iter().map(|item| item.path).collect();
        assert_eq!(paths, vec!["src/in_cwd.rs"]);
    }

    #[tokio::test]
    async fn search_conversation_files_falls_back_to_cwd_for_direct_conversations() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir_all(cwd.join("src")).expect("dirs");
        std::fs::write(cwd.join("src/direct.rs"), "fn direct() {}\n").expect("file");

        let state = make_test_state().await;
        state
            .db
            .create_conversation_with_project(
                "c-direct-root",
                "direct-root",
                cwd.to_str().unwrap(),
                true,
                None,
                None,
                None,
                &crate::db::ConvMode::Direct,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create");

        let Json(response) = search_conversation_files(
            State(state),
            Path("c-direct-root".to_string()),
            Query(FileSearchQuery {
                q: "direct".to_string(),
                limit: Some(10),
            }),
        )
        .await
        .expect("search");

        let paths: Vec<_> = response.items.into_iter().map(|item| item.path).collect();
        assert_eq!(paths, vec!["src/direct.rs"]);
    }

    #[tokio::test]
    async fn search_project_files_walks_an_explicit_directory() {
        // The new-conversation composer searches a raw directory with no
        // conversation in the database.
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir_all(cwd.join("src")).expect("dirs");
        std::fs::write(cwd.join("src/project.rs"), "fn project() {}\n").expect("file");

        let Json(response) = search_project_files(Query(ProjectFileSearchQuery {
            cwd: cwd.to_string_lossy().to_string(),
            q: "project".to_string(),
            limit: Some(10),
        }))
        .await
        .expect("search");

        let paths: Vec<_> = response.items.into_iter().map(|item| item.path).collect();
        assert_eq!(paths, vec!["src/project.rs"]);
    }

    #[tokio::test]
    async fn search_project_files_rejects_missing_directory() {
        let err = search_project_files(Query(ProjectFileSearchQuery {
            cwd: "/nonexistent/phoenix/test/dir".to_string(),
            q: String::new(),
            limit: None,
        }))
        .await
        .expect_err("missing dir rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn search_conversation_code_uses_smart_case_and_line_metadata() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir_all(cwd.join("src")).expect("dirs");
        std::fs::write(
            cwd.join("src/main.rs"),
            "let metricSourceToOriginProduct = 1;\nlet metricsourcetooriginproduct = 2;\n",
        )
        .expect("file");

        let state = make_test_state().await;
        state
            .db
            .create_conversation_with_project(
                "c-code-case",
                "code-case",
                cwd.to_str().unwrap(),
                true,
                None,
                None,
                None,
                &crate::db::ConvMode::Direct,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create");

        let Json(lower) = search_conversation_code(
            State(state.clone()),
            Path("c-code-case".to_string()),
            Query(CodeSearchQuery {
                q: "metricsource".to_string(),
                limit: Some(10),
            }),
        )
        .await
        .expect("lower search");
        assert_eq!(lower.items.len(), 2);
        assert_eq!(lower.items[0].path, "src/main.rs");
        assert_eq!(lower.items[0].line_number, 1);
        assert_eq!(lower.items[0].match_start, 4);
        assert_eq!(lower.items[0].match_end, 16);

        let Json(mixed) = search_conversation_code(
            State(state),
            Path("c-code-case".to_string()),
            Query(CodeSearchQuery {
                q: "metricSource".to_string(),
                limit: Some(10),
            }),
        )
        .await
        .expect("mixed search");
        let lines: Vec<_> = mixed
            .items
            .into_iter()
            .map(|item| item.line_number)
            .collect();
        assert_eq!(lines, vec![1]);
    }

    #[tokio::test]
    async fn search_conversation_code_respects_ignore_git_dir_and_bounds() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().join("repo");
        std::fs::create_dir_all(cwd.join("src")).expect("src dirs");
        std::fs::create_dir_all(cwd.join("ignored")).expect("ignored dirs");
        std::fs::create_dir_all(cwd.join(".git")).expect("git dirs");
        std::fs::write(cwd.join(".gitignore"), "ignored/\n").expect("gitignore");
        std::fs::write(cwd.join("src/a.rs"), "needle one\nneedle two\n").expect("a");
        std::fs::write(cwd.join("src/b.rs"), "needle three\n").expect("b");
        std::fs::write(cwd.join("ignored/hidden.rs"), "needle ignored\n").expect("ignored");
        std::fs::write(cwd.join(".git/config"), "needle git\n").expect("git");
        std::fs::write(cwd.join("src/blob.bin"), b"needle\0binary\n").expect("binary");

        let state = make_test_state().await;
        state
            .db
            .create_conversation_with_project(
                "c-code-ignore",
                "code-ignore",
                cwd.to_str().unwrap(),
                true,
                None,
                None,
                None,
                &crate::db::ConvMode::Direct,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create");

        let Json(response) = search_conversation_code(
            State(state),
            Path("c-code-ignore".to_string()),
            Query(CodeSearchQuery {
                q: "needle".to_string(),
                limit: Some(2),
            }),
        )
        .await
        .expect("search");

        assert_eq!(response.items.len(), 2);
        assert!(response
            .items
            .iter()
            .all(|item| item.path.starts_with("src/")));
        assert!(response
            .items
            .iter()
            .all(|item| item.path != "src/blob.bin"));
    }

    #[tokio::test]
    async fn search_conversation_code_uses_worktree_path_when_present() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cwd = tmp.path().join("repo");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(cwd.join("src")).expect("cwd dirs");
        std::fs::create_dir_all(worktree.join("src")).expect("worktree dirs");
        std::fs::write(cwd.join("src/wrong.rs"), "needle wrong\n").expect("cwd file");
        std::fs::write(worktree.join("src/right.rs"), "needle right\n").expect("worktree file");

        let state = make_test_state().await;
        let mode = crate::db::ConvMode::Work {
            branch_name: crate::db::NonEmptyString::new("task-26001").unwrap(),
            worktree_path: crate::db::NonEmptyString::new(worktree.to_string_lossy().to_string())
                .unwrap(),
            base_branch: crate::db::NonEmptyString::new("main").unwrap(),
            task_id: crate::db::NonEmptyString::new("26001").unwrap(),
            task_title: crate::db::NonEmptyString::new("Code Search").unwrap(),
        };
        state
            .db
            .create_conversation_with_project(
                "c-code-root",
                "code-root",
                cwd.to_str().unwrap(),
                true,
                None,
                None,
                None,
                &mode,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create");

        let Json(response) = search_conversation_code(
            State(state),
            Path("c-code-root".to_string()),
            Query(CodeSearchQuery {
                q: "needle".to_string(),
                limit: Some(10),
            }),
        )
        .await
        .expect("search");

        let paths: Vec<_> = response.items.into_iter().map(|item| item.path).collect();
        assert_eq!(paths, vec!["src/right.rs"]);
    }

    #[tokio::test]
    async fn delete_endpoint_admits_non_ready_creation_cleanup() {
        for (index, state_kind) in [
            ConvState::Provisioning {
                job_id: "job".into(),
                phase: phoenix_core::domain::db_schema::ConversationCreationPhase::Provisioning,
            },
            ConvState::CreationFailed {
                job_id: "job".into(),
                error: "failed".into(),
                error_kind: phoenix_core::domain::db_schema::ErrorKind::ServerError,
            },
            ConvState::CreationCancelled {
                job_id: "job".into(),
            },
        ]
        .into_iter()
        .enumerate()
        {
            let state = make_test_state().await;
            let id = format!("delete-non-ready-{index}");
            state
                .db
                .create_conversation(&id, &id, "/tmp", true, None, None)
                .await
                .expect("create");
            state
                .db
                .insert_conversation_creation_job(&crate::db::InsertConversationCreationJob {
                    id: format!("job-{index}"),
                    conversation_id: id.clone(),
                    message_id: Some(format!("message-{index}")),
                    intent: crate::db::ConversationCreationIntent {
                        access_plan: None,
                        cwd: "/tmp".into(),
                        model: None,
                        effort: None,
                        text: "test creation".into(),
                        expansion_preflighted: false,
                        llm_text: None,
                        skill_invocation: None,
                        message_id: format!("message-{index}"),
                        images: vec![],
                        files: vec![],
                        mode: None,
                        base_branch: None,
                        checkout_ref: None,
                        seed_parent_id: None,
                        seed_label: None,
                        approved_task: None,
                    },
                })
                .await
                .expect("insert creation job");
            let job_status = match state_kind {
                ConvState::CreationFailed { .. } => "failed",
                ConvState::CreationCancelled { .. } => "cancelled",
                _ => "accepted",
            };
            sqlx::query(
                "UPDATE conversation_creation_jobs
                 SET status = ?1,
                     failed_at = CASE WHEN ?1 = 'failed' THEN updated_at ELSE NULL END,
                     error = CASE WHEN ?1 = 'failed' THEN 'failed' ELSE NULL END,
                     cancelled_at = CASE WHEN ?1 = 'cancelled' THEN updated_at ELSE NULL END
                 WHERE conversation_id = ?2",
            )
            .bind(job_status)
            .bind(&id)
            .execute(state.db.pool())
            .await
            .expect("align job status");
            state
                .db
                .update_conversation_state(&id, &state_kind)
                .await
                .expect("set creation state");

            let _ = discard_unfinished_creation(State(state.clone()), Path(id.clone()))
                .await
                .expect("non-ready creation cleanup remains available");
            let shell = state.db.get_conversation(&id).await.expect("reload shell");
            assert!(shell.archived, "deletion-pending shell must be hidden");
            let job_status: String =
                sqlx::query_scalar("SELECT status FROM conversation_creation_jobs WHERE id = ?1")
                    .bind(format!("job-{index}"))
                    .fetch_one(state.db.pool())
                    .await
                    .expect("reload job status");
            assert_eq!(job_status, "deletion_pending");

            let _ = discard_unfinished_creation(State(state.clone()), Path(id.clone()))
                .await
                .expect("a repeated discard is already accepted");
        }
    }

    #[tokio::test]
    async fn delete_endpoint_refuses_open_and_history_conversations() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("delete-open", "delete-open", "/tmp", true, None, None)
            .await
            .expect("create");

        for lifecycle in ["open", "history"] {
            sqlx::query(
                "UPDATE product_conversations SET ordinary_lifecycle = ?1
                 WHERE id = (SELECT product_conversation_id FROM conversations
                             WHERE id = 'delete-open')",
            )
            .bind(lifecycle)
            .execute(state.db.pool())
            .await
            .expect("set lifecycle");
            let error =
                discard_unfinished_creation(State(state.clone()), Path("delete-open".to_string()))
                    .await
                    .expect_err("an established conversation cannot be deleted");
            assert!(matches!(
                error,
                AppError::Conflict(detail) if detail.error_type == "target_unavailable"
            ));
            assert!(state.db.get_conversation("delete-open").await.is_ok());
        }
    }

    /// Build a 2-member chain via raw SQL — same trick as the chains.rs
    /// test helper. The cascade tests only need the linkage; they don't
    /// exercise the `continue_conversation` gating on `context_exhausted`.
    async fn build_chain_for_test(state: &AppState, ids: &[&str]) {
        let root = state
            .db
            .create_conversation(
                ids[0],
                &format!("slug-{}", ids[0]),
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create");
        for pair in ids.windows(2) {
            let predecessor_id = pair[0];
            let id = pair[1];
            let now = phoenix_time::utc_now().to_rfc3339();
            let scope_id = format!("scope-{id}");
            let mut tx = state
                .db
                .pool()
                .begin()
                .await
                .expect("begin continuation fixture");
            sqlx::query("PRAGMA defer_foreign_keys = ON")
                .execute(&mut *tx)
                .await
                .expect("defer fixture foreign keys");
            sqlx::query(
                "INSERT INTO product_continuation_reservations (
                     predecessor_conversation_id, successor_conversation_id, product_conversation_id
                 ) VALUES (?1, ?2, ?3)",
            )
            .bind(predecessor_id)
            .bind(id)
            .bind(root.product_conversation_id.as_str())
            .execute(&mut *tx)
            .await
            .expect("reserve continuation edge");
            sqlx::query("UPDATE conversations SET continued_in_conv_id = ?1 WHERE id = ?2")
                .bind(id)
                .bind(predecessor_id)
                .execute(&mut *tx)
                .await
                .expect("link");
            sqlx::query(
                "INSERT INTO work_scopes (
                     id, authority_kind, environment_kind, cwd, created_at, updated_at
                 ) VALUES (?1, 'restricted_explore', 'unowned_cwd', '/tmp', ?2, ?2)",
            )
            .bind(&scope_id)
            .bind(&now)
            .execute(&mut *tx)
            .await
            .expect("scope");
            sqlx::query(
                "INSERT INTO conversations (
                     id, product_conversation_id, slug, user_initiated, runtime_role,
                     work_scope_id, state_updated_at, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, 1, 'user', ?4, ?5, ?5, ?5)",
            )
            .bind(id)
            .bind(root.product_conversation_id.as_str())
            .bind(format!("slug-{id}"))
            .bind(scope_id)
            .bind(now)
            .execute(&mut *tx)
            .await
            .expect("create");
            sqlx::query(
                "DELETE FROM product_continuation_reservations
                 WHERE predecessor_conversation_id = ?1",
            )
            .bind(predecessor_id)
            .execute(&mut *tx)
            .await
            .expect("consume continuation reservation");
            tx.commit().await.expect("commit continuation fixture");
        }
    }

    #[tokio::test]
    async fn chain_rejects_coordinator_role_in_ordinary_aggregate_before_delete() {
        let state = make_test_state().await;
        build_chain_for_test(&state, &["cc-a", "cc-b"]).await;
        assert!(sqlx::query(
            "UPDATE conversations SET runtime_role = 'coordinator', work_scope_id = NULL WHERE id = 'cc-b'",
        )
        .execute(state.db.pool())
        .await
        .is_err());
        assert!(state.db.get_conversation("cc-a").await.is_ok());
        assert!(state.db.get_conversation("cc-b").await.is_ok());
    }

    #[tokio::test]
    async fn chain_rejects_coordinator_role_in_ordinary_aggregate_before_archive() {
        let state = make_test_state().await;
        build_chain_for_test(&state, &["ca-a", "ca-b"]).await;
        assert!(sqlx::query(
            "UPDATE conversations SET runtime_role = 'coordinator', work_scope_id = NULL WHERE id = 'ca-b'",
        )
        .execute(state.db.pool())
        .await
        .is_err());
        assert!(!state.db.get_conversation("ca-a").await.unwrap().archived);
        assert!(!state.db.get_conversation("ca-b").await.unwrap().archived);
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn chat_only_close_waits_for_a_subordinate_still_being_created() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("chat-close", "chat-close", "/tmp", true, None, None)
            .await
            .expect("create chat-only conversation");
        let scope = root.attached_work_scope_id.as_ref();
        state
            .db
            .create_subagent_conversation(
                "chat-close-subordinate",
                "chat-close-subordinate",
                "/tmp",
                &root.id,
                "test-model",
                &crate::db::ConvMode::Direct,
                root.llm_language,
                scope,
                phoenix_db::SubAgentExecution {
                    connection: "mock",
                    effort: None,
                    persona: None,
                },
            )
            .await
            .expect("create subordinate participant");
        sqlx::query(
            "INSERT INTO conversation_creation_jobs (
                 id, conversation_id, message_id, status, stage, attempt, generation,
                 intent_json, error, accepted_at, provisioning_started_at, completed_at,
                 failed_at, cancelled_at, deletion_requested_at, created_at, updated_at
             ) VALUES (
                 'chat-close-live-job', 'chat-close-subordinate', NULL, 'accepted',
                 'validate_intent', 0, 0, '{}', NULL, '2025-01-01T00:00:00Z',
                 NULL, NULL, NULL, NULL, NULL,
                 '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z'
             )",
        )
        .execute(state.db.pool())
        .await
        .unwrap();

        let first = archive_conversation(State(state.clone()), Path(root.id.clone())).await;
        assert!(
            matches!(&first, Err(AppError::Conflict(detail)) if detail.error_type == "close_blocked" && detail.error.contains("chat-close-subordinate"))
        );
        let product = root.product_conversation_id.clone();
        let lifecycle = |state: AppState| {
            let product = product.clone();
            async move {
                state
                    .db
                    .get_ordinary_product_conversation(&product)
                    .await
                    .unwrap()
                    .product_conversation
                    .ordinary_lifecycle()
            }
        };
        assert_eq!(
            lifecycle(state.clone()).await,
            Some(phoenix_core::domain::product_conversation::OrdinaryProductConversationLifecycle::Open)
        );

        sqlx::query(
            "UPDATE conversation_creation_jobs
             SET status = 'cancelled', cancelled_at = '2025-01-01T00:00:01Z',
                 updated_at = '2025-01-01T00:00:01Z'
             WHERE id = 'chat-close-live-job'",
        )
        .execute(state.db.pool())
        .await
        .unwrap();
        assert!(
            archive_conversation(State(state.clone()), Path(root.id.clone()))
                .await
                .expect("Close succeeds once the subordinate is no longer being created")
                .success
        );
        assert_eq!(
            lifecycle(state.clone()).await,
            Some(phoenix_core::domain::product_conversation::OrdinaryProductConversationLifecycle::History)
        );
    }

    #[tokio::test]
    async fn compatibility_archive_retry_does_not_restart_close_for_history() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation(
                "history-close-retry",
                "history-close-retry",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
        )
        .bind(root.product_conversation_id.as_str())
        .execute(state.db.pool())
        .await
        .unwrap();

        let result = archive_conversation(State(state.clone()), Path(root.id)).await;
        assert!(
            matches!(result, Err(AppError::Conflict(detail)) if detail.error_type == "close_already_history")
        );
    }

    #[tokio::test]
    async fn compatibility_archive_rejects_durable_coordinator() {
        let state = make_test_state().await;
        let coordinator = state
            .db
            .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
            .await
            .unwrap();

        let result = archive_conversation(State(state), Path(coordinator.id)).await;
        assert!(
            matches!(result, Err(AppError::Conflict(detail)) if detail.error_type == "coordinator_lifecycle")
        );
    }

    #[tokio::test]
    async fn archive_is_blocked_while_the_conversation_is_being_created() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation(
                "chat-close-cancel",
                "chat-close-cancel",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create chat-only conversation");
        sqlx::query(
            "INSERT INTO conversation_creation_jobs (
                 id, conversation_id, message_id, status, stage, attempt, generation,
                 intent_json, error, accepted_at, provisioning_started_at, completed_at,
                 failed_at, cancelled_at, deletion_requested_at, created_at, updated_at
             ) VALUES (
                 'chat-close-cancel-job', ?1, NULL, 'accepted', 'validate_intent', 0, 0,
                 '{}', NULL, '2025-01-01T00:00:00Z', NULL, NULL, NULL, NULL, NULL,
                 '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z'
             )",
        )
        .bind(&root.id)
        .execute(state.db.pool())
        .await
        .unwrap();

        let blocked = archive_conversation(State(state.clone()), Path(root.id.clone())).await;
        assert!(
            matches!(blocked, Err(AppError::Conflict(detail)) if detail.error_type == "close_blocked" && detail.error.contains("still being created"))
        );
        assert!(!state.db.get_conversation(&root.id).await.unwrap().archived);
    }

    #[tokio::test]
    async fn archive_chain_handler_completes_one_aggregate_close() {
        let state = make_test_state().await;
        build_chain_for_test(&state, &["ca-a", "ca-b", "ca-c"]).await;
        for id in ["ca-a", "ca-b", "ca-c"] {
            let scope = conversation_scope(&state, id).await;
            let _ = state.runtime.bash_handles().get_or_create(&scope).await;
        }

        let _ = crate::api::chains::archive_chain_handler(
            axum::extract::State(state.clone()),
            axum::extract::Path("ca-a".to_string()),
        )
        .await
        .expect("chain archive");

        let leaf = state.db.get_conversation("ca-c").await.unwrap();
        let aggregate = state
            .db
            .get_ordinary_product_conversation(&leaf.product_conversation_id)
            .await
            .unwrap();
        assert_eq!(
            aggregate.product_conversation.ordinary_lifecycle(),
            Some(phoenix_core::domain::product_conversation::OrdinaryProductConversationLifecycle::History)
        );
        let outcome_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages
             WHERE message_id LIKE 'close-outcome:%'
               AND conversation_id IN ('ca-a', 'ca-b', 'ca-c')",
        )
        .fetch_one(state.db.pool())
        .await
        .unwrap();
        assert_eq!(outcome_count, 1);

        for id in ["ca-a", "ca-b", "ca-c"] {
            let conv = state
                .db
                .get_conversation(id)
                .await
                .unwrap_or_else(|_| panic!("{id} row preserved"));
            assert!(conv.archived, "{id} must be archived");
            let scope = conversation_scope(&state, id).await;
            assert!(
                state
                    .runtime
                    .bash_handles()
                    .owner_handles(&scope)
                    .await
                    .is_empty(),
                "bash registry retained handles for {id}"
            );
            assert!(
                matches!(
                    state.runtime.bash_handles().reserve_spawn(&scope).await,
                    Err(phoenix_tools::bash::BashHandleError::SpawnFenced)
                ),
                "bash registry lost teardown fence for {id}"
            );
        }
    }

    #[tokio::test]
    async fn archive_chain_is_blocked_when_member_busy() {
        let state = make_test_state().await;
        build_chain_for_test(&state, &["cab-a", "cab-b"]).await;
        state
            .db
            .update_conversation_state("cab-b", &ConvState::LlmRequesting { attempt: 0 })
            .await
            .expect("set busy");

        let err = crate::api::chains::archive_chain_handler(
            axum::extract::State(state.clone()),
            axum::extract::Path("cab-a".to_string()),
        )
        .await
        .expect_err("a running member blocks Close");
        match err {
            AppError::Conflict(detail) => assert_eq!(detail.error_type, "close_blocked"),
            other => panic!("expected 409, got {other:?}"),
        }

        for id in ["cab-a", "cab-b"] {
            let conv = state.db.get_conversation(id).await.expect("row preserved");
            assert!(
                !conv.archived,
                "{id} must NOT be archived after refused chain archive"
            );
        }
    }

    /// Create a single Work-mode conversation bound to `worktree`. No
    /// continuation or parent is set here; the caller wires those up as needed. Returns
    /// once the row exists.
    async fn create_workmode_conv_on_worktree(
        state: &AppState,
        id: &str,
        worktree: &std::path::Path,
        branch: &str,
        project_id: &str,
        parent_conversation_id: Option<&str>,
    ) {
        let mode = crate::db::ConvMode::Work {
            branch_name: crate::db::NonEmptyString::new(branch.to_string()).unwrap(),
            worktree_path: crate::db::NonEmptyString::new(worktree.to_string_lossy().to_string())
                .unwrap(),
            base_branch: crate::db::NonEmptyString::new("main").unwrap(),
            task_id: crate::db::NonEmptyString::new("00001").unwrap(),
            task_title: crate::db::NonEmptyString::new("scope-sharing test").unwrap(),
        };
        state
            .db
            .create_conversation_with_project(
                id,
                &format!("slug-{id}"),
                worktree.to_str().unwrap(),
                true,
                parent_conversation_id,
                None,
                Some(project_id),
                &mode,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create conv");
    }

    /// Seed a live bash handle on `scope` so cascade teardown vs preservation
    /// is observable: after a teardown `registry.remove(scope)` returns
    /// `None` (the cascade consumed the table); after preservation it
    /// returns `Some` (the table is left in place).
    async fn seed_live_bash_handle(state: &AppState, scope: &crate::work_scope::ResourceScopeKey) {
        use phoenix_tools::bash::handle::{Handle, HandleId};
        use phoenix_tools::bash::ring::RING_BUFFER_BYTES;

        let table = state.runtime.bash_handles().get_or_create(scope).await;
        let handle = Handle::new_live(
            scope.clone(),
            HandleId::new("b-parent"),
            "npm run dev".into(),
            Some("dev".into()),
            std::path::PathBuf::from("/tmp"),
            4321,
            1234,
            RING_BUFFER_BYTES,
        );
        table.write().await.insert(handle);
    }

    /// REQ-BASH-WS-002: deleting a Work-mode sub-agent that shares its
    /// parent's `ResourceScopeKey` (no continuation of its own) must PRESERVE the
    /// still-live parent's bash handles. The parent has a live runtime
    /// handle and is non-terminal, so it is a live owner of the scope; the
    /// any-live-owner preservation signal keeps the handle table intact.
    ///
    /// Regression guard for the P1 where the continuation-only signal
    /// resolved `inheritor_scope = None` for a sub-agent and SIGKILL'd the
    /// parent's b-* handles.
    #[tokio::test]
    async fn delete_subagent_sharing_parent_scope_preserves_parent_bash() {
        let state = make_test_state().await;

        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree dir");
        let project = state
            .db
            .find_or_create_project(worktree.to_str().unwrap())
            .await
            .expect("project");

        // Parent + sub-agent, both Work-mode on the same worktree → same
        // ResourceScopeKey. Neither has a continuation; the sub-agent points at
        // the parent via parent_conversation_id.
        create_workmode_conv_on_worktree(
            &state,
            "sa-parent",
            &worktree,
            "task-sa",
            &project.id,
            None,
        )
        .await;
        create_workmode_conv_on_worktree(
            &state,
            "sa-child",
            &worktree,
            "task-sa",
            &project.id,
            Some("sa-parent"),
        )
        .await;

        let scope = conversation_scope(&state, "sa-parent").await;
        seed_live_bash_handle(&state, &scope).await;

        // Register a live runtime handle for the parent so it counts as a
        // live owner of the scope during the sub-agent's cascade.
        let _parent_rx = state
            .runtime
            .subscribe("sa-parent")
            .await
            .expect("subscribe");

        // Delete the sub-agent. Its cascade resolves the shared scope; the
        // parent is a live sibling, so the scope is still owned → preserve.
        let conv = state.db.get_conversation("sa-child").await.expect("load");
        run_runtime_resource_cleanup_cascade(
            &state.runtime,
            &conv,
            &std::collections::HashSet::from([conv.id.clone()]),
        )
        .await
        .expect("cleanup");

        assert!(
            !state
                .runtime
                .bash_handles()
                .owner_handles(&scope)
                .await
                .is_empty(),
            "parent's bash handles must survive the sub-agent's deletion"
        );
        assert!(
            state
                .runtime
                .bash_handles()
                .reserve_spawn(&scope)
                .await
                .is_ok(),
            "live parent must keep the shared scope open for new bash spawns"
        );
        assert!(
            state.db.get_conversation("sa-parent").await.is_ok(),
            "parent row must remain"
        );
    }

    /// Counterpart: when the conversation being deleted is the LAST live
    /// conversation on its scope (no continuation, no live sibling), the
    /// cascade must tear the scope down — the deleted conv reads
    /// non-terminal in the DB at cascade time, so excluding it from the
    /// live-owner enumeration is what lets teardown fire.
    #[tokio::test]
    async fn delete_last_live_conv_on_scope_tears_down_bash() {
        let state = make_test_state().await;

        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("worktree");
        std::fs::create_dir_all(&worktree).expect("worktree dir");
        let project = state
            .db
            .find_or_create_project(worktree.to_str().unwrap())
            .await
            .expect("project");

        create_workmode_conv_on_worktree(&state, "solo", &worktree, "task-solo", &project.id, None)
            .await;

        let scope = conversation_scope(&state, "solo").await;
        seed_live_bash_handle(&state, &scope).await;

        // The conversation being deleted is the only live owner. It still
        // reads non-terminal in the DB at cascade time, but it is excluded
        // from the enumeration, so the scope is NOT still owned → tear down.
        let conv = state.db.get_conversation("solo").await.expect("load");
        run_runtime_resource_cleanup_cascade(
            &state.runtime,
            &conv,
            &std::collections::HashSet::from([conv.id.clone()]),
        )
        .await
        .expect("cleanup");

        assert!(
            state
                .runtime
                .bash_handles()
                .owner_handles(&scope)
                .await
                .is_empty(),
            "last-owner delete must drain the scope's bash handles"
        );
        assert!(
            matches!(
                state.runtime.bash_handles().reserve_spawn(&scope).await,
                Err(phoenix_tools::bash::BashHandleError::SpawnFenced)
            ),
            "last-owner delete must preserve the scope's teardown fence"
        );
    }

    /// Build a real git repo + shared worktree with a parent + sub-agent
    /// pair of Work-mode conversations bound to it. The sub-agent points at the
    /// parent via `parent_conversation_id` and shares its durable work scope.
    /// Returns the temp dir (kept alive by the caller), repo root, worktree
    /// path, and branch name.
    async fn build_parent_subagent_on_shared_worktree(
        state: &AppState,
        parent_id: &str,
        child_id: &str,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        std::path::PathBuf,
        String,
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("repo dir");

        crate::git_ops::run_git(&repo, &["init", "--initial-branch=main"]).expect("git init");
        crate::git_ops::run_git(&repo, &["config", "user.email", "test@phoenix"])
            .expect("git config email");
        crate::git_ops::run_git(&repo, &["config", "user.name", "phoenix-test"])
            .expect("git config name");
        crate::git_ops::run_git(&repo, &["commit", "--allow-empty", "-m", "init"])
            .expect("initial commit");

        let branch = format!("task-{parent_id}");
        let worktree = tmp.path().join("worktree");
        crate::git_ops::run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                &branch,
                worktree.to_str().unwrap(),
                "main",
            ],
        )
        .expect("worktree add");

        let project = state
            .db
            .find_or_create_project(repo.to_str().unwrap())
            .await
            .expect("project");

        create_workmode_conv_on_worktree(state, parent_id, &worktree, &branch, &project.id, None)
            .await;
        create_workmode_conv_on_worktree(
            state,
            child_id,
            &worktree,
            &branch,
            &project.id,
            Some(parent_id),
        )
        .await;

        (tmp, repo, worktree, branch)
    }

    /// Terminal cleanup of the last owner of a scope, as at sub-agent end,
    /// keeps the worktree even when the stored mode names it.
    #[tokio::test]
    async fn terminal_cleanup_keeps_a_stored_work_child_worktree() {
        let state = make_test_state().await;
        let (_tmp, _repo, worktree, _branch) =
            build_parent_subagent_on_shared_worktree(&state, "wk-parent", "wk-child").await;
        std::fs::write(worktree.join("uncommitted.txt"), "unsaved work").unwrap();
        let child = state.db.get_conversation("wk-child").await.unwrap();

        super::run_runtime_resource_cleanup_cascade(
            &state.runtime,
            &child,
            &std::collections::HashSet::from(["wk-parent".to_string(), "wk-child".to_string()]),
        )
        .await
        .expect("cleanup");

        assert_eq!(
            std::fs::read_to_string(worktree.join("uncommitted.txt")).unwrap(),
            "unsaved work"
        );
    }

    /// The cleanup cascade fails loud when the sibling-liveness lookup cannot
    /// reach the DB. Proceeding on a fail-closed "assume live" would skip every
    /// resource + worktree teardown while the row is still archived/deleted,
    /// orphaning those resources with no retry — so the cascade refuses and
    /// surfaces the error to the caller, who can retry once the DB is healthy.
    /// The early return precedes all side effects, so refusal leaves no partial
    /// state.
    #[tokio::test]
    async fn cleanup_cascade_fails_loud_when_sibling_liveness_lookup_errors() {
        let state = make_test_state().await;
        let worktree = "/repo/.phoenix/worktrees/cascade-err";
        let mode = crate::db::ConvMode::Work {
            branch_name: crate::db::NonEmptyString::new("task-branch").unwrap(),
            worktree_path: crate::db::NonEmptyString::new(worktree.to_string()).unwrap(),
            base_branch: crate::db::NonEmptyString::new("main").unwrap(),
            task_id: crate::db::NonEmptyString::new("T1").unwrap(),
            task_title: crate::db::NonEmptyString::new("title").unwrap(),
        };
        state
            .db
            .create_conversation_with_project(
                "leaf",
                "leaf",
                worktree,
                false,
                None,
                None,
                None,
                &mode,
                None,
                None,
                None,
                crate::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .expect("create");

        // Capture the conversation before disabling the DB; the cascade takes
        // the row by value and never re-reads it.
        let conv = state.db.get_conversation("leaf").await.expect("get conv");

        // Fault injection: closing the pool makes the work-scope liveness query
        // return a non-NotFound DbError — the exact transient-failure shape the fix
        // must propagate rather than swallow to "assume live".
        state.db.pool().close().await;

        let deleting_conversation_ids = std::collections::HashSet::from([conv.id.clone()]);
        let result =
            run_runtime_resource_cleanup_cascade(&state.runtime, &conv, &deleting_conversation_ids)
                .await;

        assert!(
            matches!(result, Err(AppError::Internal(_))),
            "an unreadable DB during the sibling-liveness lookup must fail the \
             cascade, not silently preserve-and-archive; got {result:?}"
        );
    }
}

#[cfg(test)]
mod regenerate_conversation_name_tests {
    use super::*;
    use crate::chain_qa::ChainQa;
    use crate::db::Database;
    use crate::platform::PlatformCapability;
    use crate::runtime::RuntimeManager;
    use crate::tools::mcp::McpClientManager;
    use async_trait::async_trait;
    use phoenix_core::domain::db_schema::{MessageContent, UserContent};
    use phoenix_llm::{
        ContentBlock, LlmError, LlmRequest, LlmResponse, LlmService, ModelRegistry, Usage,
    };
    use std::sync::Arc;
    use tower::ServiceExt;

    #[derive(Debug)]
    enum StubLlm {
        Ok(&'static str),
        Long,
        Paused {
            started: Arc<tokio::sync::Semaphore>,
            resume: Arc<tokio::sync::Semaphore>,
        },
        Err,
    }

    #[async_trait]
    impl LlmService for StubLlm {
        async fn complete(&self, _r: &LlmRequest) -> Result<LlmResponse, LlmError> {
            let text = match self {
                StubLlm::Ok(text) => (*text).to_string(),
                StubLlm::Long => "Word ".repeat(100),
                StubLlm::Paused { started, resume } => {
                    started.add_permits(1);
                    resume.acquire().await.unwrap().forget();
                    "Stale Generated Name".to_string()
                }
                StubLlm::Err => return Err(LlmError::server_error("temporary outage")),
            };
            Ok(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::text(text)],
                end_turn: true,
                usage: Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            })
        }

        async fn complete_streaming(
            &self,
            r: &LlmRequest,
            _: &tokio::sync::mpsc::Sender<phoenix_llm::TokenChunk>,
        ) -> Result<LlmResponse, LlmError> {
            self.complete(r).await
        }

        #[allow(clippy::unnecessary_literal_bound)]
        fn model_id(&self) -> &str {
            "claude-sonnet-5-5"
        }
    }

    async fn make_test_state(llm_registry: Arc<ModelRegistry>) -> AppState {
        let db = Database::open_in_memory().await.expect("open db");
        let platform = PlatformCapability::None {
            details: "test".into(),
        };
        let mcp_manager = Arc::new(McpClientManager::new());
        let runtime = Arc::new(RuntimeManager::new(
            db.clone(),
            llm_registry.clone(),
            platform.clone(),
            mcp_manager.clone(),
            None,
        ));
        let terminals = runtime.terminals.clone();
        let message_retriever: std::sync::Arc<dyn crate::db::MessageRetriever> =
            std::sync::Arc::new(db.fts_retriever());
        let chain_qa = ChainQa::new(db.clone(), llm_registry.clone(), message_retriever.clone());
        let sessions = super::super::auth::SessionStore::new(db.clone(), String::new());
        AppState {
            slack_gateway_access: crate::slack_gateway::access_gate(),
            runtime,
            llm_registry,
            db,
            platform,
            mcp_manager,
            password: None,
            sessions,
            login_throttle: super::super::auth::LoginThrottle::new(),
            terminals,
            chain_qa,
            message_retriever,
            federation_tls_trust:
                phoenix_core::domain::instance_identity::PeerTlsTrust::PlatformRoots,
            remote_message_admission: Arc::default(),
            codex_login: super::super::codex_login::CodexLoginManager::new(),
            deployment: Arc::new(super::super::deployment::DeploymentConfig::for_tests()),
            runtime_env: Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()),
            discovery: crate::discovery::start(crate::discovery::DiscoveryConfig {
                enabled: false,
                ..crate::discovery::DiscoveryConfig::from_env()
            }),
            resource_monitor: crate::api::resource_monitor::ResourceMonitor::new(),
        }
    }

    async fn seed_conversation(state: &AppState, id: &str, slug: &str) {
        state
            .db
            .create_conversation(id, slug, "/tmp", true, None, None)
            .await
            .expect("create conversation");
    }

    async fn seed_opening(state: &AppState, conv_id: &str, text: &str) {
        state
            .db
            .add_message(
                &format!("msg-{conv_id}"),
                conv_id,
                &MessageContent::User(UserContent::new(text)),
                None,
                None,
            )
            .await
            .expect("add opening message");
    }

    async fn regenerate(
        state: &AppState,
        reference: &str,
    ) -> Result<Json<crate::api::types::ProductConversationListRow>, AppError> {
        crate::api::product_conversations::regenerate_product_conversation_name(
            State(state.clone()),
            Path(reference.to_string()),
        )
        .await
    }

    #[tokio::test]
    async fn canonical_regenerate_name_route_returns_product_conversation_row() {
        let state = make_test_state(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(
            StubLlm::Ok("Route Generated Name"),
        ))))
        .await;
        seed_conversation(&state, "conv-route-name", "initial-name").await;
        seed_opening(&state, "conv-route-name", "name this conversation").await;

        let owner = state
            .db
            .get_conversation("conv-route-name")
            .await
            .unwrap()
            .product_conversation_id;
        let router = create_router(state);
        for reference in [
            "initial-name",
            owner.as_str(),
            "conv-route-name",
            "route-generated-name",
        ] {
            let response = router
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method("POST")
                        .uri(format!(
                            "/api/product-conversations/{reference}/regenerate-name"
                        ))
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            let body: serde_json::Value = serde_json::from_slice(
                &axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(body["canonical_root"]["title"], "Route Generated Name");
            assert_eq!(body["canonical_root"]["slug"], "route-generated-name");
        }
    }

    #[tokio::test]
    async fn removed_name_management_routes_are_not_registered() {
        let state = make_test_state(Arc::new(ModelRegistry::new_empty())).await;
        let router = create_router(state).route_layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().insert(
                    "x-test-registered-route",
                    axum::http::HeaderValue::from_static("present"),
                );
                response
            },
        ));
        let registered = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/api/product-conversations/unknown")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(registered.headers().contains_key("x-test-registered-route"));
        for (method, uri) in [
            ("POST", "/api/conversations/old/rename"),
            ("POST", "/api/conversations/old/regenerate-name"),
            ("PATCH", "/api/chains/old/name"),
            ("POST", "/api/chains/old/regenerate-name"),
        ] {
            let response = router
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(r#"{"name":"ignored"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(
                !response.headers().contains_key("x-test-registered-route"),
                "obsolete route was registered: {method} {uri}"
            );
        }
        // Clients read 404 here as "already deleted" and drop their copy.
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("DELETE")
                    .uri("/api/chains/old")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::METHOD_NOT_ALLOWED
        );
    }

    #[tokio::test]
    async fn canonical_naming_preserves_validation_and_history_conflicts() {
        let state = make_test_state(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(
            StubLlm::Ok("Generated Name"),
        ))))
        .await;
        seed_conversation(&state, "history-name", "retained-history-name").await;
        seed_opening(&state, "history-name", "opening").await;
        let before = state.db.get_conversation("history-name").await.unwrap();
        let router = create_router(state.clone());
        let invalid = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("PATCH")
                    .uri("/api/product-conversations/history-name/title")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(r#"{"title":"  "}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid.status(), axum::http::StatusCode::BAD_REQUEST);
        sqlx::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
        )
        .bind(before.product_conversation_id.as_str())
        .execute(state.db.pool())
        .await
        .unwrap();
        for (method, suffix, body) in [
            ("PATCH", "title", r#"{"title":"Changed Name"}"#),
            ("POST", "regenerate-name", ""),
        ] {
            let response = router
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(format!(
                            "/api/product-conversations/{}/{suffix}",
                            before.product_conversation_id
                        ))
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
        }
        let after = state.db.get_conversation("history-name").await.unwrap();
        assert_eq!((after.title, after.slug), (before.title, before.slug));
    }

    #[tokio::test]
    async fn canonical_generation_rejects_invalid_output_without_name_or_route_changes() {
        for llm in [StubLlm::Long, StubLlm::Ok("\u{0007}"), StubLlm::Ok("")] {
            let state =
                make_test_state(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(llm)))).await;
            seed_conversation(&state, "invalid-generated", "retained-name").await;
            seed_opening(&state, "invalid-generated", "opening").await;
            let before = state
                .db
                .get_conversation("invalid-generated")
                .await
                .unwrap();
            assert!(regenerate(&state, "retained-name").await.is_err());
            let after = state
                .db
                .get_conversation("invalid-generated")
                .await
                .unwrap();
            assert_eq!(after.title, before.title);
            assert_eq!(after.slug, before.slug);
        }
    }

    #[tokio::test]
    async fn canonical_generation_pins_owner_and_rejects_aba_after_slug_reassignment() {
        let started = Arc::new(tokio::sync::Semaphore::new(0));
        let resume = Arc::new(tokio::sync::Semaphore::new(0));
        let state = make_test_state(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(
            StubLlm::Paused {
                started: started.clone(),
                resume: resume.clone(),
            },
        ))))
        .await;
        seed_conversation(&state, "generated-owner", "original-name").await;
        seed_opening(&state, "generated-owner", "opening").await;
        state
            .db
            .set_ordinary_product_conversation_title("generated-owner", "Original Name")
            .await
            .unwrap();
        let generating_state = state.clone();
        let generation =
            tokio::spawn(async move { regenerate(&generating_state, "original-name").await });
        phoenix_time::timer::timeout(std::time::Duration::from_secs(2), started.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
        state
            .db
            .set_ordinary_product_conversation_title("generated-owner", "Interim Name")
            .await
            .unwrap();
        seed_conversation(&state, "other-owner", "original-name").await;
        state
            .db
            .set_ordinary_product_conversation_title("generated-owner", "Original Name")
            .await
            .unwrap();
        let before = state.db.get_conversation("generated-owner").await.unwrap();
        let other_before = state.db.get_conversation("other-owner").await.unwrap();
        resume.add_permits(1);
        assert!(generation.await.unwrap().is_err());
        let after = state.db.get_conversation("generated-owner").await.unwrap();
        let other_after = state.db.get_conversation("other-owner").await.unwrap();
        assert_eq!((after.title, after.slug), (before.title, before.slug));
        assert_eq!(
            (other_after.title, other_after.slug),
            (other_before.title, other_before.slug)
        );
    }

    #[tokio::test]
    async fn successful_generation_renames_with_existing_slug_rules() {
        let state = make_test_state(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(
            StubLlm::Ok("Useful Auth Fix"),
        ))))
        .await;
        seed_conversation(&state, "conv-ok", "deterministic-conv-ok").await;
        seed_opening(
            &state,
            "conv-ok",
            "fix authentication retry after quota errors",
        )
        .await;

        let Json(response) = regenerate(&state, "conv-ok").await.expect("regenerate");
        assert_eq!(
            response.canonical_root.slug.as_deref(),
            Some("useful-auth-fix")
        );
        assert!(!response.product_conversation_id.is_empty());
        assert!(matches!(
            response.presentation,
            crate::api::types::ProductConversationPresentationView::State { .. }
        ));
        let reloaded = state.db.get_conversation("conv-ok").await.expect("reload");
        assert_eq!(reloaded.slug.as_deref(), Some("useful-auth-fix"));
    }

    #[tokio::test]
    async fn missing_opening_leaves_slug_unchanged() {
        let state = make_test_state(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(
            StubLlm::Ok("Useful Name"),
        ))))
        .await;
        seed_conversation(&state, "conv-empty", "deterministic-conv-empty").await;

        assert!(regenerate(&state, "conv-empty").await.is_err());
        let reloaded = state
            .db
            .get_conversation("conv-empty")
            .await
            .expect("reload");
        assert_eq!(reloaded.slug.as_deref(), Some("deterministic-conv-empty"));
    }

    #[tokio::test]
    async fn llm_failure_leaves_slug_unchanged() {
        let state = make_test_state(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(
            StubLlm::Err,
        ))))
        .await;
        seed_conversation(&state, "conv-fail", "deterministic-conv-fail").await;
        seed_opening(&state, "conv-fail", "rename this later").await;

        assert!(regenerate(&state, "conv-fail").await.is_err());
        let reloaded = state
            .db
            .get_conversation("conv-fail")
            .await
            .expect("reload");
        assert_eq!(reloaded.slug.as_deref(), Some("deterministic-conv-fail"));
    }

    #[tokio::test]
    async fn duplicate_generated_name_allocates_projection_and_preserves_prose() {
        let state = make_test_state(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(
            StubLlm::Ok("Taken Slug"),
        ))))
        .await;
        seed_conversation(&state, "conv-taken", "taken-slug").await;
        seed_conversation(&state, "conv-rename", "deterministic-conv-rename").await;
        seed_opening(&state, "conv-rename", "rename this later").await;

        let Json(response) = regenerate(&state, "conv-rename").await.expect("regenerate");
        assert_eq!(
            response.canonical_root.slug.as_deref(),
            Some("taken-slug-2")
        );
        assert_eq!(response.canonical_root.title.as_deref(), Some("Taken Slug"));
        let reloaded = state
            .db
            .get_conversation("conv-rename")
            .await
            .expect("reload");
        assert_eq!(reloaded.slug.as_deref(), Some("taken-slug-2"));
        assert_eq!(reloaded.title.as_deref(), Some("Taken Slug"));
    }

    #[tokio::test]
    async fn missing_cheap_model_leaves_slug_unchanged() {
        let state = make_test_state(Arc::new(ModelRegistry::new_empty())).await;
        seed_conversation(&state, "conv-nomodel", "deterministic-conv-nomodel").await;
        seed_opening(&state, "conv-nomodel", "rename this later").await;

        assert!(regenerate(&state, "conv-nomodel").await.is_err());
        let reloaded = state
            .db
            .get_conversation("conv-nomodel")
            .await
            .expect("reload");
        assert_eq!(reloaded.slug.as_deref(), Some("deterministic-conv-nomodel"));
    }
}

/// Task 02713: `upgrade_conversation_model` must accept the change from
/// `Idle` and `Error`, and reject it while an operation is in flight.
/// Exercises the real axum handler end to end against an in-memory DB.
#[cfg(test)]
mod upgrade_model_state_guard_tests {
    use super::*;
    use crate::chain_qa::ChainQa;
    use crate::db::Database;
    use crate::platform::PlatformCapability;
    use crate::runtime::RuntimeManager;
    use crate::state_machine::ConvState;
    use crate::tools::mcp::McpClientManager;
    use async_trait::async_trait;
    use phoenix_llm::{
        ContentBlock, LlmError, LlmRequest, LlmResponse, LlmService, ModelRegistry, Usage,
    };
    use std::sync::Arc;

    #[derive(Debug)]
    struct StubLlm;
    #[async_trait]
    impl LlmService for StubLlm {
        async fn complete(&self, _r: &LlmRequest) -> Result<LlmResponse, LlmError> {
            Ok(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::text("stub")],
                end_turn: true,
                usage: Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            })
        }
        async fn complete_streaming(
            &self,
            r: &LlmRequest,
            _: &tokio::sync::mpsc::Sender<phoenix_llm::TokenChunk>,
        ) -> Result<LlmResponse, LlmError> {
            self.complete(r).await
        }
        #[allow(clippy::unnecessary_literal_bound)]
        fn model_id(&self) -> &str {
            "claude-sonnet-5-5"
        }
    }

    async fn make_test_state() -> AppState {
        make_test_state_with_registry(Arc::new(ModelRegistry::for_test_with_sonnet(Arc::new(
            StubLlm,
        ))))
        .await
    }

    async fn make_test_state_with_registry(llm_registry: Arc<ModelRegistry>) -> AppState {
        let db = Database::open_in_memory().await.expect("open db");
        let platform = PlatformCapability::None {
            details: "test".into(),
        };
        let mcp_manager = Arc::new(McpClientManager::new());
        let runtime = Arc::new(RuntimeManager::new(
            db.clone(),
            llm_registry.clone(),
            platform.clone(),
            mcp_manager.clone(),
            None,
        ));
        let terminals = runtime.terminals.clone();
        let message_retriever: std::sync::Arc<dyn crate::db::MessageRetriever> =
            std::sync::Arc::new(db.fts_retriever());
        let chain_qa = ChainQa::new(db.clone(), llm_registry.clone(), message_retriever.clone());
        let sessions = super::super::auth::SessionStore::new(db.clone(), String::new());
        AppState {
            slack_gateway_access: crate::slack_gateway::access_gate(),
            runtime,
            llm_registry,
            db,
            platform,
            mcp_manager,
            password: None,
            sessions,
            login_throttle: super::super::auth::LoginThrottle::new(),
            terminals,
            chain_qa,
            message_retriever,
            federation_tls_trust:
                phoenix_core::domain::instance_identity::PeerTlsTrust::PlatformRoots,
            remote_message_admission: Arc::default(),
            codex_login: super::super::codex_login::CodexLoginManager::new(),
            deployment: Arc::new(super::super::deployment::DeploymentConfig::for_tests()),
            runtime_env: Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()),
            discovery: crate::discovery::start(crate::discovery::DiscoveryConfig {
                enabled: false,
                ..crate::discovery::DiscoveryConfig::from_env()
            }),
            resource_monitor: crate::api::resource_monitor::ResourceMonitor::new(),
        }
    }

    #[derive(Debug)]
    struct CapturingLlm {
        model: &'static str,
        requests: Arc<std::sync::Mutex<Vec<(String, u32)>>>,
    }

    #[async_trait]
    impl LlmService for CapturingLlm {
        async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
            if request.telemetry.is_some() {
                self.requests
                    .lock()
                    .unwrap()
                    .push((self.model.to_owned(), request.max_tokens));
            }
            StubLlm.complete(request).await
        }
        fn model_id(&self) -> &str {
            self.model
        }
    }

    async fn ordinary_turn(state: &AppState, id: &str, message_id: &str, text: &str) {
        use tower::ServiceExt as _;
        let mut events = state.runtime.conversation_broadcaster(id).await.subscribe();
        let response = create_router(state.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/conversations/{id}/chat"))
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::json!({
                            "text":text,"message_id":message_id,"expansion_policy":"literal_text"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let settled = phoenix_time::timer::timeout(std::time::Duration::from_secs(30), async {
            let mut requesting = false;
            loop {
                match events.recv().await.unwrap() {
                    crate::runtime::SseEvent::StateChange {
                        state:
                            ConvState::LlmRequesting { .. } | ConvState::SeededLlmRequesting { .. },
                        ..
                    } => requesting = true,
                    crate::runtime::SseEvent::StateChange {
                        state: ConvState::Idle,
                        ..
                    } if requesting => break,
                    crate::runtime::SseEvent::ConversationBecameTerminal { .. } => break,
                    _ => {}
                }
            }
        })
        .await;
        assert!(
            settled.is_ok(),
            "ordinary request {message_id} did not settle: {:?}",
            state.db.get_conversation(id).await.unwrap().state
        );
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one real model-switch and pressure lifecycle
    async fn accepted_model_switch_recreates_ordinary_request_limits_and_preserves_pressure_input()
    {
        use sqlx::Row as _;
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let models = [
            ("claude-opus-5-5", 200_000, 16_000),
            ("claude-sonnet-5-5", 64_000, 8_000),
        ];
        let registry = ModelRegistry::for_test_with_model_limits(
            models
                .iter()
                .map(|&(id, context, output)| {
                    (
                        id,
                        Arc::new(CapturingLlm {
                            model: id,
                            requests: requests.clone(),
                        }) as Arc<dyn LlmService>,
                        context,
                        output,
                    )
                })
                .collect(),
        );
        let state = make_test_state_with_registry(Arc::new(registry)).await;
        state.runtime.start_sub_agent_handler().await;
        state.runtime.start_direct_turn_worker().await.unwrap();
        let id = "model-switch-dispatch";
        seed(&state, id).await;
        for (index, (model, context, output)) in [models[0], models[1], models[0], models[0]]
            .into_iter()
            .enumerate()
        {
            if index > 0 {
                upgrade(&state, id, model).await.unwrap();
            }
            ordinary_turn(
                &state,
                id,
                &format!("small-{index}"),
                "Keep the correction and unfinished work.",
            )
            .await;
            let plans = sqlx::query("SELECT plan_id,model,context_window_tokens,output_reservation_tokens,outcome,prefix_comparison FROM request_capacity_plans WHERE conversation_id=? AND kind='ordinary' ORDER BY rowid")
                .bind(id).fetch_all(state.db.pool()).await.unwrap();
            assert_eq!(plans.len(), index + 1);
            let plan = &plans[index];
            assert_eq!(plan.get::<String, _>("model"), model);
            assert_eq!(
                plan.get::<i64, _>("context_window_tokens"),
                i64::try_from(context).unwrap()
            );
            assert_eq!(
                plan.get::<i64, _>("output_reservation_tokens"),
                i64::from(output)
            );
            assert_eq!(plan.get::<String, _>("outcome"), "ready");
            assert_eq!(requests.lock().unwrap()[index], (model.to_owned(), output));
            assert_eq!(plan.get::<String, _>("prefix_comparison"), "unknown");
            let causes: Vec<String> = sqlx::query_scalar(
                "SELECT cause FROM request_prefix_change_causes WHERE plan_id=? AND cause='model_route_switch'",
            ).bind(plan.get::<String, _>("plan_id")).fetch_all(state.db.pool()).await.unwrap();
            assert_eq!(causes.len(), usize::from(index == 1 || index == 2));
        }
        upgrade(&state, id, models[1].0).await.unwrap();
        let pressure_input =
            "preserve this original correction and unresolved obligation ".repeat(4_000);
        ordinary_turn(&state, id, "downgrade-pressure", &pressure_input).await;
        assert_eq!(
            requests.lock().unwrap().len(),
            5,
            "ordinary overflow must enter one real summary request"
        );
        let plan = sqlx::query("SELECT model,context_window_tokens,output_reservation_tokens,outcome FROM request_capacity_plans WHERE conversation_id=? AND kind='ordinary' ORDER BY rowid DESC LIMIT 1")
            .bind(id).fetch_one(state.db.pool()).await.unwrap();
        assert_eq!(plan.get::<String, _>("model"), models[1].0);
        assert_eq!(plan.get::<i64, _>("context_window_tokens"), 64_000);
        assert_eq!(plan.get::<i64, _>("output_reservation_tokens"), 8_000);
        assert_eq!(plan.get::<String, _>("outcome"), "needs_compaction");
        let summary_plan = sqlx::query("SELECT model,context_window_tokens,output_reservation_tokens,outcome FROM request_capacity_plans WHERE conversation_id=? AND kind='compaction' ORDER BY rowid DESC LIMIT 1")
            .bind(id).fetch_one(state.db.pool()).await.unwrap();
        assert_eq!(summary_plan.get::<String, _>("model"), models[1].0);
        assert_eq!(summary_plan.get::<i64, _>("context_window_tokens"), 64_000);
        assert_eq!(
            summary_plan.get::<i64, _>("output_reservation_tokens"),
            8_000
        );
        assert_eq!(summary_plan.get::<String, _>("outcome"), "ready");
        assert_eq!(requests.lock().unwrap()[4], (models[1].0.to_owned(), 8_000));
        let messages = state.db.get_messages(id).await.unwrap();
        assert!(
            messages.iter().any(|message| matches!(
                &message.content,
                crate::db::MessageContent::User(user) if user.text == pressure_input
            )),
            "the accepted original input must remain in the transcript"
        );
        assert!(matches!(
            state.db.get_conversation(id).await.unwrap().state,
            ConvState::ContextExhausted { summary } if summary == "stub"
        ));
        state.runtime.begin_process_shutdown();
        state.runtime.drain_process_shutdown().await;
    }

    async fn upgrade(state: &AppState, id: &str, model: &str) -> Result<(), AppError> {
        upgrade_via(state, id, model, None).await
    }

    async fn upgrade_via(
        state: &AppState,
        id: &str,
        model: &str,
        access_plan: Option<&str>,
    ) -> Result<(), AppError> {
        upgrade_conversation_model(
            State(state.clone()),
            Path(id.to_string()),
            Json(UpgradeModelRequest {
                model: model.to_string(),
                effort: crate::api::types::EffortUpdate::Reset,
                service_tier: None,
                access_plan: access_plan.map(str::to_owned),
            }),
        )
        .await
        .map(|_| ())
    }

    async fn seed(state: &AppState, id: &str) {
        state
            .db
            .create_conversation(id, "test", "/tmp", true, None, None)
            .await
            .expect("create");
        // Start from a non-default model so a successful switch is observable.
        state
            .db
            .update_conversation_model_and_effort(
                id,
                "claude-opus-5-5",
                None,
                phoenix_core::domain::llm_types::ServiceTier::Standard,
                "anthropic",
            )
            .await
            .expect("seed model");
    }

    const TWO_PLAN_ACCESS: &str = r#"
[access.alpha]
auth = { kind = "env", var = "ALPHA_KEY" }
endpoints = { openai_responses = "https://127.0.0.1:9/v1/responses" }

[access.beta]
auth = { kind = "env", var = "BETA_KEY" }
endpoints = { openai_responses = "https://127.0.0.1:9/v1/responses" }

[access.claude]
auth = { kind = "env", var = "CLAUDE_KEY" }
endpoints = { anthropic = "https://127.0.0.1:9/v1/messages" }

[routing]
default = ["alpha", "beta", "claude"]
"#;
    const GPT: &str = "gpt-6.2-sol";

    async fn two_plan_state() -> AppState {
        let registry = ModelRegistry::for_test_declared(
            TWO_PLAN_ACCESS,
            &[("ALPHA_KEY", "a"), ("BETA_KEY", "b"), ("CLAUDE_KEY", "c")],
        );
        assert_eq!(
            registry
                .plans_for_model(GPT)
                .iter()
                .map(phoenix_llm::AccessPlanName::as_str)
                .collect::<Vec<_>>(),
            ["alpha", "beta"]
        );
        make_test_state_with_registry(Arc::new(registry)).await
    }

    async fn seed_plan(state: &AppState, id: &str, model: &str, plan: &str) {
        state
            .db
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .expect("create");
        state
            .db
            .update_conversation_model_and_effort(
                id,
                model,
                None,
                phoenix_core::domain::llm_types::ServiceTier::Standard,
                plan,
            )
            .await
            .expect("seed plan");
    }

    async fn plan_of(state: &AppState, id: &str) -> Option<String> {
        state.db.get_conversation_access_plan(id).await.unwrap()
    }

    #[tokio::test]
    async fn models_response_lists_access_plans_and_per_model_routes() {
        let state = two_plan_state().await;
        let Json(response) = list_models(State(state.clone())).await;
        let body = serde_json::to_value(&response).unwrap();
        let plans: Vec<&str> = body["access_plans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|plan| plan["name"].as_str().unwrap())
            .collect();
        assert_eq!(plans, ["alpha", "beta", "claude"]);
        let alpha = &body["access_plans"][0];
        assert_eq!(alpha["auth_kind"], "env");
        assert_eq!(alpha["credential_status"], "valid");
        assert!(alpha["unavailable_reason"].is_null());
        assert!(alpha["listing_status"].is_string());
        assert_eq!(body["credential_status"], "valid");

        let gpt = body["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|model| model["id"] == GPT)
            .expect("gpt listed");
        assert_eq!(gpt["default_access_plan"], "alpha");
        let routes: Vec<&str> = gpt["access_plans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|route| route["plan"].as_str().unwrap())
            .collect();
        assert_eq!(routes, ["alpha", "beta"]);
        let default_route = &gpt["access_plans"][0];
        assert_eq!(gpt["context_window"], default_route["context_window"]);
        assert_eq!(
            gpt["effort_capabilities"],
            default_route["effort_capabilities"]
        );
        assert_eq!(
            gpt["service_tier_capabilities"],
            default_route["service_tier_capabilities"]
        );
    }

    const TWO_HELPER_ACCESS: &str = r#"
[access.one]
auth = { kind = "helper", command = "echo one", ttl_ms = 3600000, header = "bearer" }
endpoints = { openai_responses = "https://127.0.0.1:9/v1/responses" }

[access.two]
auth = { kind = "helper", command = "echo two", ttl_ms = 3600000, header = "bearer" }
endpoints = { openai_responses = "https://127.0.0.1:9/v1/responses" }

[access.plain]
auth = { kind = "env", var = "PLAIN_KEY" }
endpoints = { anthropic = "https://127.0.0.1:9/v1/messages" }

[routing]
default = ["one", "two", "plain"]
"#;

    #[tokio::test]
    async fn credential_helper_run_selects_the_plan_helper() {
        let registry = Arc::new(ModelRegistry::for_test_declared(
            TWO_HELPER_ACCESS,
            &[("PLAIN_KEY", "p")],
        ));
        assert_eq!(registry.unique_credential_helpers().len(), 2);
        let two = select_credential_helper(&registry, Some("two")).expect("two has a helper");
        assert!(Arc::ptr_eq(
            &two,
            &registry.credential_helper_for_plan("two").unwrap()
        ));
        assert!(!Arc::ptr_eq(
            &two,
            &registry.credential_helper_for_plan("one").unwrap()
        ));
        let Err(plain) = select_credential_helper(&registry, Some("plain")) else {
            panic!("env plan has no helper");
        };
        assert_eq!(plain.status(), axum::http::StatusCode::BAD_REQUEST);

        let state = make_test_state_with_registry(registry).await;
        let ambiguous = run_credential_helper(
            State(state.clone()),
            Query(CredentialHelperQuery { plan: None }),
        )
        .await
        .into_response();
        assert_eq!(ambiguous.status(), axum::http::StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(ambiguous.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&body).contains("pass ?plan=<name>"));

        let Json(models) = list_models(State(state)).await;
        let body = serde_json::to_value(&models).unwrap();
        assert_eq!(body["credential_status"], "required");
        assert_eq!(body["access_plans"][0]["auth_kind"], "helper");
        assert_eq!(body["access_plans"][0]["credential_status"], "required");
        assert_eq!(body["access_plans"][2]["credential_status"], "valid");
    }

    const PROBE_ACCESS: &str = r#"
[access.down]
auth = { kind = "helper", command = "exit 1", ttl_ms = 3600000, header = "bearer" }
endpoints = { openai_responses = "https://127.0.0.1:9/v1/responses" }
connectivity_probe = { kind = "command", command = "exit 3", message = "Connect to the VPN" }

[access.up]
auth = { kind = "helper", command = "exit 1", ttl_ms = 3600000, header = "bearer" }
endpoints = { openai_responses = "https://127.0.0.1:9/v1/responses" }
connectivity_probe = { kind = "command", command = "true" }

[access.plain]
auth = { kind = "env", var = "PLAIN_KEY" }
endpoints = { anthropic = "https://127.0.0.1:9/v1/messages" }

[routing]
default = ["down", "up", "plain"]
"#;

    async fn probe_state() -> AppState {
        make_test_state_with_registry(Arc::new(ModelRegistry::for_test_declared(
            PROBE_ACCESS,
            &[("PLAIN_KEY", "p")],
        )))
        .await
    }

    async fn helper_run_error_event(state: &AppState, plan: Option<&str>) -> serde_json::Value {
        let response = run_credential_helper(
            State(state.clone()),
            Query(CredentialHelperQuery {
                plan: plan.map(str::to_string),
            }),
        )
        .await
        .into_response();
        let body = phoenix_time::timer::timeout(
            Duration::from_secs(20),
            axum::body::to_bytes(response.into_body(), usize::MAX),
        )
        .await
        .expect("helper stream ends")
        .unwrap();
        let text = String::from_utf8_lossy(&body).into_owned();
        text.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<serde_json::Value>(data).ok())
            .find(|event| event["type"] == "error")
            .unwrap_or_else(|| panic!("no error event in {text}"))
    }

    #[tokio::test]
    async fn credential_helper_error_names_unreachable_plan_probe() {
        let state = probe_state().await;
        let down = helper_run_error_event(&state, Some("down")).await;
        let message = down["connectivity_message"]
            .as_str()
            .expect("unreachable probe adds connectivity_message");
        assert!(message.starts_with("Connect to the VPN"), "{message}");

        let up = helper_run_error_event(&state, Some("up")).await;
        assert!(up.get("connectivity_message").is_none(), "{up}");

        // "down" and "up" share one helper, so a plan-less run selects it and
        // reports the first of its plans that declares a probe.
        let plan_less = helper_run_error_event(&state, None).await;
        assert!(
            plan_less["connectivity_message"]
                .as_str()
                .is_some_and(|message| message.starts_with("Connect to the VPN")),
            "{plan_less}"
        );
    }

    async fn connectivity_check(state: &AppState, plan: &str) -> (StatusCode, serde_json::Value) {
        let response = check_plan_connectivity(State(state.clone()), Path(plan.to_string())).await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        )
    }

    #[tokio::test]
    async fn plan_connectivity_check_reports_each_outcome() {
        let state = probe_state().await;

        let (status, body) = connectivity_check(&state, "up").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::json!({ "status": "reachable" }));

        let (status, body) = connectivity_check(&state, "down").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "unreachable");
        assert!(body["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("Connect to the VPN")));

        let (status, body) = connectivity_check(&state, "plain").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, serde_json::json!({ "status": "not_configured" }));

        let (status, _) = connectivity_check(&state, "missing").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn conversation_json_exposes_the_pinned_access_plan() {
        let state = two_plan_state().await;
        state
            .db
            .create_conversation(
                "plan-json-unpinned",
                "plan-json-unpinned",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .expect("create");
        seed_plan(&state, "plan-json", GPT, "beta").await;
        let conv = state.db.get_conversation("plan-json").await.unwrap();
        let single = conversation_to_json(&state, &conv, None).await;
        assert_eq!(single["access_plan"], "beta");
        assert_eq!(single["chat_input_mode"], "standard");
        let enriched = enrich_conversation_with_seed(&state, &conv, false)
            .await
            .unwrap();
        assert_eq!(enriched.access_plan.as_deref(), Some("beta"));
        assert!(matches!(
            enriched.chat_input_mode,
            Some(crate::runtime::ChatInputMode::Standard)
        ));

        let Json(list) = list_conversations(State(state.clone())).await.unwrap();
        let by_id = |id: &str| {
            list.conversations
                .iter()
                .find(|c| c["id"] == id)
                .cloned()
                .unwrap_or_else(|| panic!("{id} listed"))
        };
        assert_eq!(by_id("plan-json")["access_plan"], "beta");
        assert_eq!(by_id("plan-json")["chat_input_mode"], "standard");
        let unpinned = by_id("plan-json-unpinned");
        assert!(unpinned
            .as_object()
            .unwrap()
            .get("access_plan")
            .is_some_and(Value::is_null));
    }

    #[tokio::test]
    async fn same_model_plan_switch_round_trips_and_omission_keeps_the_plan() {
        let state = two_plan_state().await;
        seed_plan(&state, "plan-round-trip", GPT, "alpha").await;
        upgrade_via(&state, "plan-round-trip", GPT, Some("beta"))
            .await
            .unwrap();
        assert_eq!(
            plan_of(&state, "plan-round-trip").await.as_deref(),
            Some("beta")
        );
        upgrade_via(&state, "plan-round-trip", GPT, None)
            .await
            .unwrap();
        assert_eq!(
            plan_of(&state, "plan-round-trip").await.as_deref(),
            Some("beta")
        );
        upgrade_via(&state, "plan-round-trip", GPT, Some("alpha"))
            .await
            .unwrap();
        assert_eq!(
            plan_of(&state, "plan-round-trip").await.as_deref(),
            Some("alpha")
        );
        upgrade_via(&state, "plan-round-trip", GPT, None)
            .await
            .unwrap();
        assert_eq!(
            plan_of(&state, "plan-round-trip").await.as_deref(),
            Some("alpha")
        );
    }

    #[tokio::test]
    async fn unadvertised_plan_is_rejected_listing_available_plans() {
        let state = two_plan_state().await;
        seed_plan(&state, "plan-unknown", GPT, "alpha").await;
        for requested in ["nope", "claude"] {
            let Err(AppError::BadRequest(message)) =
                upgrade_via(&state, "plan-unknown", GPT, Some(requested)).await
            else {
                panic!("expected 400 for {requested}");
            };
            assert!(
                message.contains(&format!("access plan '{requested}'"))
                    && message.contains("available via: alpha, beta"),
                "{message}"
            );
        }
        assert_eq!(
            plan_of(&state, "plan-unknown").await.as_deref(),
            Some("alpha")
        );
        let Err(AppError::BadRequest(message)) =
            upgrade_via(&state, "plan-unknown", "no-such-model", None).await
        else {
            panic!("expected 400 for unknown model");
        };
        assert!(message.contains("Unknown model"), "{message}");
    }

    #[tokio::test]
    async fn same_model_without_a_route_for_the_current_plan_must_choose() {
        let state = two_plan_state().await;
        seed_plan(&state, "plan-gone", GPT, "retired").await;
        let Err(AppError::BadRequest(message)) = upgrade_via(&state, "plan-gone", GPT, None).await
        else {
            panic!("expected 400");
        };
        assert!(
            message.contains("choose an access plan: alpha, beta"),
            "{message}"
        );
        upgrade_via(&state, "plan-gone", GPT, Some("beta"))
            .await
            .unwrap();
        assert_eq!(plan_of(&state, "plan-gone").await.as_deref(), Some("beta"));
    }

    #[tokio::test]
    async fn model_switch_with_omitted_plan_takes_the_target_default() {
        let state = two_plan_state().await;
        seed_plan(&state, "plan-model-switch", GPT, "beta").await;
        upgrade_via(&state, "plan-model-switch", "claude-sonnet-5-5", None)
            .await
            .unwrap();
        assert_eq!(
            plan_of(&state, "plan-model-switch").await.as_deref(),
            Some("claude")
        );
        upgrade_via(&state, "plan-model-switch", GPT, None)
            .await
            .unwrap();
        assert_eq!(
            plan_of(&state, "plan-model-switch").await.as_deref(),
            Some("alpha")
        );
    }

    #[tokio::test]
    async fn capacity_conflict_replans_on_a_same_model_plan_switch() {
        let state = two_plan_state().await;
        seed_plan(&state, "plan-replan", GPT, "alpha").await;
        let failure = ConvState::RecoverableContinuationFailure {
            failure: phoenix_core::domain::sm_state::RecoverableContinuationFailure {
                request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                    operation_id: "failed-operation".to_string(),
                    rejected_tool_calls: vec![],
                    attempt: 1,
                },
                error_kind: crate::db::ErrorKind::ContextCapacityConflict,
                message: "too large".to_string(),
            },
        };
        state
            .db
            .update_conversation_state("plan-replan", &failure)
            .await
            .unwrap();
        upgrade_via(&state, "plan-replan", GPT, None).await.unwrap();
        assert_eq!(
            state
                .db
                .get_conversation("plan-replan")
                .await
                .unwrap()
                .state,
            failure,
            "an unchanged route must not replan"
        );
        upgrade_via(&state, "plan-replan", GPT, Some("beta"))
            .await
            .unwrap();
        assert_eq!(
            plan_of(&state, "plan-replan").await.as_deref(),
            Some("beta")
        );
        assert_ne!(
            state
                .db
                .get_conversation("plan-replan")
                .await
                .unwrap()
                .state,
            failure,
            "a plan change must replan the capacity conflict"
        );
        state.runtime.begin_process_shutdown();
        state.runtime.drain_process_shutdown().await;
    }

    fn legacy_create_request(
        access_plan: Option<&str>,
    ) -> crate::api::types::CreateConversationRequest {
        crate::api::types::CreateConversationRequest {
            conversation_id: None,
            cwd: "/".to_string(),
            model: GPT.to_string(),
            effort: None,
            text: "hello".to_string(),
            message_id: uuid::Uuid::new_v4().to_string(),
            images: Vec::new(),
            files: Vec::new(),
            mode: None,
            base_branch: None,
            seed_parent_id: None,
            checkout_ref: None,
            seed_label: None,
            access_plan: access_plan.map(str::to_owned),
        }
    }

    #[tokio::test]
    async fn legacy_create_persists_an_explicit_plan_and_rejects_unadvertised() {
        let state = two_plan_state().await;
        let Json(response) = create_conversation_with_id(
            state.clone(),
            legacy_create_request(Some("beta")),
            Vec::new(),
        )
        .await
        .expect("create with explicit plan");
        let id = response.conversation["id"].as_str().unwrap().to_owned();
        assert_eq!(plan_of(&state, &id).await.as_deref(), Some("beta"));
        let Err(AppError::BadRequest(message)) = create_conversation_with_id(
            state.clone(),
            legacy_create_request(Some("claude")),
            Vec::new(),
        )
        .await
        else {
            panic!("expected 400");
        };
        assert!(message.contains("available via: alpha, beta"), "{message}");
    }

    #[tokio::test]
    async fn child_model_switch_updates_its_pinned_connection() {
        let state = make_test_state().await;
        let parent = state
            .db
            .create_conversation("upgrade-parent", "parent", "/tmp", true, None, None)
            .await
            .unwrap();
        let child = state
            .db
            .create_subagent_conversation(
                "upgrade-child",
                "child",
                "/tmp",
                &parent.id,
                "gpt-6.2-sol",
                &crate::db::ConvMode::Direct,
                parent.llm_language,
                parent.attached_work_scope_id.as_ref(),
                phoenix_db::SubAgentExecution {
                    connection: "codex",
                    effort: None,
                    persona: Some("Keep these instructions"),
                },
            )
            .await
            .unwrap();

        upgrade(&state, &child.id, "claude-sonnet-5-5")
            .await
            .unwrap();

        assert_eq!(
            state
                .db
                .get_conversation(&child.id)
                .await
                .unwrap()
                .model
                .as_deref(),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(
            state
                .db
                .get_conversation_access_plan(&child.id)
                .await
                .unwrap()
                .as_deref(),
            Some("anthropic")
        );
        assert_eq!(
            state
                .db
                .get_sub_agent_persona(&child.id)
                .await
                .unwrap()
                .as_deref(),
            Some("Keep these instructions")
        );
    }

    #[tokio::test]
    async fn allows_switch_from_error_and_persists() {
        let state = make_test_state().await;
        seed(&state, "c-err").await;
        state
            .db
            .update_conversation_state(
                "c-err",
                &ConvState::Error {
                    message: "overloaded".into(),
                    error_kind: crate::db::ErrorKind::ServerOverloaded,
                    resets_at: None,
                },
            )
            .await
            .expect("set error");

        upgrade(&state, "c-err", "claude-sonnet-5-5")
            .await
            .expect("model switch must be allowed from Error");

        let conv = state.db.get_conversation("c-err").await.expect("reload");
        assert_eq!(
            conv.model.as_deref(),
            Some("claude-sonnet-5-5"),
            "new model must be persisted so the next retry picks it up"
        );
    }

    #[tokio::test]
    async fn allows_switch_from_idle() {
        let state = make_test_state().await;
        seed(&state, "c-idle").await;
        // create_conversation leaves the row Idle by default.
        upgrade(&state, "c-idle", "claude-sonnet-5-5")
            .await
            .expect("model switch must be allowed from Idle");
        let conv = state.db.get_conversation("c-idle").await.expect("reload");
        assert_eq!(conv.model.as_deref(), Some("claude-sonnet-5-5"));
    }

    #[tokio::test]
    async fn rejects_switch_for_history_aggregate_without_mutating_model_or_runtime() {
        let state = make_test_state().await;
        seed(&state, "c-history").await;
        let conv = state.db.get_conversation("c-history").await.expect("load");
        sqlx::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
        )
        .bind(conv.product_conversation_id.as_str())
        .execute(state.db.pool())
        .await
        .expect("mark history");

        let err = upgrade(&state, "c-history", "claude-sonnet-5-5")
            .await
            .expect_err("History must reject model changes");
        assert!(matches!(
            err,
            AppError::Conflict(detail) if detail.error_type == "target_unavailable"
        ));
        let reloaded = state
            .db
            .get_conversation("c-history")
            .await
            .expect("reload");
        assert_eq!(reloaded.model.as_deref(), Some("claude-opus-5-5"));
    }

    #[tokio::test]
    async fn rejects_switch_while_llm_request_in_flight() {
        let state = make_test_state().await;
        seed(&state, "c-busy").await;
        state
            .db
            .update_conversation_state("c-busy", &ConvState::LlmRequesting { attempt: 1 })
            .await
            .expect("set busy");

        let err = upgrade(&state, "c-busy", "claude-sonnet-5-5")
            .await
            .expect_err("must reject while an LLM request is in flight");
        match err {
            AppError::BadRequest(msg) => assert!(
                msg.contains("LlmRequesting"),
                "error should name the blocking state, got: {msg}"
            ),
            other => panic!("expected 400 BadRequest, got {other:?}"),
        }

        // Model must be unchanged.
        let conv = state.db.get_conversation("c-busy").await.expect("reload");
        assert_eq!(conv.model.as_deref(), Some("claude-opus-5-5"));
    }
}

#[cfg(test)]
mod file_read_tests {
    use super::*;
    use crate::chain_qa::ChainQa;
    use crate::db::Database;
    use crate::platform::PlatformCapability;
    use crate::runtime::RuntimeManager;
    use crate::tools::mcp::McpClientManager;
    use phoenix_llm::ModelRegistry;
    use std::sync::Arc;

    /// Minimal `AppState` whose `preview_roots()` contains `cwd`, so the
    /// containment check in `read_file`/`list_files` admits files under it.
    async fn state_with_root(cwd: &std::path::Path) -> AppState {
        let db = Database::open_in_memory().await.expect("open db");
        db.create_conversation(
            "c-read",
            "read-test",
            &cwd.to_string_lossy(),
            true,
            None,
            None,
        )
        .await
        .expect("seed conversation");
        let llm_registry = Arc::new(ModelRegistry::new_empty());
        let platform = PlatformCapability::None {
            details: "test".into(),
        };
        let mcp_manager = Arc::new(McpClientManager::new());
        let runtime = Arc::new(RuntimeManager::new(
            db.clone(),
            llm_registry.clone(),
            platform.clone(),
            mcp_manager.clone(),
            None,
        ));
        let terminals = runtime.terminals.clone();
        let message_retriever: std::sync::Arc<dyn crate::db::MessageRetriever> =
            std::sync::Arc::new(db.fts_retriever());
        let chain_qa = ChainQa::new(db.clone(), llm_registry.clone(), message_retriever.clone());
        let sessions = super::super::auth::SessionStore::new(db.clone(), String::new());
        AppState {
            slack_gateway_access: crate::slack_gateway::access_gate(),
            runtime,
            llm_registry,
            db,
            platform,
            mcp_manager,
            password: None,
            sessions,
            login_throttle: super::super::auth::LoginThrottle::new(),
            terminals,
            chain_qa,
            message_retriever,
            federation_tls_trust:
                phoenix_core::domain::instance_identity::PeerTlsTrust::PlatformRoots,
            remote_message_admission: Arc::default(),
            codex_login: super::super::codex_login::CodexLoginManager::new(),
            deployment: Arc::new(super::super::deployment::DeploymentConfig::for_tests()),
            runtime_env: Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()),
            discovery: crate::discovery::start(crate::discovery::DiscoveryConfig {
                enabled: false,
                ..crate::discovery::DiscoveryConfig::from_env()
            }),
            resource_monitor: crate::api::resource_monitor::ResourceMonitor::new(),
        }
    }

    #[test]
    fn preview_url_percent_encodes_reserved_path_characters() {
        let path = std::path::Path::new("/tmp/screens/a #1?raw%.png");
        assert_eq!(
            preview_url_for_path(path),
            "/preview/tmp/screens/a%20%231%3Fraw%25.png"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preview_serves_only_browser_screenshot_artifacts_from_tmp() {
        let root = tempfile::tempdir().expect("root");
        let screenshot = std::path::PathBuf::from(format!(
            "/tmp/phoenix-screenshot-{}.png",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&screenshot, [0x89, b'P', b'N', b'G', 0, 1, 2, 3]).expect("screenshot");

        let response = preview_file(state_with_root(root.path()).await, &screenshot, None)
            .await
            .expect("browser screenshot is previewable");
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        std::fs::remove_file(&screenshot).expect("remove screenshot");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preview_rejects_other_tmp_images_and_screenshot_symlinks() {
        let root = tempfile::tempdir().expect("root");
        let outside = tempfile::tempdir().expect("outside");
        let secret = outside.path().join("secret.png");
        std::fs::write(&secret, [0x89, b'P', b'N', b'G']).expect("secret");

        let ordinary = std::path::PathBuf::from("/tmp/not-a-phoenix-screenshot.png");
        std::fs::write(&ordinary, [0x89, b'P', b'N', b'G']).expect("ordinary tmp image");
        let err = preview_file(state_with_root(root.path()).await, &ordinary, None)
            .await
            .expect_err("ordinary tmp image must remain private");
        assert!(matches!(err, AppError::NotFound(_)));
        std::fs::remove_file(&ordinary).expect("remove ordinary image");

        let directory = std::path::PathBuf::from(format!(
            "/tmp/phoenix-screenshot-{}.png",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&directory).expect("screenshot-shaped directory");
        let err = preview_file(state_with_root(root.path()).await, &directory, None)
            .await
            .expect_err("screenshot-shaped directory must remain private");
        assert!(matches!(err, AppError::NotFound(_)));
        std::fs::remove_dir(&directory).expect("remove directory");

        let symlink = std::path::PathBuf::from(format!(
            "/tmp/phoenix-screenshot-{}.png",
            uuid::Uuid::new_v4()
        ));
        std::os::unix::fs::symlink(&secret, &symlink).expect("screenshot symlink");
        let err = preview_file(state_with_root(root.path()).await, &symlink, None)
            .await
            .expect_err("screenshot symlink escape must remain private");
        assert!(matches!(err, AppError::NotFound(_)));
        std::fs::remove_file(&symlink).expect("remove symlink");
    }

    /// Helper: request `dir` (a directory) through `serve_preview_file`, which
    /// triggers the index.html fallback.
    #[cfg(unix)]
    async fn preview_dir(state: AppState, dir: &std::path::Path) -> Result<Response, AppError> {
        let filepath = dir.to_string_lossy().trim_start_matches('/').to_string();
        serve_preview_file(
            State(state),
            Path(filepath),
            Query(PreviewQuery { cwd: None }),
        )
        .await
    }

    /// Helper: request a file through `serve_preview_file` with an optional `cwd`.
    #[cfg(unix)]
    async fn preview_file(
        state: AppState,
        file: &std::path::Path,
        cwd: Option<String>,
    ) -> Result<Response, AppError> {
        let filepath = file.to_string_lossy().trim_start_matches('/').to_string();
        serve_preview_file(State(state), Path(filepath), Query(PreviewQuery { cwd })).await
    }

    /// A file admitted only by the cwd-widened allowlist (a fresh project's
    /// task/skill subtree) is previewable when `serve_preview_file` is given the
    /// same `cwd`, and NOT previewable without it.
    #[cfg(unix)]
    #[tokio::test]
    async fn preview_serves_cwd_widened_file_only_with_cwd() {
        let conv_root = tempfile::tempdir().expect("conv root");
        let project = tempfile::tempdir().expect("project");
        let skills = project.path().join(".claude").join("skills").join("s");
        std::fs::create_dir_all(&skills).expect("skill dir");
        let img = skills.join("diagram.png");
        std::fs::write(&img, [0x89, b'P', b'N', b'G', 0, 1, 2, 3]).expect("png");

        // No conversation roots the project, so without cwd the file is rejected.
        let state = state_with_root(conv_root.path()).await;
        let err = preview_file(state, &img, None)
            .await
            .expect_err("not previewable without cwd");
        assert!(matches!(err, AppError::NotFound(_)));

        // With the project's cwd, the same file is served.
        let state = state_with_root(conv_root.path()).await;
        let resp = preview_file(
            state,
            &img,
            Some(project.path().to_string_lossy().into_owned()),
        )
        .await
        .expect("previewable with cwd");
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    /// Regression: a directory's `index.html` that is a symlink pointing OUTSIDE
    /// the served root must not be served — otherwise malicious project contents
    /// turn `/preview/<dir>/` into an arbitrary host-file read.
    #[cfg(unix)]
    #[tokio::test]
    async fn preview_directory_index_symlink_escape_is_rejected() {
        let root = tempfile::tempdir().expect("root");
        let outside = tempfile::tempdir().expect("outside");
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, b"TOP SECRET").expect("secret");

        let site = root.path().join("site");
        std::fs::create_dir(&site).expect("site dir");
        std::os::unix::fs::symlink(&secret, site.join("index.html")).expect("symlink");

        let state = state_with_root(root.path()).await;
        let err = preview_dir(state, &site)
            .await
            .expect_err("symlinked index escaping the root must be rejected");
        assert!(
            matches!(err, AppError::NotFound(_)),
            "expected NotFound, got {err:?}"
        );
    }

    /// A real `index.html` inside the served root is still served.
    #[cfg(unix)]
    #[tokio::test]
    async fn preview_directory_index_within_root_is_served() {
        let root = tempfile::tempdir().expect("root");
        let site = root.path().join("site");
        std::fs::create_dir(&site).expect("site dir");
        std::fs::write(site.join("index.html"), b"<html>ok</html>").expect("index");

        let state = state_with_root(root.path()).await;
        let resp = preview_dir(state, &site)
            .await
            .expect("in-root index must serve");
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn read_file_returns_image_preview_for_png_without_utf8_validation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("screenshot.png");
        std::fs::write(&path, [0x89, b'P', b'N', b'G', 0, 1, 2, 3]).expect("png bytes");
        let state = state_with_root(tmp.path()).await;

        let Json(response) = read_file(
            State(state),
            Query(PathQuery {
                path: path.to_string_lossy().to_string(),
                cwd: None,
            }),
        )
        .await
        .expect("image response");

        match response {
            ReadFileResponse::Image { mime_type, url } => {
                assert_eq!(mime_type, "image/png");
                // URL reflects the canonicalized (symlink-resolved) path.
                assert_eq!(
                    url,
                    preview_url_for_path(&std::fs::canonicalize(&path).unwrap())
                );
            }
            other @ ReadFileResponse::Text { .. } => {
                panic!("expected image response, got {other:?}")
            }
        }
    }

    #[tokio::test]
    async fn read_file_keeps_text_response_for_utf8_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("notes.txt");
        std::fs::write(&path, "hello\n").expect("text");
        let state = state_with_root(tmp.path()).await;

        let Json(response) = read_file(
            State(state),
            Query(PathQuery {
                path: path.to_string_lossy().to_string(),
                cwd: None,
            }),
        )
        .await
        .expect("text response");

        match response {
            ReadFileResponse::Text {
                content,
                encoding,
                category,
            } => {
                assert_eq!(content, "hello\n");
                assert_eq!(encoding, "utf-8");
                assert_eq!(category, crate::api::TextCategory::Plain);
            }
            other @ ReadFileResponse::Image { .. } => {
                panic!("expected text response, got {other:?}")
            }
        }
    }

    #[tokio::test]
    async fn read_file_opens_niche_extensions_and_parent_relative_paths_inside_root() {
        let workspace = tempfile::tempdir().expect("workspace");
        let turn_dir = workspace.path().join("project").join("turn");
        let bedrock_dir = workspace
            .path()
            .join("other-repo")
            .join("specs")
            .join("bedrock");
        std::fs::create_dir_all(&turn_dir).expect("turn dir");
        std::fs::create_dir_all(&bedrock_dir).expect("bedrock dir");

        let main_blood = turn_dir.join("main.blood");
        let proof_blood = turn_dir.join("proof.blood");
        let allium_path = bedrock_dir.join("bedrock.allium");
        std::fs::write(&main_blood, "fn main() -> Int { 0 }\n").expect("main.blood");
        std::fs::write(&proof_blood, "theorem ok : True := trivial\n").expect("proof.blood");
        let mut allium_lines = String::new();
        for n in 1..=1787 {
            use std::fmt::Write as _;
            let _ = writeln!(allium_lines, "// line {n}");
        }
        allium_lines.push_str("rule TargetRule {\n    when: Trigger()\n}\n");
        std::fs::write(&allium_path, &allium_lines).expect("bedrock.allium");

        let state = state_with_root(workspace.path()).await;
        for (path, expected_snippet) in [
            (&main_blood, "fn main() -> Int"),
            (&proof_blood, "theorem ok : True"),
        ] {
            let Json(resp) = read_file(
                State(state.clone()),
                Query(PathQuery {
                    path: path.to_string_lossy().to_string(),
                    cwd: None,
                }),
            )
            .await
            .expect("niche extension text file must open");
            let ReadFileResponse::Text {
                content,
                encoding,
                category,
            } = resp
            else {
                panic!("expected text response");
            };
            assert!(content.contains(expected_snippet));
            assert_eq!(encoding, "utf-8");
            assert_eq!(category, crate::api::TextCategory::Unknown);
        }

        let parent_relative = turn_dir
            .join("..")
            .join("..")
            .join("other-repo")
            .join("specs")
            .join("bedrock")
            .join("bedrock.allium");
        let Json(resp) = read_file(
            State(state),
            Query(PathQuery {
                path: parent_relative.to_string_lossy().to_string(),
                cwd: None,
            }),
        )
        .await
        .expect("in-workspace parent-relative allium file must open");
        let ReadFileResponse::Text {
            content, category, ..
        } = resp
        else {
            panic!("expected text response");
        };
        assert_eq!(category, crate::api::TextCategory::Unknown);
        assert_eq!(content.lines().nth(1787), Some("rule TargetRule {"));
    }

    #[tokio::test]
    async fn read_file_distinguishes_inaccessible_outside_root_from_unsupported_binary() {
        let workspace = tempfile::tempdir().expect("workspace");
        let outside = tempfile::tempdir().expect("outside");
        let turn_dir = workspace.path().join("project").join("turn");
        std::fs::create_dir_all(&turn_dir).expect("turn dir");

        let pdf_path = turn_dir.join("manual.pdf");
        let binary_blood = turn_dir.join("raw.blood");
        let outside_allium = outside.path().join("secret.allium");
        std::fs::write(&pdf_path, b"%PDF-1.7\n").expect("manual.pdf");
        std::fs::write(&binary_blood, b"\x00\x01\x02binary").expect("raw.blood");
        std::fs::write(&outside_allium, "rule Secret {}\n").expect("outside.allium");

        let state = state_with_root(workspace.path()).await;
        let outside_err = read_file(
            State(state.clone()),
            Query(PathQuery {
                path: outside_allium.to_string_lossy().to_string(),
                cwd: None,
            }),
        )
        .await
        .expect_err("outside-root file must be rejected");
        assert!(matches!(outside_err, AppError::NotFound(_)));

        for path in [&pdf_path, &binary_blood] {
            let err = read_file(
                State(state.clone()),
                Query(PathQuery {
                    path: path.to_string_lossy().to_string(),
                    cwd: None,
                }),
            )
            .await
            .expect_err("binary file must be rejected");
            match err {
                AppError::BadRequest(msg) => {
                    assert!(msg.contains("binary"), "unexpected binary error: {msg}");
                }
                other => panic!("expected BadRequest binary error, got {other:?}"),
            }
        }
    }

    /// A file under a globally-discovered skill tree (`$HOME/.claude/skills`)
    /// must be previewable, even though it lives under no conversation cwd:
    /// `read_file` admits skill-tree files via `canonicalize_within_roots`, so
    /// `serve_preview_file` must honor the same allowlist or the follow-up
    /// `<img>`/HTML preview request 404s.
    ///
    #[tokio::test(flavor = "current_thread")]
    async fn preview_serves_file_under_skill_root() {
        // The home directory is supplied to the state via a `with_root`
        // PhoenixRuntimeEnvironment — no process-global `$HOME` mutation.
        let home = tempfile::tempdir().expect("home");
        let skill_dir = home.path().join(".claude").join("skills").join("my-skill");
        std::fs::create_dir_all(&skill_dir).expect("skill dir");
        let img = skill_dir.join("diagram.png");
        std::fs::write(&img, [0x89, b'P', b'N', b'G', 0, 1, 2, 3]).expect("png");

        // A conversation root that does NOT contain the skill file, proving the
        // skill file is admitted by the skill-root allowance, not the cwd.
        let root = tempfile::tempdir().expect("root");
        let mut state = state_with_root(root.path()).await;
        state.runtime_env =
            Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(home.path()));

        let canonical = std::fs::canonicalize(&img).expect("canonicalize img");
        let filepath = canonical
            .to_string_lossy()
            .trim_start_matches('/')
            .to_string();
        let resp = serve_preview_file(
            State(state),
            Path(filepath),
            Query(PreviewQuery { cwd: None }),
        )
        .await
        .expect("skill-root file must be previewable");
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn read_file_rejects_path_outside_roots() {
        // A file that exists but lives under no conversation root must read as
        // NotFound — existence is never leaked.
        let root = tempfile::tempdir().expect("root tempdir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "top secret\n").expect("write secret");
        let state = state_with_root(root.path()).await;

        let err = read_file(
            State(state),
            Query(PathQuery {
                path: secret.to_string_lossy().to_string(),
                cwd: None,
            }),
        )
        .await
        .expect_err("out-of-scope read must fail");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    /// A task file under `<cwd>/tasks` must be readable via the `cwd` query
    /// param even when `cwd` is NOT a conversation root — this is the
    /// new-conversation flow opening a freshly-picked project's task before any
    /// conversation (and thus preview root) exists for it.
    #[tokio::test]
    async fn read_file_admits_task_under_provided_cwd() {
        // The conversation root is unrelated to `project`; only the `cwd` param
        // makes the task readable, proving the widening — not preview_roots — is
        // responsible.
        let conv_root = tempfile::tempdir().expect("conv root");
        let project = tempfile::tempdir().expect("project");
        let tasks_dir = project.path().join("tasks");
        std::fs::create_dir_all(&tasks_dir).expect("tasks dir");
        let task = tasks_dir.join("00001-p1-ready--fix.md");
        std::fs::write(&task, "task body\n").expect("write task");

        let state = state_with_root(conv_root.path()).await;

        // Without cwd: rejected (not under any base root).
        let err = read_file(
            State(state.clone()),
            Query(PathQuery {
                path: task.to_string_lossy().to_string(),
                cwd: None,
            }),
        )
        .await
        .expect_err("task outside roots without cwd must fail");
        assert!(matches!(err, AppError::NotFound(_)));

        // With cwd: admitted.
        let Json(response) = read_file(
            State(state),
            Query(PathQuery {
                path: task.to_string_lossy().to_string(),
                cwd: Some(project.path().to_string_lossy().to_string()),
            }),
        )
        .await
        .expect("task under cwd/tasks must be readable");
        match response {
            ReadFileResponse::Text { content, .. } => assert_eq!(content, "task body\n"),
            other @ ReadFileResponse::Image { .. } => panic!("expected text, got {other:?}"),
        }
    }

    /// Regression: a task/skill subtree that is a symlink to the cwd ITSELF
    /// (`tasks -> .`) must NOT collapse the allowed root to the whole project —
    /// otherwise `read_file?cwd=<project>&path=<project>/.env` would be admitted.
    #[cfg(unix)]
    #[tokio::test]
    async fn read_file_rejects_cwd_subtree_symlinked_to_cwd_itself() {
        let conv_root = tempfile::tempdir().expect("conv root");
        let project = tempfile::tempdir().expect("project");
        // `tasks` resolves to the project root itself.
        std::os::unix::fs::symlink(project.path(), project.path().join("tasks"))
            .expect("symlink tasks -> .");
        let secret = project.path().join(".env");
        std::fs::write(&secret, "SECRET=1\n").expect("write .env");

        let state = state_with_root(conv_root.path()).await;
        let err = read_file(
            State(state),
            Query(PathQuery {
                path: secret.to_string_lossy().to_string(),
                cwd: Some(project.path().to_string_lossy().to_string()),
            }),
        )
        .await
        .expect_err("a subtree symlinked to the cwd itself must not widen to the whole project");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    /// Providing a `cwd` must NOT turn `read_file` into an arbitrary host-file
    /// read: a file under `cwd` but OUTSIDE the three task/skill subtrees stays
    /// rejected. Concretely, an attacker passing `cwd=<project>` cannot read
    /// `<project>/secret.txt` (it is not under tasks/ or .claude/skills/ or
    /// .agents/skills/), nor escape via `..`.
    #[tokio::test]
    async fn read_file_with_cwd_still_rejects_outside_subtrees() {
        let conv_root = tempfile::tempdir().expect("conv root");
        let project = tempfile::tempdir().expect("project");
        // Make the subtrees exist so the widening actually adds roots, yet the
        // requested file lives beside them, not within them.
        std::fs::create_dir_all(project.path().join("tasks")).expect("tasks dir");
        let secret = project.path().join("secret.txt");
        std::fs::write(&secret, "top secret\n").expect("write secret");

        let state = state_with_root(conv_root.path()).await;

        let err = read_file(
            State(state),
            Query(PathQuery {
                path: secret.to_string_lossy().to_string(),
                cwd: Some(project.path().to_string_lossy().to_string()),
            }),
        )
        .await
        .expect_err("file outside the task/skill subtrees must stay rejected");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    /// Regression: a project whose task subtree is a SYMLINK escaping the
    /// project (e.g. `tasks -> /`) must not widen the allowlist to the symlink
    /// target — otherwise `read_file?cwd=<project>&path=<outside file>` would
    /// re-open arbitrary host-file read.
    #[cfg(unix)]
    #[tokio::test]
    async fn read_file_rejects_cwd_subtree_symlinked_outside_project() {
        let conv_root = tempfile::tempdir().expect("conv root");
        let project = tempfile::tempdir().expect("project");
        let outside = tempfile::tempdir().expect("outside");
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "top secret\n").expect("write secret");
        // Malicious project: its task dir is a symlink escaping the project.
        std::os::unix::fs::symlink(outside.path(), project.path().join("tasks"))
            .expect("symlink tasks");

        let state = state_with_root(conv_root.path()).await;

        let err = read_file(
            State(state),
            Query(PathQuery {
                path: secret.to_string_lossy().to_string(),
                cwd: Some(project.path().to_string_lossy().to_string()),
            }),
        )
        .await
        .expect_err("a task subtree symlinked outside the project must not widen the allowlist");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    /// A skill file under the global `$HOME/.agents/skills` tree must be
    /// previewable through the base allowlist — `discover_skills` advertises
    /// skills from `.agents/skills` as well as `.claude/skills`, so the viewer
    /// must be able to read them.
    ///
    #[tokio::test(flavor = "current_thread")]
    async fn read_file_admits_global_agents_skill() {
        // Home supplied via a `with_root` PhoenixRuntimeEnvironment — no
        // process-global `$HOME` mutation.
        let home = tempfile::tempdir().expect("home");
        let skill_dir = home.path().join(".agents").join("skills").join("my-skill");
        std::fs::create_dir_all(&skill_dir).expect("skill dir");
        let skill = skill_dir.join("SKILL.md");
        std::fs::write(&skill, "skill prompt\n").expect("write skill");

        // A conversation root that does NOT contain the skill, proving the
        // `.agents/skills` allowance — not the cwd — admits it.
        let root = tempfile::tempdir().expect("root");
        let mut state = state_with_root(root.path()).await;
        state.runtime_env =
            Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::with_root(home.path()));

        let Json(response) = read_file(
            State(state),
            Query(PathQuery {
                path: skill.to_string_lossy().to_string(),
                cwd: None,
            }),
        )
        .await
        .expect(".agents/skills file must be readable");
        match response {
            ReadFileResponse::Text { content, .. } => assert_eq!(content, "skill prompt\n"),
            other @ ReadFileResponse::Image { .. } => panic!("expected text, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod attachment_storage_tests {
    use super::*;

    #[test]
    fn slugify_label_is_bounded_and_clean() {
        let long = slugify_label(&"word ".repeat(200));
        assert!(long.len() <= MAX_LABEL_SLUG_LEN, "{}", long.len());
        assert!(!long.ends_with('-'));
        assert_eq!(
            slugify_label("Shell integration setup (zsh)"),
            "shell-integration-setup-zsh"
        );
        assert_eq!(slugify_label("日本語"), "");
    }

    mod slug_proptests {
        use super::super::*;
        use proptest::prelude::*;

        proptest! {
            #[test]
            fn slugify_label_output_is_ref_safe(s in "\\PC{0,600}") {
                let out = slugify_label(&s);
                prop_assert!(out.len() <= MAX_LABEL_SLUG_LEN);
                prop_assert!(out.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
                prop_assert!(!out.starts_with('-') && !out.ends_with('-') && !out.contains("--"));
                prop_assert_eq!(slugify_label(&out), out);
            }
        }
    }

    #[test]
    fn sanitizes_attachment_name_to_basename_ascii() {
        assert_eq!(
            sanitize_attachment_name("../../secret notes.txt"),
            "secret_notes.txt"
        );
        assert_eq!(sanitize_attachment_name("..."), "attachment");
    }

    #[test]
    fn discovery_returns_expired_unreferenced_files_without_mutating() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let conv = root.join("conv-old");
        std::fs::create_dir_all(&conv).expect("create conv dir");
        let expired = conv.join("old.txt");
        std::fs::write(&expired, b"old").expect("write old");
        let cutoff = SystemTime::now() + Duration::from_secs(1);
        let mut candidates = Vec::new();
        discover_expired_attachment_candidates_blocking(
            root,
            cutoff,
            &HashSet::new(),
            &mut candidates,
        )
        .expect("discover");
        assert_eq!(candidates, vec![expired.clone()]);
        assert!(expired.exists());
        assert!(conv.exists());
    }

    #[test]
    fn sweep_preserves_expired_referenced_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let conv = root.join("conv-referenced");
        std::fs::create_dir_all(&conv).expect("create conv dir");
        let referenced = conv.join("old-but-referenced.txt");
        std::fs::write(&referenced, b"keep").expect("write referenced");
        let cutoff = SystemTime::now() + Duration::from_secs(1);
        let referenced_set = HashSet::from([referenced.clone()]);
        let mut candidates = Vec::new();
        discover_expired_attachment_candidates_blocking(
            root,
            cutoff,
            &referenced_set,
            &mut candidates,
        )
        .expect("discover");
        assert!(candidates.is_empty());
        assert!(referenced.exists());
        assert!(conv.exists());
    }

    #[tokio::test]
    async fn referenced_paths_include_creation_job_files() {
        let db = crate::db::Database::open_in_memory()
            .await
            .expect("open db");
        db.create_conversation(
            "conv-creation-file",
            "creation-file",
            "/tmp",
            true,
            None,
            None,
        )
        .await
        .expect("create conversation");
        let stored_path = "/tmp/phoenix-creation-job-attachment.txt".to_string();
        let intent = crate::db::ConversationCreationIntent {
            access_plan: None,
            cwd: "/tmp".to_string(),
            model: Some("mock".to_string()),
            effort: None,
            text: "with attachment".to_string(),
            expansion_preflighted: false,
            llm_text: None,
            skill_invocation: None,
            message_id: "msg-creation-file".to_string(),
            images: vec![],
            files: vec![crate::db::FileAttachment {
                original_name: "attachment.txt".to_string(),
                media_type: "text/plain".to_string(),
                size_bytes: 12,
                stored_path: stored_path.clone(),
            }],
            mode: None,
            base_branch: None,
            checkout_ref: None,
            seed_parent_id: None,
            seed_label: None,
            approved_task: None,
        };
        db.insert_conversation_creation_job(&crate::db::InsertConversationCreationJob {
            id: "job-creation-file".to_string(),
            conversation_id: "conv-creation-file".to_string(),
            message_id: Some("msg-creation-file".to_string()),
            intent,
        })
        .await
        .expect("insert job");

        let referenced = referenced_attachment_paths(&db).await.expect("references");
        assert!(
            referenced.contains(&PathBuf::from(stored_path)),
            "creation job intent files must be protected from TTL cleanup"
        );
    }

    #[tokio::test]
    async fn referenced_paths_include_unmaterialized_direct_turn_files() {
        use phoenix_core::domain::sm_event::{
            PreparedDirectTurnDelivery, PreparedDirectTurnPayload,
            SubmittedDirectTurnExpansionPolicy, SubmittedDirectTurnFileAttachment,
            SubmittedDirectTurnIdentity,
        };
        use phoenix_workflow::{
            AcceptedDisposition, ClientTurnKey, ConversationAuthority, PreparedTurn, Timestamp,
        };

        let db = crate::db::Database::open_in_memory()
            .await
            .expect("open db");
        db.create_conversation(
            "conv-direct-turn-files",
            "direct-turn-files",
            "/tmp",
            true,
            None,
            None,
        )
        .await
        .expect("create conversation");
        let submitted_path = "/tmp/phoenix-direct-turn-submitted.txt".to_string();
        let delivery_path = "/tmp/phoenix-direct-turn-delivery.txt".to_string();
        let file = |original_name: &str, stored_path: String| crate::db::FileAttachment {
            original_name: original_name.to_string(),
            media_type: "text/plain".to_string(),
            size_bytes: 12,
            stored_path,
        };
        let payload = PreparedDirectTurnPayload {
            v: PreparedDirectTurnPayload::VERSION,
            submitted: SubmittedDirectTurnIdentity {
                origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
                message_id: "msg-direct-turn-files".to_string(),
                text: "with attachments".to_string(),
                images: vec![],
                files: vec![SubmittedDirectTurnFileAttachment::from(file(
                    "submitted.txt",
                    submitted_path.clone(),
                ))],
                skill_invocation: None,
                user_agent: None,
                expansion_policy: SubmittedDirectTurnExpansionPolicy::LiteralText,
            },
            delivery: PreparedDirectTurnDelivery {
                text: "with attachments".to_string(),
                llm_text: None,
                images: vec![],
                files: vec![file("delivery.txt", delivery_path.clone())],
                user_agent: None,
                skill_invocation: None,
            },
        };
        let conversation = ConversationAuthority("conv-direct-turn-files".to_string());
        let prepared = PreparedTurn::from_exact_payload(
            &conversation,
            payload.to_exact_bytes().expect("encode payload"),
        );
        db.workflow_repository()
            .accept_authoritative_turn(
                &phoenix_db::workflow::direct_turn::AcceptAuthoritativeTurn {
                    client_key: ClientTurnKey::new("msg-direct-turn-files").expect("client key"),
                    prepared,
                    disposition: AcceptedDisposition::Runtime,
                    accepted_at: Timestamp(1),
                },
            )
            .await
            .established()
            .expect("acceptance durability is established")
            .expect("accept direct turn");

        let referenced = referenced_attachment_paths(&db).await.expect("references");
        assert!(referenced.contains(&PathBuf::from(submitted_path)));
        assert!(referenced.contains(&PathBuf::from(delivery_path)));
    }

    #[test]
    fn sweep_keeps_recent_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let conv = root.join("conv-recent");
        std::fs::create_dir_all(&conv).expect("create conv dir");
        let recent = conv.join("recent.txt");
        std::fs::write(&recent, b"recent").expect("write recent");
        let cutoff = SystemTime::UNIX_EPOCH;
        let mut candidates = Vec::new();
        discover_expired_attachment_candidates_blocking(
            root,
            cutoff,
            &HashSet::new(),
            &mut candidates,
        )
        .expect("discover");
        assert!(candidates.is_empty());
        assert!(recent.exists());
        assert!(conv.exists());
    }

    #[tokio::test]
    async fn hard_delete_attachment_cleanup_removes_conversation_dir() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("conv-delete");
        make_attachment_dir_private(&dir).await.expect("secure dir");
        let file = dir.join("attachment.txt");
        write_attachment_file_private(&file, b"hello")
            .await
            .expect("write file");
        delete_conversation_attachments_at_root(temp.path().to_path_buf(), "conv-delete").await;
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn writes_private_attachment_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("conv-1");
        make_attachment_dir_private(&dir).await.expect("secure dir");
        let file = dir.join("attachment.txt");
        write_attachment_file_private(&file, b"hello")
            .await
            .expect("write file");
        assert_eq!(tokio::fs::read(&file).await.expect("read"), b"hello");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(&dir)
                .expect("dir metadata")
                .permissions()
                .mode()
                & 0o777;
            let file_mode = std::fs::metadata(&file)
                .expect("file metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }
    }
}

#[cfg(test)]
mod chat_authority_tests {
    //! Regression: `POST /chat` must use live runtime state as the routing authority.
    //!
    //! The split-brain scenario (FM-7, specs/bedrock/design.md):
    //! - DB row says `Idle` (written by `reset_all_to_idle` on startup)
    //! - Live executor is in `LlmRequesting` (set by `determine_resume_state`
    //!   detecting `InterruptedMidTurn`)
    //!
    //! A handler that reads only the DB row routes a `UserMessage`, gets
    //! `AgentBusy` from the executor, and surfaces a post-200 error.
    //!
    //! The fix: `effective_conversation_state` returns the live state; the
    //! handler queues a steering message instead.
    use super::*;
    use crate::api::ChatExpansionPolicy;
    use crate::db::Database;
    use crate::platform::PlatformCapability;
    use crate::runtime::RuntimeManager;
    use crate::state_machine::ConvState;
    use crate::tools::mcp::McpClientManager;
    use phoenix_llm::ModelRegistry;
    use std::sync::Arc;

    /// Build a minimal `AppState` backed by an in-memory database.
    async fn make_state() -> AppState {
        let db = Database::open_in_memory().await.expect("open db");
        let llm_registry = Arc::new(ModelRegistry::new_empty());
        let platform = PlatformCapability::None {
            details: "test".to_string(),
        };
        let mcp_manager = Arc::new(McpClientManager::new());
        let runtime = Arc::new(RuntimeManager::new(
            db.clone(),
            llm_registry.clone(),
            platform.clone(),
            mcp_manager.clone(),
            None,
        ));
        let terminals = runtime.terminals.clone();
        let message_retriever: Arc<dyn crate::db::MessageRetriever> = Arc::new(db.fts_retriever());
        let chain_qa = crate::chain_qa::ChainQa::new(
            db.clone(),
            llm_registry.clone(),
            message_retriever.clone(),
        );
        let sessions = super::super::auth::SessionStore::new(db.clone(), String::new());
        AppState {
            slack_gateway_access: crate::slack_gateway::access_gate(),
            runtime,
            llm_registry,
            db,
            platform,
            mcp_manager,
            password: None,
            sessions,
            login_throttle: super::super::auth::LoginThrottle::new(),
            terminals,
            chain_qa,
            message_retriever,
            federation_tls_trust:
                phoenix_core::domain::instance_identity::PeerTlsTrust::PlatformRoots,
            remote_message_admission: Arc::default(),
            codex_login: super::super::codex_login::CodexLoginManager::new(),
            deployment: Arc::new(super::super::deployment::DeploymentConfig::for_tests()),
            runtime_env: Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()),
            discovery: crate::discovery::start(crate::discovery::DiscoveryConfig {
                enabled: false,
                ..crate::discovery::DiscoveryConfig::from_env()
            }),
            resource_monitor: crate::api::resource_monitor::ResourceMonitor::new(),
        }
    }

    async fn public_chat_post(
        state: &AppState,
        id: &str,
        body: &serde_json::Value,
    ) -> axum::response::Response {
        chat_post_path(state, &format!("/api/conversations/{id}/chat"), body).await
    }

    async fn chat_post_path(
        state: &AppState,
        path: &str,
        body: &serde_json::Value,
    ) -> axum::response::Response {
        use tower::ServiceExt as _;
        create_router(state.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn literal_chat_body(response: axum::response::Response) -> serde_json::Value {
        serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn public_literal_chat_preserves_idle_and_running_payloads_and_retry_policy() {
        use phoenix_core::domain::sm_event::PreparedDirectTurnPayload;
        for running in [false, true] {
            let state = make_state().await;
            let id = "literal-chat";
            state
                .db
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
            if running {
                state
                    .runtime
                    .inject_handle_for_test(id, ConvState::LlmRequesting { attempt: 1 })
                    .await;
            }
            let text = "/spears @Cargo.toml @file:missing @someone\n  exact café bytes  \n";
            let body = serde_json::json!({
                "text": text, "message_id": "literal-message", "expansion_policy": "literal_text",
                "images": [{"media_type": "image/png", "data": "aW1hZ2U="}],
                "files": [], "user_agent": "literal-test",
            });
            let response = public_chat_post(&state, id, &body).await;
            assert_eq!(response.status(), StatusCode::OK);
            let response_body = literal_chat_body(response).await;
            assert_eq!(
                response_body,
                if running {
                    serde_json::json!({"queued": true, "steering": true})
                } else {
                    serde_json::json!({"queued": true})
                }
            );
            if running {
                let queue = state.db.get_steering_queue(id).await.unwrap();
                assert_eq!(queue.len(), 1);
                assert_eq!(queue[0].message_id, "literal-message");
                assert_eq!(queue[0].text, text);
                assert!(queue[0].llm_text.is_none());
                assert!(queue[0].skill_invocation.is_none());
                assert_eq!(queue[0].images[0].data, "aW1hZ2U=");
                assert_eq!(queue[0].user_agent.as_deref(), Some("literal-test"));
                assert_eq!(
                    queue[0].origin,
                    phoenix_core::domain::db_schema::InputOrigin::UserApi
                );
            } else {
                let turn = state
                    .db
                    .workflow_repository()
                    .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
                        id.to_string(),
                    ))
                    .await
                    .unwrap()
                    .expect("accepted direct turn");
                let payload =
                    PreparedDirectTurnPayload::from_exact_bytes(turn.prepared.payload()).unwrap();
                assert_eq!(payload.message_id(), "literal-message");
                assert_eq!(payload.delivery.text, text);
                assert!(payload.delivery.llm_text.is_none());
                assert!(payload.delivery.skill_invocation.is_none());
                assert_eq!(payload.delivery.images[0].data, "aW1hZ2U=");
                assert_eq!(payload.delivery.user_agent.as_deref(), Some("literal-test"));
                assert_eq!(
                    payload.submitted.expansion_policy,
                    phoenix_core::domain::sm_event::SubmittedDirectTurnExpansionPolicy::LiteralText
                );
                assert_eq!(
                    payload.submitted.origin,
                    phoenix_core::domain::db_schema::InputOrigin::UserApi
                );
            }
            assert_eq!(
                public_chat_post(&state, id, &body).await.status(),
                StatusCode::OK
            );
            let mut changed = body.clone();
            changed["expansion_policy"] = serde_json::json!("expand_references");
            let conflict = public_chat_post(&state, id, &changed).await;
            assert_eq!(conflict.status(), StatusCode::CONFLICT);
            assert_eq!(
                literal_chat_body(conflict).await["error_type"],
                "idempotency_conflict"
            );
            if running {
                assert_eq!(state.db.get_steering_queue(id).await.unwrap().len(), 1);
            }
        }
    }

    async fn pending_literal_manual_opening(
        text: &str,
    ) -> (
        AppState,
        crate::db::Conversation,
        crate::db::ContinuationDispatchIntent,
    ) {
        use phoenix_workflow::ClientTurnKey;
        let state = make_state().await;
        let parent = "literal-opening-parent";
        state
            .db
            .create_conversation(parent, parent, "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                parent,
                &ConvState::ContextExhausted {
                    summary: "predecessor summary".to_string(),
                },
            )
            .await
            .unwrap();
        let (outcome, intent) = state
            .db
            .continue_conversation_with_intent(
                parent,
                crate::db::NewContinuationDispatchIntent::user_authorized(
                    ClientTurnKey::new("manual-opening").unwrap(),
                    text.to_string(),
                    Some("original-agent".to_string()),
                ),
            )
            .await
            .unwrap();
        let crate::db::ContinueOutcome::Created(successor) = outcome else {
            panic!("expected successor");
        };
        let intent = intent.expect("pending manual opening");
        (state, successor, intent)
    }

    #[tokio::test]
    async fn public_literal_chat_checks_pending_manual_opening_before_canonicalization() {
        use phoenix_core::domain::sm_event::PreparedDirectTurnPayload;
        use phoenix_workflow::ConversationAuthority;

        for namespaced in [false, true] {
            let text = "/spears @missing manual handoff\n  café  \n";
            let (state, successor, intent) = pending_literal_manual_opening(text).await;
            let message_id = if namespaced {
                format!("{}:{}", successor.id, intent.message_id.as_str())
            } else {
                intent.message_id.as_str().to_string()
            };
            let body = serde_json::json!({
                "text": text, "message_id": message_id, "expansion_policy": "literal_text",
                "user_agent": "original-agent",
            });
            let mut conflicts = vec![body.clone(), body.clone()];
            conflicts[0]["text"] = serde_json::json!("changed text");
            conflicts[1]["user_agent"] = serde_json::json!("changed-agent");
            if namespaced {
                conflicts.push(body.clone());
            }
            for changed in conflicts {
                let response = public_chat_post(&state, &successor.id, &changed).await;
                assert_eq!(response.status(), StatusCode::CONFLICT);
                assert_eq!(
                    literal_chat_body(response).await["error_type"],
                    "continuation_opening_mismatch"
                );
                assert!(state
                    .db
                    .workflow_repository()
                    .load_active_runtime_turn(&ConversationAuthority(successor.id.clone()),)
                    .await
                    .unwrap()
                    .is_none());
                assert!(state
                    .db
                    .get_steering_queue(&successor.id)
                    .await
                    .unwrap()
                    .is_empty());
                assert!(state
                    .db
                    .get_messages(&successor.id)
                    .await
                    .unwrap()
                    .is_empty());
                assert_eq!(
                    state
                        .db
                        .continuation_dispatch_intent_for_successor(&successor.id)
                        .await
                        .unwrap(),
                    Some(intent.clone())
                );
            }
            if namespaced {
                continue;
            }
            assert_eq!(
                public_chat_post(&state, &successor.id, &body)
                    .await
                    .status(),
                StatusCode::OK
            );
            let turn = state
                .db
                .workflow_repository()
                .load_active_runtime_turn(&ConversationAuthority(successor.id.clone()))
                .await
                .unwrap()
                .expect("exact manual opening accepted");
            let payload =
                PreparedDirectTurnPayload::from_exact_bytes(turn.prepared.payload()).unwrap();
            assert_eq!(payload.submitted.message_id, intent.message_id.as_str());
            assert_eq!(payload.submitted.text, text);
            assert_eq!(payload.delivery.text, text);
            assert_eq!(
                payload.submitted.user_agent.as_deref(),
                Some("original-agent")
            );
            assert_eq!(
                payload.delivery.user_agent.as_deref(),
                Some("original-agent")
            );
            assert!(payload.delivery.llm_text.is_none());
            assert_eq!(
                public_chat_post(&state, &successor.id, &body)
                    .await
                    .status(),
                StatusCode::OK
            );
        }
    }

    #[tokio::test]
    async fn public_chat_default_still_expands_and_rejects_unknown_policy() {
        use phoenix_core::domain::sm_event::PreparedDirectTurnPayload;
        use phoenix_workflow::ConversationAuthority;
        let state = make_state().await;
        let cwd = tempfile::tempdir().unwrap();
        let skill_dir = cwd.path().join(".claude/skills/probe-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: probe-skill\ndescription: Probe\n---\nPROBE-SKILL-BODY $ARGUMENTS",
        )
        .unwrap();
        let text = "/probe-skill see @README.md";
        for (index, policy) in [None, Some("expand_references")].into_iter().enumerate() {
            let id = format!("expand-{index}");
            state
                .db
                .create_conversation(&id, &id, cwd.path().to_str().unwrap(), true, None, None)
                .await
                .unwrap();
            let mut body = serde_json::json!({"text": text, "message_id": "m"});
            if let Some(policy) = policy {
                body["expansion_policy"] = serde_json::json!(policy);
            }
            assert_eq!(
                public_chat_post(&state, &id, &body).await.status(),
                StatusCode::OK
            );
            let turn = state
                .db
                .workflow_repository()
                .load_active_runtime_turn(&ConversationAuthority(id.clone()))
                .await
                .unwrap()
                .expect("expanded chat accepted");
            let payload =
                PreparedDirectTurnPayload::from_exact_bytes(turn.prepared.payload()).unwrap();
            assert_eq!(payload.submitted.text, text);
            let llm_text = payload.delivery.llm_text.expect("skill expansion");
            assert!(
                llm_text.contains("PROBE-SKILL-BODY see @README.md"),
                "{llm_text}"
            );
        }
        state
            .db
            .create_conversation(
                "expand",
                "expand",
                cwd.path().to_str().unwrap(),
                true,
                None,
                None,
            )
            .await
            .unwrap();
        let mut body = serde_json::json!({"text": "plain text", "message_id": "m"});
        for (policy, expected_status) in [
            (
                serde_json::json!("generated_predecessor_context"),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (
                serde_json::json!("unknown"),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (serde_json::Value::Null, StatusCode::BAD_REQUEST),
            (serde_json::json!(1), StatusCode::BAD_REQUEST),
        ] {
            body["expansion_policy"] = policy;
            assert_eq!(
                public_chat_post(&state, "expand", &body).await.status(),
                expected_status,
                "expansion_policy={}",
                body["expansion_policy"]
            );
        }
    }

    #[tokio::test]
    async fn public_literal_chat_keeps_auth_and_attachment_validation() {
        let mut state = make_state().await;
        state
            .db
            .create_conversation("bounds", "bounds", "/tmp", true, None, None)
            .await
            .unwrap();
        let mut body = serde_json::json!({"text": "literal", "message_id": "m", "expansion_policy": "literal_text"});
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "test-password".to_string(),
            )
            .unwrap(),
        );
        assert_eq!(
            public_chat_post(&state, "bounds", &body).await.status(),
            StatusCode::UNAUTHORIZED
        );
        state.password = None;
        body["files"] = serde_json::json!([{
            "original_name": "secret", "media_type": "text/plain", "size_bytes": 1,
            "stored_path": "/etc/passwd",
        }]);
        assert_eq!(
            public_chat_post(&state, "bounds", &body).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert!(state
            .db
            .get_steering_queue("bounds")
            .await
            .unwrap()
            .is_empty());
        assert!(state
            .db
            .workflow_repository()
            .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(
                "bounds".to_string()
            ))
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn public_literal_chat_accepts_valid_bearer_authentication() {
        use tower::ServiceExt as _;
        let mut state = make_state().await;
        let id = "literal-authenticated";
        state
            .db
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .unwrap();
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "test-password".to_string(),
            )
            .unwrap(),
        );
        state
            .runtime
            .inject_handle_for_test(id, ConvState::LlmRequesting { attempt: 1 })
            .await;
        let text = "/spears @missing authenticated literal";
        let body = serde_json::json!({
            "text": text, "message_id": "authenticated-message", "expansion_policy": "literal_text",
        });
        let response = create_router(state.clone())
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/api/conversations/{id}/chat"))
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer test-password")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(literal_chat_body(response).await["steering"], true);
        let queue = state.db.get_steering_queue(id).await.unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].text, text);
        assert!(queue[0].llm_text.is_none());
        assert!(queue[0].skill_invocation.is_none());
    }

    /// Regression for FM-7: DB row says `Idle`, live runtime says `LlmRequesting`.
    /// `POST /chat` must queue the message as a steering directive, not reject it
    /// with `AgentBusy` after a spurious `200 OK`.
    #[tokio::test]
    async fn public_literal_chat_keeps_history_admission() {
        for (id, expected) in [("literal-history", "target_unavailable")] {
            let state = make_state().await;
            state
                .db
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
            let conversation = state.db.get_conversation(id).await.unwrap();
            sqlx::query(
                "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
            )
            .bind(conversation.product_conversation_id.as_str())
            .execute(state.db.pool())
            .await
            .unwrap();
            let body = serde_json::json!({"text": "/spears @Cargo.toml", "message_id": "m", "expansion_policy": "literal_text"});
            let response = public_chat_post(&state, id, &body).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert_eq!(literal_chat_body(response).await["error_type"], expected);
            assert!(state.db.get_steering_queue(id).await.unwrap().is_empty());
            assert!(state
                .db
                .workflow_repository()
                .load_active_runtime_turn(&phoenix_workflow::ConversationAuthority(id.to_string()))
                .await
                .unwrap()
                .is_none());
        }
    }

    #[tokio::test]
    async fn live_llm_requesting_routes_to_steering_despite_idle_db_row() {
        let state = make_state().await;

        // Create conversation — DB row starts Idle by default.
        state
            .db
            .create_conversation("c-fm7", "fm7", "/tmp", true, None, None)
            .await
            .expect("create");

        // Verify DB row is Idle (the safe rest-state after reset_all_to_idle).
        let conv = state.db.get_conversation("c-fm7").await.expect("get");
        assert!(
            matches!(conv.state, ConvState::Idle),
            "precondition: DB row must be Idle"
        );

        // Inject a live handle whose state_rx reports LlmRequesting.
        // This mirrors the window after restart auto-resume where the executor
        // has entered LlmRequesting but no DB write has occurred yet.
        state
            .runtime
            .inject_handle_for_test("c-fm7", ConvState::LlmRequesting { attempt: 1 })
            .await;
        let mut sse_rx = state.runtime.subscribe("c-fm7").await.expect("subscribe");

        // Verify effective_conversation_state returns the live state.
        let effective = state
            .runtime
            .effective_conversation_state("c-fm7")
            .await
            .expect("handle present");
        assert!(
            matches!(effective, ConvState::LlmRequesting { .. }),
            "effective state must reflect live runtime, got {effective:?}"
        );

        // POST /chat: must queue as steering (not reject AgentBusy).
        let req = ChatRequest {
            text: "continue please".to_string(),
            expansion_policy: ChatExpansionPolicy::ExpandReferences,
            message_id: uuid::Uuid::new_v4().to_string(),
            images: vec![],
            files: vec![],
            user_agent: None,
        };
        let result = send_chat(State(state.clone()), Path("c-fm7".to_string()), Json(req))
            .await
            .expect("must not return Err — steering should succeed");

        assert!(result.0.queued, "message must be queued");
        assert!(
            result.0.steering,
            "must be routed as steering, not UserMessage"
        );
        let queued_event =
            phoenix_time::timer::timeout(std::time::Duration::from_secs(1), sse_rx.recv())
                .await
                .expect("queued event timeout")
                .expect("queued event");
        let SseEvent::SteerMessageQueued { message, .. } = queued_event else {
            panic!("expected steer_message_queued event");
        };
        assert_eq!(message.text, "continue please");
        let durable_queue = state
            .db
            .get_steering_queue("c-fm7")
            .await
            .expect("durable queue");
        assert_eq!(durable_queue.len(), 1, "broadcast follows durable append");
        assert_eq!(durable_queue[0].message_id, message.message_id);
    }

    #[tokio::test]
    async fn cancellation_commits_before_broadcast_and_reaches_every_live_client_once() {
        let state = make_state().await;
        state
            .db
            .create_conversation("c-cancel", "cancel", "/tmp", true, None, None)
            .await
            .expect("create");
        state
            .runtime
            .inject_handle_for_test("c-cancel", ConvState::LlmRequesting { attempt: 1 })
            .await;
        let mut first = state
            .runtime
            .subscribe("c-cancel")
            .await
            .expect("first client");
        let mut second = state
            .runtime
            .subscribe("c-cancel")
            .await
            .expect("second client");
        let message_id = uuid::Uuid::new_v4().to_string();

        let result = send_chat(
            State(state.clone()),
            Path("c-cancel".to_string()),
            Json(ChatRequest {
                text: "cancel me".to_string(),
                expansion_policy: ChatExpansionPolicy::ExpandReferences,
                message_id: message_id.clone(),
                images: Vec::new(),
                files: Vec::new(),
                user_agent: None,
            }),
        )
        .await
        .expect("enqueue");
        assert!(result.0.steering);
        for receiver in [&mut first, &mut second] {
            assert!(matches!(
                receiver.recv().await.expect("queued event"),
                SseEvent::SteerMessageQueued { .. }
            ));
        }

        let _ = cancel_steering_message(
            State(state.clone()),
            Path(("c-cancel".to_string(), message_id.clone())),
        )
        .await
        .expect("cancel");

        assert!(state
            .db
            .get_steering_queue("c-cancel")
            .await
            .expect("durable queue after cancel")
            .is_empty());
        for receiver in [&mut first, &mut second] {
            assert!(matches!(
                receiver.recv().await.expect("cancelled event"),
                SseEvent::SteerMessageCancelled { message_id: ref cancelled, .. }
                    if cancelled == &message_id
            ));
        }

        let _ = cancel_steering_message(State(state), Path(("c-cancel".to_string(), message_id)))
            .await
            .expect("idempotent retry");
        if let Ok(Ok(event)) =
            phoenix_time::timer::timeout(std::time::Duration::from_millis(25), first.recv()).await
        {
            panic!("idempotent retry published an unexpected event: {event:?}");
        }
    }

    #[tokio::test]
    async fn concurrent_steering_admissions_publish_committed_fifo_positions() {
        let state = make_state().await;
        state
            .db
            .create_conversation("c-order", "order", "/tmp", true, None, None)
            .await
            .expect("create");
        state
            .runtime
            .inject_handle_for_test("c-order", ConvState::LlmRequesting { attempt: 1 })
            .await;
        let mut events = state.runtime.subscribe("c-order").await.expect("client");

        let send = |message_id: &'static str, text: &'static str| {
            send_chat(
                State(state.clone()),
                Path("c-order".to_string()),
                Json(ChatRequest {
                    text: text.to_string(),
                    expansion_policy: ChatExpansionPolicy::ExpandReferences,
                    message_id: message_id.to_string(),
                    images: Vec::new(),
                    files: Vec::new(),
                    user_agent: None,
                }),
            )
        };
        let (first_result, second_result) =
            tokio::join!(send("order-a", "A"), send("order-b", "B"));
        assert!(first_result.expect("first admission").0.steering);
        assert!(second_result.expect("second admission").0.steering);

        let mut published = Vec::new();
        for _ in 0..2 {
            let SseEvent::SteerMessageQueued {
                message,
                queue_position,
                ..
            } = phoenix_time::timer::timeout(std::time::Duration::from_secs(1), events.recv())
                .await
                .expect("queued event timeout")
                .expect("queued event")
            else {
                panic!("expected queued event");
            };
            published.push((queue_position, message.message_id));
        }
        published.sort_by_key(|(position, _)| *position);

        let durable = state
            .db
            .get_steering_queue("c-order")
            .await
            .expect("durable queue");
        assert_eq!(
            published
                .iter()
                .map(|(position, _)| *position)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(
            published
                .iter()
                .map(|(_, id)| id.as_str())
                .collect::<Vec<_>>(),
            durable
                .iter()
                .map(|entry| entry.message_id.as_str())
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn idempotent_cancellation_retry_repairs_executor_without_false_sse() {
        let state = make_state().await;
        state
            .db
            .create_conversation("c-cancel-retry", "cancel retry", "/tmp", true, None, None)
            .await
            .expect("create");
        let mut executor_events = state
            .runtime
            .inject_handle_with_event_capture_for_test(
                "c-cancel-retry",
                ConvState::LlmRequesting { attempt: 1 },
            )
            .await;
        let mut sse = state
            .runtime
            .subscribe("c-cancel-retry")
            .await
            .expect("client");

        let _ = cancel_steering_message(
            State(state),
            Path(("c-cancel-retry".to_string(), "already-removed".to_string())),
        )
        .await
        .expect("idempotent retry");

        assert!(matches!(
            phoenix_time::timer::timeout(std::time::Duration::from_secs(1), executor_events.recv())
                .await
                .expect("executor notification timeout"),
            Some(Event::CancelSteerMessage { message_id }) if message_id == "already-removed"
        ));
        if let Ok(Ok(event)) =
            phoenix_time::timer::timeout(std::time::Duration::from_millis(25), sse.recv()).await
        {
            panic!("absent durable row published an unexpected SSE event: {event:?}");
        }
    }
}

#[cfg(test)]
mod lifecycle_handler_tests {
    use super::*;
    use crate::api::Database;
    use crate::chain_qa::ChainQa;
    use crate::platform::PlatformCapability;
    use crate::runtime::RuntimeManager;
    use crate::tools::mcp::McpClientManager;
    use axum::{body::Body, http::Request};
    use phoenix_llm::ModelRegistry;
    use serde_json::Value;
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn make_test_state() -> AppState {
        let db = Database::open_in_memory().await.expect("open db");
        let llm_registry = Arc::new(ModelRegistry::new_empty());
        let platform = PlatformCapability::None {
            details: "test".into(),
        };
        let mcp_manager = Arc::new(McpClientManager::new());
        let runtime = Arc::new(RuntimeManager::new(
            db.clone(),
            llm_registry.clone(),
            platform.clone(),
            mcp_manager.clone(),
            None,
        ));
        let terminals = runtime.terminals.clone();
        let message_retriever: std::sync::Arc<dyn crate::db::MessageRetriever> =
            std::sync::Arc::new(db.fts_retriever());
        let chain_qa = ChainQa::new(db.clone(), llm_registry.clone(), message_retriever.clone());
        let sessions = super::super::auth::SessionStore::new(db.clone(), String::new());
        AppState {
            slack_gateway_access: crate::slack_gateway::access_gate(),
            runtime,
            llm_registry,
            db,
            platform,
            mcp_manager,
            password: None,
            sessions,
            login_throttle: super::super::auth::LoginThrottle::new(),
            terminals,
            chain_qa,
            message_retriever,
            federation_tls_trust:
                phoenix_core::domain::instance_identity::PeerTlsTrust::PlatformRoots,
            remote_message_admission: Arc::default(),
            codex_login: super::super::codex_login::CodexLoginManager::new(),
            deployment: Arc::new(super::super::deployment::DeploymentConfig::for_tests()),
            runtime_env: Arc::new(phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect()),
            discovery: crate::discovery::start(crate::discovery::DiscoveryConfig {
                enabled: false,
                ..crate::discovery::DiscoveryConfig::from_env()
            }),
            resource_monitor: crate::api::resource_monitor::ResourceMonitor::new(),
        }
    }

    async fn seed_conversation(state: &AppState, id: &str) {
        state
            .db
            .create_conversation(id, id, "/tmp", true, None, None)
            .await
            .expect("create conversation");
    }

    #[tokio::test]
    async fn peer_import_requires_owner_authentication() {
        use phoenix_core::domain::instance_identity::InstanceId;
        let mut state = hard_delete_cascade_tests::make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "owner-password".to_string(),
            )
            .unwrap(),
        );
        state
            .runtime
            .enable_federation(crate::api::federation::gate::test_federation());
        let local = state.db.instance_id().await.unwrap();
        let body = serde_json::json!({
            "peer_display_name": "peer",
            "enrollment": {
                "receiver_instance_id": InstanceId::new(),
                "caller_instance_id": local,
                "receiver_base_url": "https://peer.example",
                "token": format!("phx_peer_{}", "a".repeat(43)),
                "tls_trust": { "kind": "platform_roots" },
            }
        });
        let app = create_router(state);

        let unauthorized = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/peers/import")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let imported = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/peers/import")
                    .header("content-type", "application/json")
                    .header("authorization", "Bearer owner-password")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(imported.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn peer_import_rejects_non_der_basic_constraints_without_persisting() {
        use base64::Engine as _;
        use phoenix_core::domain::instance_identity::InstanceId;
        use tower::ServiceExt as _;

        let mut state = hard_delete_cascade_tests::make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "owner-password".to_string(),
            )
            .unwrap(),
        );
        state
            .runtime
            .enable_federation(crate::api::federation::gate::test_federation());
        let local = state.db.instance_id().await.unwrap();
        for content in [
            vec![0x30, 0x03, 0x21, 0x01, 0xff],
            vec![0x30, 0x03, 0x01, 0x01, 0x01],
        ] {
            let peer = InstanceId::new();
            let mut params = rcgen::CertificateParams::new(Vec::<String>::new())
                .expect("empty SAN list is valid for CA certificates");
            params.is_ca = rcgen::IsCa::NoCa;
            params
                .custom_extensions
                .push(rcgen::CustomExtension::from_oid_content(
                    &[2, 5, 29, 19],
                    content,
                ));
            let key_pair = rcgen::KeyPair::generate().unwrap();
            let certificate = params.self_signed(&key_pair).unwrap();
            let certificate_pem = format!(
                "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
                base64::engine::general_purpose::STANDARD.encode(certificate.der())
            );
            let body = serde_json::json!({
                "peer_display_name": "peer",
                "enrollment": {
                    "receiver_instance_id": peer,
                    "caller_instance_id": local,
                    "receiver_base_url": "https://peer.example",
                    "token": format!("phx_peer_{}", "a".repeat(43)),
                    "tls_trust": {
                        "kind": "private_ca",
                        "certificate_pem": certificate_pem,
                    },
                }
            });

            let response = create_router(state.clone())
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/federation/peers/import")
                        .header("content-type", "application/json")
                        .header("authorization", "Bearer owner-password")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert!(state
                .db
                .federation_peer_connection(peer)
                .await
                .unwrap()
                .is_none());
        }
    }

    #[expect(clippy::too_many_lines, reason = "router authentication matrix")]
    #[tokio::test]
    async fn peer_and_owner_fallbacks_keep_their_auth_boundaries() {
        let mut state = make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "owner-password".to_string(),
            )
            .unwrap(),
        );
        let request = |method: &str, path: &str, bearer: Option<&str>| {
            let mut builder = Request::builder().method(method).uri(path);
            if let Some(token) = bearer {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
            builder.body(Body::empty()).unwrap()
        };
        let disabled = create_router(state.clone())
            .oneshot(request("POST", "/api/federation/peer/missing", None))
            .await
            .unwrap();
        assert_eq!(disabled.status(), StatusCode::FORBIDDEN);
        let disabled_share = create_router(state.clone())
            .oneshot(request("GET", "/api/share/missing/unknown", None))
            .await
            .unwrap();
        assert_eq!(disabled_share.status(), StatusCode::FORBIDDEN);

        state
            .runtime
            .enable_federation(crate::api::federation::gate::test_federation());
        let token = format!("phx_peer_{}", "a".repeat(43));
        state
            .db
            .replace_federation_enrollment(
                phoenix_core::domain::instance_identity::InstanceId::new(),
                &"peer".parse().unwrap(),
                &phoenix_core::domain::instance_identity::FederationCredentialVerifier::from_bearer(
                    token.as_bytes(),
                ),
            )
            .await
            .unwrap();
        let router = create_router(state);
        for (method, path, credential, expected) in [
            (
                "POST",
                "/api/private/projects/missing",
                Some("owner-password"),
                StatusCode::NOT_FOUND,
            ),
            (
                "POST",
                "/api/private/projects/missing",
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "GET",
                "/api/share/missing/unknown",
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "POST",
                "/api/federation/peer/missing",
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "POST",
                "/api/federation/peer/missing",
                Some("phx_peer_invalid"),
                StatusCode::UNAUTHORIZED,
            ),
            (
                "POST",
                "/api/federation/peer/missing",
                Some(token.as_str()),
                StatusCode::NOT_FOUND,
            ),
            (
                "GET",
                "/api/federation/peer/query-database",
                None,
                StatusCode::UNAUTHORIZED,
            ),
            (
                "GET",
                "/api/federation/peer/query-database",
                Some(token.as_str()),
                StatusCode::METHOD_NOT_ALLOWED,
            ),
            (
                "POST",
                "/api/federation/peer",
                Some("owner-password"),
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            let response = router
                .clone()
                .oneshot(request(method, path, credential))
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{method} {path}");
        }
    }

    #[tokio::test]
    async fn peer_query_database_requires_peer_auth_and_destination_identity() {
        use axum::body::to_bytes;
        use tower::ServiceExt as _;

        let mut state = make_test_state().await;
        let owner_password = "phx_peer_owner-password";
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                owner_password.to_string(),
            )
            .unwrap(),
        );
        state
            .runtime
            .enable_federation(crate::api::federation::gate::test_federation());
        let destination = state.db.instance_id().await.unwrap();
        let caller = phoenix_core::domain::instance_identity::InstanceId::new();
        let token = format!("phx_peer_{}", "a".repeat(43));
        state
            .db
            .replace_federation_enrollment(
                caller,
                &"peer".parse().unwrap(),
                &phoenix_core::domain::instance_identity::FederationCredentialVerifier::from_bearer(
                    token.as_bytes(),
                ),
            )
            .await
            .unwrap();
        let request_body = serde_json::json!({
            "destination_instance_id": destination,
            "sql": "SELECT 1"
        })
        .to_string();

        let unauthenticated = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/peer/query-database")
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request_body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);

        let owner_credential = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/peer/query-database")
                    .header(
                        axum::http::header::AUTHORIZATION,
                        format!("Bearer {owner_password}"),
                    )
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request_body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(owner_credential.status(), StatusCode::UNAUTHORIZED);

        let mismatch = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/peer/query-database")
                    .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({
                            "destination_instance_id": phoenix_core::domain::instance_identity::InstanceId::new(),
                            "sql": "SELECT 1"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(mismatch.status(), StatusCode::CONFLICT);

        let success = create_router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/peer/query-database")
                    .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(success.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(success.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["destination_instance_id"], destination.to_string());
        assert_eq!(body["caller_instance_id"], caller.to_string());
        assert_eq!(body["result"]["rows"][0][0]["value"], 1);
    }

    #[tokio::test]
    async fn peer_query_database_redacts_peer_bearers() {
        use axum::body::to_bytes;
        use phoenix_core::domain::instance_identity::{
            FederationCredentialVerifier, InstanceId, PEER_BEARER_REDACTION,
        };
        use tower::ServiceExt as _;

        let mut state = make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "owner-password".to_string(),
            )
            .unwrap(),
        );
        state
            .runtime
            .enable_federation(crate::api::federation::gate::test_federation());
        let destination = state.db.instance_id().await.unwrap();
        let caller = InstanceId::new();
        let token = format!("phx_peer_{}", "a".repeat(43));
        state
            .db
            .replace_federation_enrollment(
                caller,
                &"peer".parse().unwrap(),
                &FederationCredentialVerifier::from_bearer(token.as_bytes()),
            )
            .await
            .unwrap();
        let leaked = format!("phx_peer_{}", "L".repeat(43));
        let query = |sql: String| {
            Request::builder()
                .method("POST")
                .uri("/api/federation/peer/query-database")
                .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "destination_instance_id": destination, "sql": sql })
                        .to_string(),
                ))
                .unwrap()
        };

        let redacted = create_router(state)
            .oneshot(query(format!("SELECT 'printed {leaked} here' AS output")))
            .await
            .unwrap();
        assert_eq!(redacted.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(redacted.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(
            body["result"]["rows"][0][0]["value"],
            format!("printed {PEER_BEARER_REDACTION} here")
        );
    }

    #[tokio::test]
    async fn peer_query_database_bounds_body_before_json_extraction() {
        use tower::ServiceExt as _;

        let mut state = make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "owner-password".to_string(),
            )
            .unwrap(),
        );
        state
            .runtime
            .enable_federation(crate::api::federation::gate::test_federation());
        let caller = phoenix_core::domain::instance_identity::InstanceId::new();
        let token = format!("phx_peer_{}", "a".repeat(43));
        state
            .db
            .replace_federation_enrollment(
                caller,
                &"peer".parse().unwrap(),
                &phoenix_core::domain::instance_identity::FederationCredentialVerifier::from_bearer(
                    token.as_bytes(),
                ),
            )
            .await
            .unwrap();
        let oversized_body = " ".repeat(MAX_REMOTE_QUERY_REQUEST_BODY_BYTES + 1);

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/peer/query-database")
                    .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(oversized_body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn configured_password_in_peer_namespace_authenticates_owner_bearer() {
        use axum::body::to_bytes;
        use tower::ServiceExt as _;

        let mut state = make_test_state().await;
        let owner_password = "phx_peer_same-secret";
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                owner_password.to_string(),
            )
            .unwrap(),
        );
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri("/api/auth/status")
                    .header(
                        axum::http::header::AUTHORIZATION,
                        format!("Bearer {owner_password}"),
                    )
                    .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                        [127, 0, 0, 1],
                        45123,
                    ))))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["authenticated"], true);
    }

    #[tokio::test]
    async fn configured_password_in_peer_namespace_can_login_as_owner() {
        use tower::ServiceExt as _;

        let mut state = make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "phx_peer_same-secret".to_string(),
            )
            .unwrap(),
        );
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                        [127, 0, 0, 1],
                        45123,
                    ))))
                    .body(Body::from(r#"{"password":"phx_peer_same-secret"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response
            .headers()
            .contains_key(axum::http::header::SET_COOKIE));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // One request journey proves owner, peer, replacement, and revocation boundaries.
    async fn federation_enrollment_requires_owner_and_replaces_peer_credential() {
        use axum::body::to_bytes;
        use tower::ServiceExt as _;

        let mut state = make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "owner-password".to_string(),
            )
            .unwrap(),
        );
        state
            .runtime
            .enable_federation(crate::api::federation::gate::test_federation());
        let caller = phoenix_core::domain::instance_identity::InstanceId::new();
        let request_body = serde_json::json!({
            "caller_instance_id": caller,
            "caller_display_name": "peer",
            "receiver_base_url": "https://receiver.example"
        })
        .to_string();

        let first = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/enrollments")
                    .header(axum::http::header::AUTHORIZATION, "Bearer owner-password")
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request_body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::CREATED);
        let first_body = to_bytes(first.into_body(), usize::MAX).await.unwrap();
        let first_bundle: serde_json::Value = serde_json::from_slice(&first_body).unwrap();
        let first_token = first_bundle["token"].as_str().unwrap();

        let forbidden = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/enrollments")
                    .header(
                        axum::http::header::AUTHORIZATION,
                        format!("Bearer {first_token}"),
                    )
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request_body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(forbidden.status(), StatusCode::UNAUTHORIZED);

        let second = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/federation/enrollments")
                    .header(axum::http::header::AUTHORIZATION, "Bearer owner-password")
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::CREATED);
        let second_body = to_bytes(second.into_body(), usize::MAX).await.unwrap();
        let second_bundle: serde_json::Value = serde_json::from_slice(&second_body).unwrap();
        let second_token = second_bundle["token"].as_str().unwrap();
        assert_ne!(first_token, second_token);

        assert_eq!(
            state
                .db
                .authenticate_federation_verifier(
                    &phoenix_core::domain::instance_identity::FederationCredentialVerifier::from_bearer(
                        second_token.as_bytes(),
                    ),
                )
                .await
                .unwrap()
                .unwrap()
                .caller_instance_id,
            caller
        );

        let revoke = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/federation/enrollments/{caller}/revoke"))
                    .header(axum::http::header::AUTHORIZATION, "Bearer owner-password")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(revoke.status(), StatusCode::OK);

        assert!(state
            .db
            .authenticate_federation_verifier(
                &phoenix_core::domain::instance_identity::FederationCredentialVerifier::from_bearer(
                    first_token.as_bytes(),
                ),
            )
            .await
            .unwrap()
            .is_none());
        assert!(state
            .db
            .authenticate_federation_verifier(
                &phoenix_core::domain::instance_identity::FederationCredentialVerifier::from_bearer(
                    second_token.as_bytes(),
                ),
            )
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn legacy_pending_question_accepts_empty_body_dismissal() {
        let state = make_test_state().await;
        seed_conversation(&state, "legacy-question").await;
        let legacy_state: ConvState = serde_json::from_value(serde_json::json!({
            "type": "awaiting_user_response",
            "questions": [],
            "tool_use_id": "legacy-tool"
        }))
        .expect("deserialize pre-identity pending question");
        state
            .db
            .update_conversation_state("legacy-question", &legacy_state)
            .await
            .expect("persist legacy pending question");

        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/conversations/legacy-question/dismiss-question")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let conversation = state
            .db
            .get_conversation("legacy-question")
            .await
            .expect("load conversation");
        assert_eq!(conversation.state, ConvState::Idle);
    }

    #[tokio::test]
    async fn identified_pending_question_rejects_empty_body_with_actionable_conflict() {
        let state = make_test_state().await;
        seed_conversation(&state, "identified-question").await;
        state
            .db
            .update_conversation_state(
                "identified-question",
                &ConvState::AwaitingUserResponse {
                    ask_message_id: None,
                    questions: vec![],
                    tool_use_id: "provider-tool".into(),
                    request_authority: crate::state_machine::state::QuestionRequestAuthority::new(),
                },
            )
            .await
            .expect("persist identified pending question");

        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/conversations/identified-question/dismiss-question")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["error_type"], "question_request_identity_required");
        assert!(payload["error"]
            .as_str()
            .unwrap()
            .contains("Update Phoenix"));
        assert!(payload["error"].as_str().unwrap().contains("web client"));
        assert!(matches!(
            state
                .db
                .get_conversation("identified-question")
                .await
                .expect("load conversation")
                .state,
            ConvState::AwaitingUserResponse { .. }
        ));
    }

    #[tokio::test]
    async fn conversation_search_returns_typed_warming_error_before_reconcile() {
        let state = make_test_state().await;
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=test")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(payload["error_type"], "conversation_search_warming");
    }

    #[tokio::test]
    async fn retrieval_status_reports_failed_and_search_does_not_call_it_warming() {
        let mut state = make_test_state().await;
        let retriever = Arc::new(state.db.fts_retriever());
        let run = retriever.reconcile_with_admission(|| Ok(())).unwrap();
        drop(run);
        state.message_retriever = retriever;
        let router = create_router(state);
        for (path, expected) in [
            ("/api/deployment/retrieval", StatusCode::OK),
            ("/api/conversations/search?q=test", StatusCode::BAD_REQUEST),
        ] {
            let response = router
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let payload: Value = serde_json::from_slice(&body).unwrap();
            if expected == StatusCode::OK {
                assert_eq!(payload["state"], "failed");
                assert_eq!(payload["reason"]["kind"], "interrupted");
            } else {
                assert_eq!(payload["error_type"], "conversation_search_failed");
            }
        }
    }

    #[tokio::test]
    async fn retrieval_status_requires_auth_and_reports_successful_search() {
        let mut state = make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "retrieval-status-test-password".to_string(),
            )
            .unwrap(),
        );
        state
            .db
            .create_conversation("retrieval-ready", "ready", "/tmp/ready", true, None, None)
            .await
            .unwrap();
        state
            .db
            .add_message(
                "retrieval-hit",
                "retrieval-ready",
                &crate::db::MessageContent::user("reconciliationcanary"),
                None,
                None,
            )
            .await
            .unwrap();
        let retriever = Arc::new(state.db.fts_retriever());
        retriever.reconcile().await.unwrap();
        state.message_retriever = retriever;
        let router = create_router(state);
        let unauthenticated = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/deployment/retrieval")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        for path in [
            "/api/deployment/retrieval",
            "/api/conversations/search?q=reconciliationcanary",
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .header(
                            axum::http::header::AUTHORIZATION,
                            "Bearer retrieval-status-test-password",
                        )
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let payload: Value = serde_json::from_slice(&body).unwrap();
            if path == "/api/deployment/retrieval" {
                assert_eq!(payload["state"], "ready");
            } else {
                assert_eq!(payload["hits"].as_array().unwrap().len(), 1);
            }
        }
    }

    #[tokio::test]
    async fn deployment_observations_requires_auth_and_works_without_database_authority() {
        let mut state = make_test_state().await;
        state.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(
                "observation-password".to_string(),
            )
            .unwrap(),
        );
        state.db.pool().close().await;
        let runtime = Arc::clone(&state.runtime);
        let temporary_root = state.runtime_env.tmp_root().to_string_lossy().into_owned();
        let router = create_router(state);
        let unauthorized = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/deployment/observations")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        for _ in 0..2 {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/deployment/observations")
                        .header(
                            axum::http::header::AUTHORIZATION,
                            "Bearer observation-password",
                        )
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let payload: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(payload["failures"].as_array().unwrap().len(), 10);
            assert!(payload["filesystems"].is_array());
            assert!(payload["filesystems"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|filesystem| filesystem["locations"].as_array().unwrap())
                .any(|location| location["label"] == "Temporary directory"
                    && location["path"].as_str() == Some(temporary_root.as_str())));
            assert!(payload["measurement_errors"].is_array());
            assert!(payload["local_authority_failure_boundary"].is_null());
            assert!(!runtime.fatal_local_authority_is_latched());
        }
    }

    #[tokio::test]
    async fn deployment_sqlite_workload_rejects_invalid_window_values() {
        let state = make_test_state().await;
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/deployment/sqlite-workload?window=bogus")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn deployment_sqlite_workload_returns_closed_category_rows() {
        let state = make_test_state().await;
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/deployment/sqlite-workload?window=one_hour")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(payload["window"], "one_hour");
        assert!(payload["writer_categories"].is_array());
        assert!(payload["reads"].is_array());
        assert!(payload["read_families"].is_array());
        let writer_categories = payload["writer_categories"]
            .as_array()
            .expect("writer categories array");
        let read_categories = payload["reads"].as_array().expect("read categories array");
        let read_families = payload["read_families"]
            .as_array()
            .expect("read families array");
        assert!(!writer_categories.is_empty());
        assert!(!read_categories.is_empty());
        assert_eq!(read_families.len(), 6);
        assert_eq!(writer_categories[0]["category"], "message_persistence");
        assert_eq!(read_categories[0]["category"], "message_persistence");
        assert_eq!(read_families[0]["family"], "active_list");
        assert_eq!(read_families[0]["success_count"], 0);
        assert_eq!(read_families[0]["failure_count"], 0);
        assert_eq!(read_families[0]["abandoned_count"], 0);
        assert!(read_families[0].get("attempt_count").is_none());
        assert_eq!(read_families[0]["logical_elapsed"]["sample_count"], 0);
    }

    #[tokio::test]
    async fn conversation_search_returns_warming_when_live_index_is_stale() {
        let mut state = make_test_state().await;
        seed_conversation(&state, "conv-stale-search").await;
        let retriever = state.db.fts_retriever();
        retriever.reconcile().await.unwrap();
        state.message_retriever = Arc::new(retriever);
        state
            .db
            .add_message(
                "m-unindexed-search",
                "conv-stale-search",
                &crate::db::MessageContent::user("newly committed search content"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query("DELETE FROM message_fts_rows WHERE message_id = ?")
            .bind("m-unindexed-search")
            .execute(state.db.pool())
            .await
            .unwrap();

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=absentterm")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(payload["error_type"], "conversation_search_warming");
    }

    #[tokio::test]
    async fn conversation_search_rejects_partial_results_when_live_index_is_stale() {
        let mut state = make_test_state().await;
        seed_conversation(&state, "conv-indexed-search").await;
        seed_conversation(&state, "conv-stale-search").await;
        state
            .db
            .add_message(
                "m-indexed-search",
                "conv-indexed-search",
                &crate::db::MessageContent::user("shared searchable phrase"),
                None,
                None,
            )
            .await
            .unwrap();
        let retriever = state.db.fts_retriever();
        retriever.reconcile().await.unwrap();
        state.message_retriever = Arc::new(retriever);
        state
            .db
            .add_message(
                "m-stale-search",
                "conv-stale-search",
                &crate::db::MessageContent::user("shared searchable phrase"),
                None,
                None,
            )
            .await
            .unwrap();
        sqlx::query("DELETE FROM message_fts_rows WHERE message_id = ?")
            .bind("m-stale-search")
            .execute(state.db.pool())
            .await
            .unwrap();

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=shared")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");

        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(payload["error_type"], "conversation_search_warming");
    }

    #[tokio::test]
    async fn conversation_search_answers_after_a_close() {
        let mut state = make_test_state().await;
        for id in ["conv-closed", "conv-open"] {
            seed_conversation(&state, id).await;
        }
        state
            .db
            .add_message(
                "m-open",
                "conv-open",
                &crate::db::MessageContent::user("marmalade in an open conversation"),
                None,
                None,
            )
            .await
            .unwrap();
        let retriever = state.db.fts_retriever();
        retriever.reconcile().await.unwrap();
        state.message_retriever = Arc::new(retriever);
        let router = create_router(state);
        let call = |method: &str, uri: &str| {
            router.clone().oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request"),
            )
        };
        let search = "/api/conversations/search?q=marmalade";

        let before = call("GET", search).await.expect("router response");
        assert_eq!(before.status(), StatusCode::OK);
        let close = call("POST", "/api/product-conversations/conv-closed/close")
            .await
            .expect("router response");
        assert_eq!(close.status(), StatusCode::OK);

        for (uri, expected) in [
            (search, "conv-open"),
            ("/api/conversations/search?q=closed", "conv-closed"),
        ] {
            let after = call("GET", uri).await.expect("router response");
            let status = after.status();
            let body = axum::body::to_bytes(after.into_body(), usize::MAX)
                .await
                .expect("body bytes");
            assert_eq!(
                status,
                StatusCode::OK,
                "{uri}: {}",
                String::from_utf8_lossy(&body)
            );
            let payload: Value = serde_json::from_slice(&body).expect("json body");
            let hits = payload["hits"].as_array().expect("hits array");
            assert!(
                hits.iter().any(|hit| hit["conversation_id"] == expected),
                "{uri}: {payload}"
            );
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn conversation_search_returns_best_hit_per_top_level_user_conversation() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-root", "root", "/tmp/root", true, None, None)
            .await
            .expect("create root");
        state
            .db
            .create_conversation("conv-arch", "arch", "/tmp/arch", true, None, None)
            .await
            .expect("create archived");
        state
            .db
            .create_conversation(
                "conv-child",
                "child",
                "/tmp/child",
                true,
                Some("conv-root"),
                None,
            )
            .await
            .expect("create child");
        state
            .db
            .add_message(
                "m-root-1",
                "conv-root",
                &crate::db::MessageContent::user("alphaomega one"),
                None,
                None,
            )
            .await
            .expect("add root 1");
        state
            .db
            .add_message(
                "m-root-2",
                "conv-root",
                &crate::db::MessageContent::user("alphaomega two"),
                None,
                None,
            )
            .await
            .expect("add root 2");
        state
            .db
            .add_message(
                "m-arch",
                "conv-arch",
                &crate::db::MessageContent::user("alphaomega archived"),
                None,
                None,
            )
            .await
            .expect("add arch");
        state
            .db
            .add_message(
                "m-child",
                "conv-child",
                &crate::db::MessageContent::user("alphaomega child"),
                None,
                None,
            )
            .await
            .expect("add child");
        state
            .db
            .set_legacy_conversation_archived("conv-arch")
            .await
            .expect("archive");
        let retriever = state.db.fts_retriever();
        retriever.reconcile().await.expect("reconcile");
        let mut state = state;
        state.message_retriever = std::sync::Arc::new(retriever);

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=alphaomega")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        let hits = payload["hits"].as_array().expect("hits array");
        assert_eq!(hits.len(), 2);
        let root_hit = hits
            .iter()
            .find(|hit| hit["conversation_id"] == "conv-root")
            .expect("root hit");
        assert_eq!(root_hit["slug"], "root");
        assert_eq!(root_hit["archived"], false);
        let archived_hit = hits
            .iter()
            .find(|hit| hit["conversation_id"] == "conv-arch")
            .expect("archived hit");
        assert_eq!(archived_hit["slug"], "arch");
        assert_eq!(archived_hit["archived"], true);
        let conversation_ids: std::collections::HashSet<_> = hits
            .iter()
            .map(|hit| hit["conversation_id"].as_str().expect("conversation id"))
            .collect();
        assert!(conversation_ids.contains("conv-root"));
        assert!(conversation_ids.contains("conv-arch"));
        assert!(!conversation_ids.contains("conv-child"));
    }

    #[tokio::test]
    async fn conversation_search_limit_is_clamped_server_side() {
        let state = make_test_state().await;
        for index in 0..25 {
            let conversation_id = format!("conv-limit-{index}");
            let slug = format!("limit-{index}");
            state
                .db
                .create_conversation(&conversation_id, &slug, "/tmp/limit", true, None, None)
                .await
                .expect("create limit conv");
            state
                .db
                .add_message(
                    &format!("m-limit-{index}"),
                    &conversation_id,
                    &crate::db::MessageContent::user(format!("limitclamp unique{index}")),
                    None,
                    None,
                )
                .await
                .expect("add limit message");
        }
        let retriever = state.db.fts_retriever();
        retriever.reconcile().await.expect("reconcile");
        let mut state = state;
        state.message_retriever = std::sync::Arc::new(retriever);

        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=limitclamp&limit=100")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(payload["hits"].as_array().expect("hits array").len(), 20);

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=limitclamp&limit=0")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(payload["hits"].as_array().expect("hits array").len(), 1);
    }

    #[tokio::test]
    async fn conversation_search_does_not_starve_other_conversations_after_many_top_hits() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-many", "many", "/tmp/many", true, None, None)
            .await
            .expect("create many");
        state
            .db
            .create_conversation("conv-other", "other", "/tmp/other", true, None, None)
            .await
            .expect("create other");
        for index in 0..12 {
            state
                .db
                .add_message(
                    &format!("m-many-{index}"),
                    "conv-many",
                    &crate::db::MessageContent::user(format!("palette-starve repeated {index}")),
                    None,
                    None,
                )
                .await
                .expect("add many");
        }
        state
            .db
            .add_message(
                "m-other",
                "conv-other",
                &crate::db::MessageContent::user("palette-starve survivor"),
                None,
                None,
            )
            .await
            .expect("add other");
        let retriever = state.db.fts_retriever();
        retriever.reconcile().await.expect("reconcile");
        let mut state = state;
        state.message_retriever = std::sync::Arc::new(retriever);

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=palette-starve")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        let conversation_ids: std::collections::HashSet<_> = payload["hits"]
            .as_array()
            .expect("hits array")
            .iter()
            .map(|hit| hit["conversation_id"].as_str().expect("conversation id"))
            .collect();
        assert!(conversation_ids.contains("conv-many"));
        assert!(conversation_ids.contains("conv-other"));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn conversation_search_excludes_archived_deletion_pending_before_limit() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-delete", "delete", "/tmp/delete", true, None, None)
            .await
            .expect("create delete");
        state
            .db
            .create_conversation("conv-visible", "visible", "/tmp/visible", true, None, None)
            .await
            .expect("create visible");
        state
            .db
            .add_message(
                "m-delete",
                "conv-delete",
                &crate::db::MessageContent::user("deletepending hidden"),
                None,
                None,
            )
            .await
            .expect("add delete");
        state
            .db
            .add_message(
                "m-visible",
                "conv-visible",
                &crate::db::MessageContent::user("deletepending shown"),
                None,
                None,
            )
            .await
            .expect("add visible");
        state
            .db
            .set_legacy_conversation_archived("conv-delete")
            .await
            .expect("archive delete");
        let columns: Vec<String> = sqlx::query("PRAGMA table_info(conversation_creation_jobs)")
            .fetch_all(state.db.pool())
            .await
            .expect("creation job columns")
            .into_iter()
            .map(|row| row.get("name"))
            .collect();
        if columns.iter().any(|name| name == "status") {
            sqlx::query(
                "INSERT INTO conversation_creation_jobs (
                    id, conversation_id, message_id, status, stage, attempt, generation,
                    intent_json, error, accepted_at, provisioning_started_at, completed_at,
                    failed_at, cancelled_at, deletion_requested_at, created_at, updated_at
                 ) VALUES (
                    'job-delete-handler', 'conv-delete', NULL, 'deletion_pending', 'finalize', 0, 0,
                    '{\"kind\":\"direct\",\"cwd\":\"/tmp/delete\",\"prompt\":\"x\",\"model\":null,\"images\":[],\"files\":[]}',
                    NULL, '2026-01-01T00:00:00Z', NULL, NULL, NULL, NULL,
                    '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
                 )",
            )
            .execute(state.db.pool())
            .await
            .expect("insert deletion_pending job");
        } else {
            sqlx::query(
                "INSERT INTO conversation_creation_jobs (
                    id, conversation_id, message_id, phase, intent_json,
                    error, accepted_at, provisioning_started_at, completed_at, failed_at,
                    created_at, updated_at
                 ) VALUES (
                    'job-delete-handler', 'conv-delete', NULL, 'accepted',
                    '{\"kind\":\"direct\",\"cwd\":\"/tmp/delete\",\"prompt\":\"x\",\"model\":null,\"images\":[],\"files\":[]}',
                    'deletion_pending sentinel',
                    '2026-01-01T00:00:00Z', NULL, NULL, NULL,
                    '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
                 )",
            )
            .execute(state.db.pool())
            .await
            .expect("insert deletion_pending job");
            sqlx::query(
                "ALTER TABLE conversation_creation_jobs RENAME TO conversation_creation_jobs_base",
            )
            .execute(state.db.pool())
            .await
            .expect("rename creation jobs table");
            sqlx::query(
                "CREATE VIEW conversation_creation_jobs AS
                 SELECT id, conversation_id,
                        CASE
                            WHEN error = 'deletion_pending sentinel' THEN 'deletion_pending'
                            ELSE phase
                        END AS status
                 FROM conversation_creation_jobs_base",
            )
            .execute(state.db.pool())
            .await
            .expect("create creation jobs view");
        }
        let retriever = state.db.fts_retriever();
        retriever.reconcile().await.expect("reconcile");
        let mut state = state;
        state.message_retriever = std::sync::Arc::new(retriever);

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=deletepending")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        let hits = payload["hits"].as_array().expect("hits array");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["conversation_id"], "conv-visible");
    }

    #[tokio::test]
    async fn conversation_search_prefix_matches_final_token() {
        let state = make_test_state().await;
        state
            .db
            .create_conversation("conv-prefix", "prefix", "/tmp/prefix", true, None, None)
            .await
            .expect("create prefix conv");
        state
            .db
            .add_message(
                "m-prefix",
                "conv-prefix",
                &crate::db::MessageContent::user("observed kangaroo"),
                None,
                None,
            )
            .await
            .expect("add prefix message");
        let retriever = state.db.fts_retriever();
        retriever.reconcile().await.expect("reconcile");
        let mut state = state;
        state.message_retriever = std::sync::Arc::new(retriever);

        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/conversations/search?q=observed%20kang")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("router response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body bytes");
        let payload: Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(payload["hits"][0]["message_id"], "m-prefix");
    }
}

#[cfg(test)]
mod handoff_capacity_api_tests {
    use super::hard_delete_cascade_tests::make_test_state;
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::Request,
    };
    use tower::ServiceExt;

    struct SummaryLlm;
    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for SummaryLlm {
        async fn complete(
            &self,
            _request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            Ok(phoenix_llm::LlmResponse {
                provider_replay: None,
                content: vec![phoenix_llm::ContentBlock::text(
                    "Fresh real summary: unfinished task and correction retained",
                )],
                end_turn: true,
                usage: phoenix_llm::Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            })
        }
        #[allow(clippy::unnecessary_literal_bound)]
        fn model_id(&self) -> &str {
            "claude-sonnet-5-5"
        }
    }

    async fn post(
        state: &AppState,
        id: &str,
        action: &str,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/conversations/{id}/{action}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // complete API recovery scenario
    async fn exhausted_ordinary_and_coordinator_rows_support_review_and_regeneration() {
        for coordinator in [false, true] {
            let state = super::hard_delete_cascade_tests::make_test_state_with_llm(
                std::sync::Arc::new(SummaryLlm),
            )
            .await;
            state.runtime.start_sub_agent_handler().await;
            let conversation = if coordinator {
                state
                    .db
                    .get_or_create_coordinator(
                        None,
                        phoenix_core::llm_language::LlmLanguage::default(),
                    )
                    .await
                    .unwrap()
            } else {
                state
                    .db
                    .create_conversation(
                        "legacy-capacity",
                        "legacy-capacity",
                        "/tmp",
                        true,
                        None,
                        None,
                    )
                    .await
                    .unwrap()
            };
            state
                .db
                .add_message(
                    "original-user",
                    &conversation.id,
                    &crate::db::MessageContent::user("Unfinished task and correction"),
                    None,
                    None,
                )
                .await
                .unwrap();
            state
                .db
                .add_message(
                    "legacy-boundary",
                    &conversation.id,
                    &crate::db::MessageContent::continuation("legacy generic notice"),
                    None,
                    None,
                )
                .await
                .unwrap();
            state
                .db
                .update_conversation_state(
                    &conversation.id,
                    &ConvState::ContextExhausted {
                        summary: "legacy generic notice".to_string(),
                    },
                )
                .await
                .unwrap();
            let mut events = state
                .runtime
                .conversation_broadcaster(&conversation.id)
                .await
                .subscribe();
            let (status, body) = post(
                &state,
                &conversation.id,
                "handoff-review",
                serde_json::json!({"handoff":"short handoff", "shorten":false}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["shortening"]["kind"], "not_requested");
            assert!(
                state
                    .runtime
                    .try_get_handle(&conversation.id)
                    .await
                    .is_none(),
                "one-shot review actor must be retired before the response"
            );
            assert!(
                !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                    event,
                    crate::runtime::SseEvent::ConversationBecameTerminal { .. }
                )),
                "review must not emit terminal lifecycle notifications"
            );
            let (status, body) = post(
                &state,
                &conversation.id,
                "trigger-continuation",
                serde_json::json!({}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let completed =
                phoenix_time::timer::timeout(std::time::Duration::from_secs(10), async {
                    loop {
                        if matches!(
                            events.recv().await.unwrap(),
                            crate::runtime::SseEvent::ConversationBecameTerminal { .. }
                        ) {
                            break;
                        }
                    }
                })
                .await;
            assert!(
                completed.is_ok(),
                "regenerated summary did not complete; coordinator={coordinator}, persisted={:?}",
                state
                    .db
                    .get_conversation(&conversation.id)
                    .await
                    .unwrap()
                    .state
            );
            let regenerated = state.db.get_conversation(&conversation.id).await.unwrap();
            assert!(
                matches!(regenerated.state, ConvState::ContextExhausted { summary } if summary == "Fresh real summary: unfinished task and correction retained")
            );
            assert!(
                !std::iter::from_fn(|| events.try_recv().ok()).any(|event| matches!(
                    event,
                    crate::runtime::SseEvent::ConversationBecameTerminal { .. }
                )),
                "regeneration completes with one terminal notification"
            );
            let messages = state.db.get_messages(&conversation.id).await.unwrap();
            assert!(messages
                .iter()
                .any(|message| message.message_id == "original-user"));
            assert!(messages
                .iter()
                .any(|message| message.message_id == "legacy-boundary"));
            assert!(state
                .db
                .get_conversation(&conversation.id)
                .await
                .unwrap()
                .continued_in_conv_id
                .is_none());
        }
    }

    #[tokio::test]
    async fn already_reserved_successor_is_returned_without_revalidating_losing_handoff() {
        let state = make_test_state().await;
        let conversation = state
            .db
            .create_conversation(
                "capacity-existing",
                "capacity-existing",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &conversation.id,
                &ConvState::ContextExhausted {
                    summary: "original".to_string(),
                },
            )
            .await
            .unwrap();
        let crate::db::ContinueOutcome::Created(successor) = state
            .db
            .continue_conversation(&conversation.id)
            .await
            .unwrap()
        else {
            panic!("created")
        };
        let (status, body) = post(&state, &conversation.id, "continue", serde_json::json!({"handoff":"oversized ".repeat(200_000), "message_id":"losing-opening"})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["conversation_id"], successor.id);
        let (status, _) = post(
            &state,
            &conversation.id,
            "trigger-continuation",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // complete API recovery scenario
    async fn reviewed_candidate_acceptance_preserves_generated_authority_and_original_failure() {
        let state = make_test_state().await;
        let conversation = state
            .db
            .create_conversation(
                "capacity-candidate",
                "capacity-candidate",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        let failure = ConvState::RecoverableContinuationFailure {
            failure: phoenix_core::domain::sm_state::RecoverableContinuationFailure {
                request: phoenix_core::domain::sm_state::ContinuationSummaryRequest {
                    operation_id: "failed-operation".to_string(),
                    rejected_tool_calls: vec![],
                    attempt: 1,
                },
                error_kind: crate::db::ErrorKind::ContextCapacityConflict,
                message: "too large".to_string(),
            },
        };
        state
            .db
            .update_conversation_state(&conversation.id, &failure)
            .await
            .unwrap();
        state
            .db
            .add_message(
                "original-context",
                &conversation.id,
                &crate::db::MessageContent::user("original task"),
                None,
                None,
            )
            .await
            .unwrap();
        state
            .db
            .save_continuation_handoff_candidate(&crate::db::ContinuationHandoffCandidate {
                id: "reviewed-candidate".to_string(),
                conversation_id: conversation.id.clone(),
                origin: crate::db::ContinuationCandidateOrigin::AiShortening {
                    revision: crate::db::ContinuationSourceRevision::Operation {
                        operation_id: "failed-operation".to_string(),
                        attempt: 1,
                    },
                },
                source: crate::db::ContinuationCandidateSource::UnattributedInput,
                text: "short generated context".to_string(),
            })
            .await
            .unwrap();
        let (status, _) = post(&state, &conversation.id, "continue", serde_json::json!({"handoff":"different text", "message_id":"opening", "source":{"kind":"candidate", "candidate_id":"reviewed-candidate"}})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(state
            .db
            .get_conversation(&conversation.id)
            .await
            .unwrap()
            .continued_in_conv_id
            .is_none());
        let (status, body) = post(&state, &conversation.id, "continue", serde_json::json!({"handoff":"short generated context", "message_id":"opening", "source":{"kind":"candidate", "candidate_id":"reviewed-candidate"}})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "accepted", "{body}");
        let intent = state
            .db
            .continuation_dispatch_intent(&conversation.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(intent.opening_authority, phoenix_core::domain::product_conversation::ContinuationOpeningAuthority::GeneratedPredecessorContext);
        assert_eq!(
            state
                .db
                .get_conversation(&conversation.id)
                .await
                .unwrap()
                .state,
            failure
        );
        assert!(state
            .db
            .get_messages(&conversation.id)
            .await
            .unwrap()
            .iter()
            .any(|message| message.message_id == "original-context"));
        let mut opening_events = state
            .runtime
            .conversation_broadcaster(&intent.successor_conversation_id)
            .await
            .subscribe();
        crate::runtime::direct_turn_worker::dispatch_standalone(
            state.runtime.clone(),
            &intent.successor_conversation_id,
        )
        .await
        .unwrap();
        phoenix_time::timer::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let crate::runtime::SseEvent::Message { message, .. } = opening_events.recv().await.unwrap() {
                    if matches!(message.content, crate::db::MessageContent::Continuation(content) if content.summary == "short generated context") { break; }
                }
            }
        }).await.expect("generated opening materializes through the durable turn worker");
        let receipt = state
            .db
            .read_continuation_opening(&intent.successor_conversation_id)
            .await
            .unwrap();
        assert!(matches!(receipt, crate::db::ContinuationOpeningRead::Accepted { opening_authority: phoenix_core::domain::product_conversation::ContinuationOpeningAuthority::GeneratedPredecessorContext, .. }));
    }

    #[tokio::test]
    async fn stale_generated_candidate_is_rejected_after_source_regeneration() {
        let state = make_test_state().await;
        let conversation = state
            .db
            .create_conversation("stale-preview", "stale-preview", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &conversation.id,
                &ConvState::ContextExhausted {
                    summary: "source-a".to_string(),
                },
            )
            .await
            .unwrap();
        let source_a = state.db.get_conversation(&conversation.id).await.unwrap();
        state
            .db
            .save_continuation_handoff_candidate(&crate::db::ContinuationHandoffCandidate {
                id: "stale-preview-a".to_string(),
                conversation_id: conversation.id.clone(),
                origin: crate::db::ContinuationCandidateOrigin::AiShortening {
                    revision: crate::db::ContinuationSourceRevision::ExhaustedState {
                        state_updated_at: source_a.state_updated_at,
                    },
                },
                source: crate::db::ContinuationCandidateSource::UnattributedInput,
                text: "candidate-a".to_string(),
            })
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &conversation.id,
                &ConvState::ContextExhausted {
                    summary: "source-b".to_string(),
                },
            )
            .await
            .unwrap();
        let (status, _) = post(&state, &conversation.id, "continue", serde_json::json!({"handoff":"candidate-a", "message_id":"opening", "source":{"kind":"candidate", "candidate_id":"stale-preview-a"}})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(state
            .db
            .get_conversation(&conversation.id)
            .await
            .unwrap()
            .continued_in_conv_id
            .is_none());
        assert_eq!(
            state
                .db
                .continuation_handoff_candidates(&conversation.id)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn source_only_review_record_cannot_be_accepted_or_reviewed_as_generated() {
        let state = make_test_state().await;
        let conversation = state
            .db
            .create_conversation("review-input", "review-input", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &conversation.id,
                &ConvState::ContextExhausted {
                    summary: "original".into(),
                },
            )
            .await
            .unwrap();
        let current = state.db.get_conversation(&conversation.id).await.unwrap();
        state
            .db
            .save_continuation_handoff_candidate(&crate::db::ContinuationHandoffCandidate {
                id: "input-only".into(),
                conversation_id: conversation.id.clone(),
                origin: crate::db::ContinuationCandidateOrigin::ReviewInput {
                    revision: crate::db::ContinuationSourceRevision::ExhaustedState {
                        state_updated_at: current.state_updated_at,
                    },
                },
                source: crate::db::ContinuationCandidateSource::UnattributedInput,
                text: "exact draft".into(),
            })
            .await
            .unwrap();
        for action in ["continue", "handoff-review"] {
            let (status, _) = post(&state, &conversation.id, action, serde_json::json!({"handoff":"exact draft", "message_id":"opening", "shorten":true, "source":{"kind":"candidate", "candidate_id":"input-only"}})).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        assert!(state
            .db
            .get_conversation(&conversation.id)
            .await
            .unwrap()
            .continued_in_conv_id
            .is_none());
    }

    #[tokio::test]
    async fn continuation_admission_preserves_history_conflict_type() {
        for (id, error_type, error) in [(
            "continue-history",
            "target_unavailable",
            "Conversation is unavailable for continuation admission",
        )] {
            let state = make_test_state().await;
            state
                .db
                .create_conversation(id, id, "/tmp", true, None, None)
                .await
                .unwrap();
            state
                .db
                .update_conversation_state(
                    id,
                    &ConvState::ContextExhausted {
                        summary: "retained boundary".to_string(),
                    },
                )
                .await
                .unwrap();
            let conversation = state.db.get_conversation(id).await.unwrap();
            sqlx::query(
                "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
            )
            .bind(conversation.product_conversation_id.as_str())
            .execute(state.db.pool())
            .await
            .unwrap();
            let before = state.db.get_conversation(id).await.unwrap();
            let messages = serde_json::to_value(state.db.get_messages(id).await.unwrap()).unwrap();
            let (status, body) = post(
                &state,
                id,
                "continue",
                serde_json::json!({
                    "handoff": "explicit manual handoff",
                    "message_id": "opening",
                    "source": { "kind": "manual" },
                }),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["error_type"], error_type);
            assert_eq!(body["error"], error);
            let after = state.db.get_conversation(id).await.unwrap();
            assert!(after.continued_in_conv_id.is_none());
            assert_eq!(
                serde_json::to_value(after.state).unwrap(),
                serde_json::to_value(before.state).unwrap(),
            );
            assert_eq!(after.state_updated_at, before.state_updated_at);
            assert_eq!(
                serde_json::to_value(state.db.get_messages(id).await.unwrap()).unwrap(),
                messages,
            );
            assert!(state
                .db
                .continuation_dispatch_intent(id)
                .await
                .unwrap()
                .is_none());
        }
    }

    #[tokio::test]
    async fn continuation_admission_returns_typed_capacity_conflict_without_successor() {
        let state = make_test_state().await;
        let conversation = state
            .db
            .create_conversation("capacity-admit", "capacity-admit", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &conversation.id,
                &ConvState::ContextExhausted {
                    summary: "original".to_string(),
                },
            )
            .await
            .unwrap();
        let oversized = "<".repeat(1_000_000);
        state
            .db
            .update_conversation_state(
                &conversation.id,
                &ConvState::ContextExhausted {
                    summary: oversized.clone(),
                },
            )
            .await
            .unwrap();
        state
            .db
            .add_message(
                "large-generated-source",
                &conversation.id,
                &crate::db::MessageContent::continuation(oversized.clone()),
                None,
                None,
            )
            .await
            .unwrap();
        let (status, body) = post(
            &state,
            &conversation.id,
            "continue",
            serde_json::json!({"handoff":oversized, "message_id":"opening", "source":{"kind":"summary", "message_id":"large-generated-source"}}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error_type"], "continuation_capacity_conflict");
        assert_eq!(body["capacity"]["status"]["kind"], "handoff_too_large");
        assert!(state
            .db
            .get_conversation(&conversation.id)
            .await
            .unwrap()
            .continued_in_conv_id
            .is_none());
    }
}

#[cfg(test)]
mod continuation_admission_tests {
    use super::*;

    #[test]
    fn continuation_message_id_rejects_empty_client_turn_key() {
        assert!(matches!(
            continuation_message_id(String::new()),
            Err(AppError::BadRequest(_))
        ));
    }

    #[test]
    fn continuation_message_id_accepts_client_turn_key() {
        assert!(continuation_message_id("client-turn-1".to_string()).is_ok());
    }
}

#[cfg(test)]
mod conversation_route_tests {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use super::*;
    use crate::api::handlers::hard_delete_cascade_tests::make_test_state;
    use crate::db::{ContinuationContent, ContinueOutcome, ConvState, MessageContent};

    #[tokio::test]
    async fn retry_continuation_opening_reuses_exact_pending_intent() {
        use phoenix_workflow::ClientTurnKey;

        let state = make_test_state().await;
        let parent = state
            .db
            .create_conversation("pending-root", "pending-root", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &parent.id,
                &ConvState::ContextExhausted {
                    summary: "predecessor summary".to_string(),
                },
            )
            .await
            .unwrap();
        let (outcome, pending) = state
            .db
            .continue_conversation_with_intent(
                &parent.id,
                crate::db::NewContinuationDispatchIntent::user_authorized(
                    ClientTurnKey::new("stable-opening-message").unwrap(),
                    "the original accepted handoff".to_string(),
                    Some("original-client".to_string()),
                ),
            )
            .await
            .unwrap();
        let ContinueOutcome::Created(successor) = outcome else {
            panic!("expected a reserved successor");
        };
        let pending = pending.expect("persisted opening intent");

        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/conversations/{}/retry-continuation-opening",
                        parent.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["conversation_id"], successor.id);

        let still_pending = state
            .db
            .continuation_dispatch_intent(&parent.id)
            .await
            .unwrap()
            .expect("unsettled opening remains retryable");
        assert_eq!(still_pending.message_id, pending.message_id);
        assert_eq!(still_pending.handoff, pending.handoff);
        assert_eq!(still_pending.user_agent, pending.user_agent);
        assert_eq!(still_pending.opening_authority, pending.opening_authority);
        assert_eq!(
            still_pending.successor_conversation_id,
            pending.successor_conversation_id
        );
    }

    #[tokio::test]
    async fn retry_continuation_opening_without_pending_intent_does_not_create_successor() {
        let state = make_test_state().await;
        let parent = state
            .db
            .create_conversation(
                "no-pending-root",
                "no-pending-root",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &parent.id,
                &ConvState::ContextExhausted {
                    summary: "predecessor summary".to_string(),
                },
            )
            .await
            .unwrap();

        let response = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!(
                        "/api/conversations/{}/retry-continuation-opening",
                        parent.id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert!(state
            .db
            .get_conversation(&parent.id)
            .await
            .unwrap()
            .continued_in_conv_id
            .is_none());
        assert!(state
            .db
            .continuation_dispatch_intent(&parent.id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn product_conversation_route_resolves_product_id_to_its_canonical_root() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root-slug", "/tmp", true, None, None)
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(
                &root.id,
                &ConvState::ContextExhausted {
                    summary: "exhausted".to_string(),
                },
            )
            .await
            .unwrap();
        let successor = match state.db.continue_conversation(&root.id).await.unwrap() {
            ContinueOutcome::Created(conversation) => conversation,
            other @ (ContinueOutcome::AlreadyContinued(_)
            | ContinueOutcome::ParentNotContextExhausted { .. }) => {
                panic!("expected continuation, got {other:?}")
            }
        };
        state
            .db
            .add_message(
                "handoff",
                &root.id,
                &MessageContent::Continuation(ContinuationContent {
                    summary: "handoff".to_string(),
                }),
                None,
                None,
            )
            .await
            .unwrap();
        let response = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}/route",
                        root.product_conversation_id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(body["transcript_row_id"], root.id);
        assert_ne!(body["transcript_row_id"], successor.id);
    }

    #[tokio::test]
    async fn product_route_returns_root_id_when_root_slug_looks_like_another_id() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation(
                "root-id",
                "00000000-0000-0000-0000-000000000001",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();
        let colliding = state
            .db
            .create_conversation(
                "00000000-0000-0000-0000-000000000001",
                "other",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();

        let product = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}/route",
                        root.product_conversation_id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let product: serde_json::Value =
            serde_json::from_slice(&to_bytes(product.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(product["transcript_row_id"], root.id);

        let direct = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/api/conversations/{}/route", colliding.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let direct: serde_json::Value =
            serde_json::from_slice(&to_bytes(direct.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(direct["id"], colliding.id);
    }

    #[tokio::test]
    async fn product_route_namespace_does_not_shadow_a_conversation_id() {
        let state = make_test_state().await;
        let root = state
            .db
            .create_conversation("root", "root", "/tmp", true, None, None)
            .await
            .unwrap();
        let colliding = state
            .db
            .create_conversation(
                &root.product_conversation_id.to_string(),
                "collision",
                "/tmp",
                true,
                None,
                None,
            )
            .await
            .unwrap();

        let direct = create_router(state.clone())
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/conversations/{}/route",
                        root.product_conversation_id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let direct: serde_json::Value =
            serde_json::from_slice(&to_bytes(direct.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(direct["id"], colliding.id);

        let product = create_router(state)
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/product-conversations/{}/route",
                        root.product_conversation_id
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let product: serde_json::Value =
            serde_json::from_slice(&to_bytes(product.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        assert_eq!(product["transcript_row_id"], root.id);
    }
}

#[cfg(test)]
mod retired_disk_cleanup_tests {
    use super::*;

    fn git(path: &std::path::Path, args: &[&str]) -> String {
        crate::git_ops::run_git(path, args).unwrap()
    }

    fn detached_work_conversation(
        path: &std::path::Path,
    ) -> phoenix_core::domain::db_schema::Conversation {
        use phoenix_core::domain::db_schema::{ConvMode, Conversation, NonEmptyString};
        use phoenix_core::domain::product_conversation::ProductConversationId;
        use phoenix_core::domain::sm_state::ConvState;
        use phoenix_core::work_scope::{RuntimeRole, WorkScopeId};
        let now = phoenix_time::utc_now();
        Conversation {
            id: "detached".to_string(),
            product_conversation_id: ProductConversationId::parse("detached").unwrap(),
            slug: Some("detached".to_string()),
            title: Some("Detached".to_string()),
            cwd: path.to_string_lossy().to_string(),
            parent_conversation_id: None,
            user_initiated: true,
            state: ConvState::Terminal,
            state_updated_at: now,
            created_at: now,
            updated_at: now,
            archived: true,
            model: None,
            effort: None,
            service_tier: phoenix_core::domain::llm_types::ServiceTier::Standard,
            project_id: None,
            conv_mode: ConvMode::Work {
                branch_name: NonEmptyString::new("task-approved").unwrap(),
                worktree_path: NonEmptyString::new(path.to_string_lossy().to_string()).unwrap(),
                base_branch: NonEmptyString::new("main").unwrap(),
                task_id: NonEmptyString::new("17002").unwrap(),
                task_title: NonEmptyString::new("Detached").unwrap(),
            },
            runtime_role: RuntimeRole::User,
            attached_work_scope_id: Some(WorkScopeId::parse("detached-scope").unwrap()),
            desired_base_branch: None,
            message_count: 0,
            transcript_generation: 1,
            seed_parent_id: None,
            seed_label: None,
            continued_in_conv_id: None,

            llm_language: phoenix_core::llm_language::LlmLanguage::default(),
            spawned_from_conversation_id: None,
        }
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn retired_disk_cleanup_endpoint_leaves_worktree_and_registration_intact() {
        use axum::body::{to_bytes, Body};
        use axum::http::{header::AUTHORIZATION, Request};
        use phoenix_core::domain::instance_identity::OwnerPassword;
        use tower::ServiceExt;

        let mut state = super::hard_delete_cascade_tests::make_test_state().await;
        state.password = Some(OwnerPassword::parse("disk-test-password".to_string()).unwrap());
        let owner_bearer = "Bearer disk-test-password";
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-b", "main"]);
        git(repo.path(), &["config", "user.email", "test@example.com"]);
        git(repo.path(), &["config", "user.name", "Test"]);
        std::fs::write(repo.path().join("task.md"), "tracked file").unwrap();
        git(repo.path(), &["add", "task.md"]);
        git(repo.path(), &["commit", "-m", "tracked file"]);
        let target = repo.path().join(".phoenix/worktrees/leftover");
        let path = target.to_str().unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        git(
            repo.path(),
            &["worktree", "add", "-b", "task-approved", path, "main"],
        );
        std::fs::write(target.join("untracked.txt"), "keep this").unwrap();
        let before = git(repo.path(), &["worktree", "list", "--porcelain"]);
        let branch_before = git(repo.path(), &["rev-parse", "refs/heads/task-approved"]);

        let mode = detached_work_conversation(&target).conv_mode;
        let owner = state
            .db
            .create_conversation_with_project(
                "disk-leftover",
                "disk-leftover",
                path,
                true,
                None,
                None,
                None,
                &mode,
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .unwrap();
        state
            .db
            .update_conversation_state(&owner.id, &crate::state_machine::ConvState::Terminal)
            .await
            .unwrap();

        sqlx::query(
            "UPDATE product_conversations SET ordinary_lifecycle = 'history' WHERE id = ?1",
        )
        .bind(owner.product_conversation_id.as_str())
        .execute(state.db.pool())
        .await
        .unwrap();

        let router = create_router(state);
        let inventory = router
            .clone()
            .oneshot(
                Request::get("/api/deployment/disk")
                    .header(AUTHORIZATION, owner_bearer)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(inventory.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(inventory.into_body(), usize::MAX).await.unwrap())
                .unwrap();
        let rows = body["managed_worktrees"].as_array().unwrap();
        let row = rows.iter().find(|row| row["path"] == path).unwrap();
        assert_eq!(row["size"]["kind"], "measured");
        assert_eq!(row["branch_name"], "task-approved");
        assert_eq!(row["disposition"]["kind"], "leftover");
        assert_eq!(row["disposition"]["source_conversation_id"], owner.id);
        assert!(row["disposition"].get("cleanup_allowed").is_none());

        let response = router
            .oneshot(
                Request::post("/api/deployment/disk/managed-worktrees/cleanup")
                    .header(AUTHORIZATION, owner_bearer)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::json!({ "path": path }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert!(response.status().is_client_error());
        assert_eq!(
            git(repo.path(), &["worktree", "list", "--porcelain"]),
            before
        );
        assert_eq!(
            git(repo.path(), &["rev-parse", "refs/heads/task-approved"]),
            branch_before
        );
        assert_eq!(
            std::fs::read_to_string(target.join("untracked.txt")).unwrap(),
            "keep this"
        );
    }
}

#[cfg(all(test, unix))]
mod mcp_first_sign_in_browser;
#[allow(dead_code, reason = "private router is not registered by default")]
mod private_project_member;

#[cfg(test)]
mod project_blueprint_browser_fixture;
