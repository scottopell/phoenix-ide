//! HTTP API for Phoenix IDE
//!
//! REQ-API-001 through REQ-API-010

#[cfg(test)]
mod alloc_guard;
mod assets;
pub mod auth;
mod browser_view;
mod chains;
pub mod codex_login;
mod coordinator_questions;
pub(crate) mod deployment;
pub(crate) mod deployment_observations;
mod discovery;
mod event_presentation;
pub(crate) mod federation;
mod git_handlers;
pub(crate) mod global_read;
mod goal_commands;
pub(crate) use goal_commands::GoalCommandService;
pub(crate) mod handlers;
mod installation_ownership;
mod lifecycle_handlers;
mod local_reveal;
pub(crate) mod pr_monitoring;
mod process_sample;
pub(crate) mod product_conversations;
mod release_updates;
mod reminders;
pub(crate) mod resource_monitor;
mod share_svg_artifacts;
mod spa_routes;
mod sse;
mod svg_artifacts;
mod terminal_ws;
mod types;
pub(crate) mod usage;
mod view_journey;
pub(crate) mod wire;
pub(crate) mod work_scope_load;

pub use deployment::{
    absolutize, DeploymentConfig, DiskCategory, DiskLocation, LaunchInstanceId, LogInfo,
    MeasureMode, TlsInfo,
};
pub(crate) use git_handlers::record_pr_auto_fix_context_baseline;
pub use handlers::create_router;
pub(crate) use handlers::validate_continuation_attachments;
#[allow(unused_imports)] // Public API re-exports
pub use types::*;

use crate::chain_qa::ChainQa;
use crate::db::{Database, MessageRetriever};
use crate::discovery::DiscoveryRegistry;
use crate::platform::PlatformCapability;
use crate::runtime::RuntimeManager;
use crate::terminal::ActiveTerminals;
use crate::tools::mcp::McpClientManager;
use phoenix_core::domain::instance_identity::OwnerPassword;
use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use phoenix_core::startup_phases::StartupTimeline;
use phoenix_llm::ModelRegistry;
use std::sync::Arc;

/// Application state shared across handlers
#[derive(Clone)]
pub struct AppState {
    pub runtime: Arc<RuntimeManager>,
    pub llm_registry: Arc<ModelRegistry>,
    pub db: Database,
    #[allow(dead_code)] // Exposed for future API handlers (e.g., /status endpoint)
    pub platform: PlatformCapability,
    pub mcp_manager: Arc<McpClientManager>,
    pub(crate) slack_gateway_access: Arc<tokio::sync::Mutex<crate::slack_gateway::BudgetWindow>>,
    pub credential_helper: Option<Arc<phoenix_llm::CredentialHelper>>,
    /// When set, all non-exempt API endpoints require this password (REQ-AUTH-001).
    pub password: Option<OwnerPassword>,
    /// Server-side store of valid browser session tokens. Login mints a random
    /// token into this set; the password itself never travels in a cookie.
    pub sessions: auth::SessionStore,
    /// Per-client login attempt throttle (brute-force lockout) for
    /// `POST /api/auth/login`.
    pub login_throttle: auth::LoginThrottle,
    /// Active PTY terminal sessions keyed by conversation ID (REQ-TERM-003).
    pub terminals: ActiveTerminals,
    /// Chain Q&A backend (REQ-CHN-001/004/005). Owns the
    /// [`crate::chain_runtime::ChainRuntimeRegistry`] that the chains API
    /// handlers subscribe to and publish onto.
    pub chain_qa: ChainQa,
    /// Conversation-retrieval backend (`specs/conversation-retrieval/`): the
    /// scope-filtered message-search seam (REQ-RET-005) the chain Q&A agent
    /// and a future application-wide Q&A drive. Reconciled against `messages`
    /// once at startup.
    #[allow(dead_code)] // Consumed by the chain Q&A agent loop (REQ-CHN-009, Phase 2)
    pub message_retriever: Arc<dyn MessageRetriever>,
    pub federation_tls_trust: phoenix_core::domain::instance_identity::PeerTlsTrust,
    pub(crate) remote_message_admission: Arc<federation::RemoteMessageAdmissionGates>,
    /// In-flight Codex/ChatGPT login flows. See [`codex_login`].
    pub codex_login: Arc<codex_login::CodexLoginManager>,
    /// Static deployment facts (binding, TLS, on-disk layout) resolved once at
    /// startup. Served read-only by `GET /api/deployment`. See [`deployment`].
    pub deployment: Arc<DeploymentConfig>,
    /// Filesystem-environment paths (`$HOME` / `$CODEX_HOME` / `temp_dir` and
    /// the Phoenix layout under them) resolved once at startup. The single
    /// authority handlers read on-disk locations from. See
    /// [`PhoenixRuntimeEnvironment`].
    pub runtime_env: Arc<PhoenixRuntimeEnvironment>,
    /// Scoped capability token authorizing `POST /api/suggest`. Minted at
    /// startup and injected into every PTY's env as `PHOENIX_SUGGEST_TOKEN` so
    /// the in-terminal `phx` can call the endpoint without the master password.
    /// Not the password: possessing it grants only command suggestions.
    pub suggest_token: String,
    /// In-memory snapshot of loopback services that explicitly advertise an API catalog.
    pub discovery: Arc<DiscoveryRegistry>,
    /// Demand-driven shared process observation generation.
    pub resource_monitor: Arc<resource_monitor::ResourceMonitor>,
}

async fn reconcile_startup_continuations(
    runtime: &Arc<RuntimeManager>,
) -> Result<(), Box<dyn std::error::Error>> {
    let reconciled = runtime
        .reconcile_legacy_half_committed_continuations()
        .await
        .map_err(std::io::Error::other)?;
    if reconciled > 0 {
        tracing::info!(reconciled, "reconciled legacy half-committed continuations");
    }
    let resumed = runtime
        .resume_pending_continuations()
        .await
        .map_err(std::io::Error::other)?;
    if resumed > 0 {
        tracing::info!(resumed, "resumed persisted continuation operations");
    }
    Ok(())
}

async fn observe_running_close_runs(
    db: &Database,
    mut after_commit: impl FnMut(),
) -> Result<usize, Box<dyn std::error::Error>> {
    let running = db.list_running_close_runs().await?;
    let mut classified = 0;
    for run in running {
        db.classify_interrupted_close_run(&run).await?;
        classified += 1;
        after_commit();
    }
    Ok(classified)
}

#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod close_startup_tests {
    use super::*;
    use phoenix_core::domain::close::TranscriptConversationId;
    use std::cell::Cell;

    #[tokio::test]
    async fn startup_observation_classifies_once_and_does_not_start_cleanup() {
        let db = Database::open_in_memory().await.unwrap();
        let conversation = db
            .create_conversation("startup-close", "startup-close", "/tmp", true, None, None)
            .await
            .unwrap();
        let product_id = conversation.product_conversation_id;
        let transcript_id = TranscriptConversationId::parse("startup-close").unwrap();
        db.begin_close_foundation(&product_id, &transcript_id, "startup-close-attempt")
            .await
            .unwrap();

        let commits = Cell::new(0);
        assert_eq!(
            observe_running_close_runs(&db, || commits.set(commits.get() + 1))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            observe_running_close_runs(&db, || commits.set(commits.get() + 1))
                .await
                .unwrap(),
            0
        );
        assert_eq!(commits.get(), 1);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM close_cleanup_failures")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM coordinator_watch_events")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM close_retirement_resources")
                .fetch_one(db.pool())
                .await
                .unwrap(),
            0
        );
    }
}

impl AppState {
    /// Create new application state and start the sub-agent handler
    // Each argument is a distinct startup-resolved dependency (db, registry,
    // platform, mcp, credentials, password, deployment facts, runtime env);
    // bundling them into a struct would only move the same fields behind one
    // more name.
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        db: Database,
        llm_registry: Arc<ModelRegistry>,
        platform: PlatformCapability,
        mcp_manager: Arc<McpClientManager>,
        credential_helper: Option<Arc<phoenix_llm::CredentialHelper>>,
        password: Option<OwnerPassword>,
        deployment: Arc<DeploymentConfig>,
        runtime_env: Arc<PhoenixRuntimeEnvironment>,
        suggest_token: String,
        federation_tls_trust: phoenix_core::domain::instance_identity::PeerTlsTrust,
        startup: &mut StartupTimeline,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // Keep startup's state machine off every caller's future, not just the server entry point.
        Box::pin(Self::new_boxed_body(
            db,
            llm_registry,
            platform,
            mcp_manager,
            credential_helper,
            password,
            deployment,
            runtime_env,
            suggest_token,
            federation_tls_trust,
            startup,
        ))
        .await
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn new_boxed_body(
        db: Database,
        llm_registry: Arc<ModelRegistry>,
        platform: PlatformCapability,
        mcp_manager: Arc<McpClientManager>,
        credential_helper: Option<Arc<phoenix_llm::CredentialHelper>>,
        password: Option<OwnerPassword>,
        deployment: Arc<DeploymentConfig>,
        runtime_env: Arc<PhoenixRuntimeEnvironment>,
        suggest_token: String,
        federation_tls_trust: phoenix_core::domain::instance_identity::PeerTlsTrust,
        startup: &mut StartupTimeline,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        // Conversation-retrieval index: bring it in line with `messages` once
        // at startup (REQ-RET-003) off the request path.
        startup.enter("build_runtime");
        let retriever = Arc::new(db.fts_retriever());
        let message_retriever: Arc<dyn MessageRetriever> = retriever.clone();
        let runtime = Arc::new(RuntimeManager::new_with_message_retriever_and_runtime_env(
            db.clone(),
            llm_registry.clone(),
            message_retriever.clone(),
            platform.clone(),
            mcp_manager.clone(),
            credential_helper.clone(),
            &runtime_env,
        ));
        startup.enter("restore_close_fences");
        runtime
            .restore_close_admission_fences()
            .await
            .map_err(std::io::Error::other)?;
        startup.enter("classify_interrupted_close_runs");
        let classified = observe_running_close_runs(&db, || {
            runtime.kick_direct_turn_worker();
        })
        .await?;
        startup.count("close_runs", classified);
        startup.enter("reconcile_continuations");
        // Close inspection and exact retirement must fence resources before any
        // resource-producing bridge or worker begins admitting new instances.
        reconcile_startup_continuations(&runtime).await?;
        runtime.require_startup_local_authority()?;
        startup.enter("start_runtime_bridges");
        runtime.start_sub_agent_handler().await;
        runtime.start_browser_lifecycle_bridge().await;
        runtime.start_work_scope_bridge().await;
        startup.enter("load_startup_obligations");
        runtime
            .set_startup_obligated_conversations(db.terminal_obligated_conversation_ids().await?)
            .await;
        startup.enter("start_direct_turn_worker");
        runtime.start_direct_turn_worker().await?;
        runtime.require_startup_local_authority()?;
        tokio::spawn(crate::runtime::pr_status_poll::run(runtime.clone()));
        startup.enter("start_creation_worker");
        runtime.start_creation_worker().await?;
        runtime.require_startup_local_authority()?;
        startup.enter("settle_persisted_llm_requests");
        runtime
            .settle_persisted_llm_requests()
            .await
            .map_err(std::io::Error::other)?;
        runtime.require_startup_local_authority()?;
        startup.enter("start_coordinator_scanner_and_index_reconcile");
        runtime.start_coordinator_scanner();
        handlers::start_attachment_cleanup_task(db.clone(), Arc::clone(&runtime));
        let terminals = runtime.terminals.clone();
        {
            let retriever = retriever.clone();
            let runtime = Arc::clone(&runtime);
            let reconcile = retriever
                .reconcile_with_admission(move || {
                    runtime.acquire_local_authority_pass().map_err(|()| {
                        phoenix_db::retrieval::RetrievalError::Db(sqlx::Error::Protocol(
                            "fatal local authority closed during retrieval reconciliation"
                                .to_string(),
                        ))
                    })
                })
                .map_err(std::io::Error::other)?;
            tokio::spawn(async move {
                let result = phoenix_db::operation("retrieval_reconcile", reconcile).await;
                match result {
                    Ok(stats) => tracing::info!(
                        indexed = stats.indexed,
                        reindexed = stats.reindexed,
                        pruned = stats.pruned,
                        "conversation retrieval index reconciled"
                    ),
                    Err(e) => tracing::warn!(
                        error = %e,
                        "conversation retrieval index reconcile failed; search unavailable until next startup"
                    ),
                }
            });
        }
        // Chain Q&A shares the same `Database`, `ModelRegistry`, and retrieval
        // seam. Its internal `ChainRuntimeRegistry` is owned by this `ChainQa`
        // value — chain SSE handlers reach into it via
        // `state.chain_qa.runtime_registry()` so subscribers and publishers go
        // through one registry.
        startup.enter("build_app_state");
        let chain_qa = ChainQa::new(db.clone(), llm_registry.clone(), message_retriever.clone());
        let codex_login = codex_login::CodexLoginManager::new();
        // Bind sessions to the configured password so rotating it invalidates
        // them. Empty when auth is disabled (password None) — never consulted,
        // since the auth middleware short-circuits in that mode.
        let session_password_fingerprint = password
            .as_ref()
            .map(OwnerPassword::expose)
            .map(auth::password_fingerprint)
            .unwrap_or_default();
        let sessions = auth::SessionStore::new(db.clone(), session_password_fingerprint);
        let discovery = crate::discovery::start(crate::discovery::DiscoveryConfig::from_env());
        let resource_monitor = runtime.work_scope_load().memory_monitor();
        Ok(Self {
            slack_gateway_access: crate::slack_gateway::access_gate(),
            runtime,
            llm_registry,
            db,
            platform,
            mcp_manager,
            credential_helper,
            password,
            sessions,
            login_throttle: auth::LoginThrottle::new(),
            terminals,
            chain_qa,
            message_retriever,
            federation_tls_trust,
            remote_message_admission: Arc::default(),
            codex_login,
            deployment,
            runtime_env,
            suggest_token,
            discovery,
            resource_monitor,
        })
    }
}

#[cfg(test)]
mod federation_two_instance;
