//! Rung 8: Live ConversationRuntime actor survival under real SQLite write-lock
//! (`SQLITE_BUSY`) and Patina `--faults disk` I/O failures.
//!
//! Universal liveness invariant asserted across every scenario:
//!   After a transient DB write failure clears, the actor MUST either
//!   (a) settle cleanly to `Idle` / `Error` / terminal and remain responsive, OR
//!   (b) latch `FatalLocalAuthorityFence` and exit with `FatalLocalAuthorityLoss`
//!       so the supervisor can recover from committed SQLite truth.
//!   It must NEVER swallow a persistence error after consuming a one-shot wakeup
//!   (LLM response, retry timer, deadline backstop, credential settlement) and
//!   remain alive wedged in a waiting state.

use crate::db::{Database, ErrorKind};
use crate::runtime::executor::{ConversationRuntime, RuntimeExitDisposition};
use crate::runtime::testing::{MockLlmClient, MockToolExecutor};
use crate::runtime::traits::{DatabaseStorage, LlmClient, ToolExecutor};
use crate::runtime::{FatalLocalAuthorityFence, SseBroadcaster};
use crate::state_machine::event::{CancelCause, Event};
use crate::tools::{ToolContext, ToolOutput};
use phoenix_core::domain::llm_types::{
    ContentBlock, LlmRequest, LlmResponse, ToolDefinition, Usage, UsageObservation,
};
use phoenix_core::domain::sm_state::{
    ConvContext, ConvState, PendingSubAgent, RecoveryKind, RecoveryResumeTarget,
    ServerOverloadPhase, ServerOverloadRetry, ServerOverloadTarget, SubAgentMode,
};
use phoenix_llm::{LlmError, ModelRegistry, ProviderStreamTelemetry};
use phoenix_tools::BrowserSessionManager;
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch, Notify};

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

fn db_path(default_name: &str) -> String {
    std::env::var("PHOENIX_BUSY_DB").unwrap_or_else(|_| format!("/work/{default_name}"))
}

struct GatedLlm {
    calls: AtomicUsize,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    kind: LlmScenarioKind,
}

#[derive(Clone, Copy)]
enum LlmScenarioKind {
    ToolCall,
    TextEndTurn,
    StubbornToolCall,
}

#[async_trait::async_trait]
impl LlmClient for GatedLlm {
    async fn complete(&self, _request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        if idx == 0 {
            self.release.notified().await;
        }
        match self.kind {
            LlmScenarioKind::ToolCall if idx == 0 => Ok(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::tool_use(
                    "busy-tool-1",
                    "think",
                    serde_json::json!({"thoughts": "testing busy model save"}),
                )],
                end_turn: false,
                usage: Usage::default(),
                usage_observation: UsageObservation::default(),
                stream_telemetry: ProviderStreamTelemetry::non_streaming(),
            }),
            LlmScenarioKind::StubbornToolCall if idx == 0 => Ok(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::tool_use(
                    "stubborn-1",
                    "stubborn",
                    serde_json::json!({}),
                )],
                end_turn: false,
                usage: Usage::default(),
                usage_observation: UsageObservation::default(),
                stream_telemetry: ProviderStreamTelemetry::non_streaming(),
            }),
            _ => Ok(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::text(format!("reply-{idx}"))],
                end_turn: true,
                usage: Usage::default(),
                usage_observation: UsageObservation::default(),
                stream_telemetry: ProviderStreamTelemetry::non_streaming(),
            }),
        }
    }

    fn model_id(&self) -> &str {
        "claude-sonnet-5-5"
    }

    fn freeze_for_request(self: Arc<Self>) -> Result<Arc<dyn LlmClient>, LlmError> {
        Ok(self)
    }
}

struct StubbornToolExecutor {
    started: Arc<Notify>,
}

#[async_trait::async_trait]
impl ToolExecutor for StubbornToolExecutor {
    async fn execute(
        &self,
        call: crate::runtime::deny_gate::CheckedToolCall,
        _context: ToolContext,
    ) -> Option<ToolOutput> {
        let (name, _input) = call.into_parts();
        self.started.notify_one();
        if name == "stubborn" {
            // Deliberately ignore context.cancel so the 3s CancellingTool backstop fires.
            phoenix_time::timer::sleep(Duration::from_secs(600)).await;
            return Some(ToolOutput::success("late stubborn finish"));
        }
        Some(ToolOutput::success("fast tool ok"))
    }

    async fn definitions(&self) -> Vec<ToolDefinition> {
        vec![
            ToolDefinition {
                name: "think".into(),
                description: "fast tool".into(),
                input_schema: serde_json::json!({"type": "object"}),
                defer_loading: false,
            },
            ToolDefinition {
                name: "stubborn".into(),
                description: "ignores cancellation token".into(),
                input_schema: serde_json::json!({"type": "object"}),
                defer_loading: false,
            },
        ]
    }
}

async fn open_fresh_db(path: &str) -> Database {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{path}-wal"));
    let _ = std::fs::remove_file(format!("{path}-shm"));
    let db = Database::open(path).await.expect("open db");
    crate::db::run_pending_migrations(db.pool())
        .await
        .expect("migrate");
    db
}

/// Hold a real SQLite write lock (`BEGIN IMMEDIATE`) on a separate connection for
/// `hold_duration` (virtual time under Patina -> runs in ~10ms wall time while
/// reliably exhausting SQLite's 5s `busy_timeout`). Returns both the join handle
/// and a retained oneshot receiver signalled once the lock is held.
async fn spawn_sqlite_write_stall(
    path: String,
    hold_duration: Duration,
) -> (tokio::task::JoinHandle<()>, oneshot::Receiver<()>) {
    let (lock_tx, lock_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        use sqlx::Connection as _;
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .busy_timeout(Duration::from_secs(30));
        let mut conn = sqlx::SqliteConnection::connect_with(&opts)
            .await
            .expect("lock holder connect");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut conn)
            .await
            .expect("BEGIN IMMEDIATE");
        let _ = lock_tx.send(());
        phoenix_time::timer::sleep(hold_duration).await;
        sqlx::query("ROLLBACK")
            .execute(&mut conn)
            .await
            .expect("ROLLBACK");
        let _ = conn.close().await;
    });
    (handle, lock_rx)
}

enum LivenessVerdict {
    FatalAuthorityExit,
    Settled(ConvState),
}

async fn assert_liveness_or_fatal_exit(
    label: &str,
    actor: tokio::task::JoinHandle<RuntimeExitDisposition>,
    event_tx: &mpsc::Sender<Event>,
    state_rx: &mut watch::Receiver<ConvState>,
    fence: &Arc<FatalLocalAuthorityFence>,
    wait_window: Duration,
) -> LivenessVerdict {
    enum WaitResult {
        Exited,
        Settled,
    }
    let outcome = phoenix_time::timer::timeout(wait_window, async {
        loop {
            if actor.is_finished() {
                return WaitResult::Exited;
            }
            if matches!(
                *state_rx.borrow(),
                ConvState::Idle
                    | ConvState::Error { .. }
                    | ConvState::Failed { .. }
                    | ConvState::Completed { .. }
            ) {
                return WaitResult::Settled;
            }
            tokio::select! {
                res = state_rx.changed() => {
                    if res.is_err() {
                        return WaitResult::Exited;
                    }
                }
                () = phoenix_time::timer::sleep(Duration::from_millis(25)) => {}
            }
        }
    })
    .await;

    match outcome {
        Ok(WaitResult::Exited) => {
            let disp = actor.await.expect("actor panicked");
            let final_state = state_rx.borrow().clone();
            let boundary = *fence.tx.borrow();
            match disp {
                RuntimeExitDisposition::FatalLocalAuthorityLoss => {
                    assert!(
                        fence.fatal_authority_loss_is_latched(),
                        "scenario {label}: FatalLocalAuthorityLoss exit without latched fence"
                    );
                    emit(&format!(
                        "LIVENESS_OK scenario={label} disposition={disp:?} fence_latched=true boundary={boundary:?}"
                    ));
                    LivenessVerdict::FatalAuthorityExit
                }
                RuntimeExitDisposition::Terminal
                    if matches!(
                        final_state,
                        ConvState::Failed { .. } | ConvState::Completed { .. }
                    ) =>
                {
                    emit(&format!(
                        "LIVENESS_OK scenario={label} settled_state={} disposition={disp:?}",
                        final_state.variant_name()
                    ));
                    LivenessVerdict::Settled(final_state)
                }
                other => panic!(
                    "scenario {label}: actor exited unexpectedly with {other:?} in state={}",
                    final_state.variant_name()
                ),
            }
        }
        Ok(WaitResult::Settled) => {
            let settled_state = state_rx.borrow().clone();
            let _ = event_tx.send(Event::Shutdown).await;
            let disp = phoenix_time::timer::timeout(Duration::from_secs(10), actor)
                .await
                .expect("actor hung during shutdown")
                .expect("actor panicked");
            assert!(
                matches!(
                    disp,
                    RuntimeExitDisposition::CoordinatedShutdown | RuntimeExitDisposition::Terminal
                ),
                "scenario {label}: unexpected post-settlement exit disposition {disp:?}"
            );
            emit(&format!(
                "LIVENESS_OK scenario={label} settled_state={} disposition={disp:?}",
                settled_state.variant_name()
            ));
            LivenessVerdict::Settled(settled_state)
        }
        Err(_) => {
            let stuck_state = state_rx.borrow().clone();
            let fence_latched = fence.fatal_authority_loss_is_latched();
            let _ = event_tx.send(Event::Shutdown).await;
            let _ = phoenix_time::timer::timeout(Duration::from_secs(2), actor).await;
            panic!(
                "ZOMBIE ACTOR BUG in scenario={label}: stayed alive wedged in state={} (fence_latched={fence_latched}) for {:?} after SQLITE_BUSY cleared!",
                stuck_state.variant_name(),
                wait_window
            );
        }
    }
}

/// Scenario 1 (PR #1640 reproduction): LLM returns a tool call while SQLite returns SQLITE_BUSY.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_llm_tool_call_liveness() {
    let path = db_path("busy_llm_tool.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-llm-tool";
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let llm = Arc::new(GatedLlm {
        calls: AtomicUsize::new(0),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        kind: LlmScenarioKind::ToolCall,
    });
    let tools = Arc::new(StubbornToolExecutor {
        started: Arc::new(Notify::new()),
    });
    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(ConvState::Idle);

    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        ConvState::Idle,
        DatabaseStorage::new(db.clone()),
        llm,
        tools,
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());

    event_tx
        .send(Event::UserMessage {
            text: "trigger tool call".into(),
            llm_text: None,
            images: vec![],
            files: vec![],
            message_id: "u1".into(),
            user_agent: None,
            skill_invocation: None,
        })
        .await
        .unwrap();

    // Wait until LLM call is in-flight, then lock SQLite for 6.5s (> 5s busy_timeout)
    entered.notified().await;
    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(6500)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");
    // Release LLM tool-call response right into the SQLITE_BUSY window
    release.notify_one();
    locker.await.unwrap();

    // Now the lock is released: actor MUST NOT stay wedged in LlmRequesting!
    assert_liveness_or_fatal_exit(
        "busy_llm_tool_call",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(10),
    )
    .await;
    db.pool().close().await;
}

/// Scenario 2: CancellingTool 3-second forced-teardown backstop hits SQLITE_BUSY!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_cancelling_tool_backstop_liveness() {
    let path = db_path("busy_cancel_backstop.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-cancel-backstop";
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();

    let llm_entered = Arc::new(Notify::new());
    let llm_release = Arc::new(Notify::new());
    let llm = Arc::new(GatedLlm {
        calls: AtomicUsize::new(0),
        entered: Arc::clone(&llm_entered),
        release: Arc::clone(&llm_release),
        kind: LlmScenarioKind::StubbornToolCall,
    });
    let tool_started = Arc::new(Notify::new());
    let tools = Arc::new(StubbornToolExecutor {
        started: Arc::clone(&tool_started),
    });
    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(ConvState::Idle);

    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        ConvState::Idle,
        DatabaseStorage::new(db.clone()),
        llm,
        tools,
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());

    event_tx
        .send(Event::UserMessage {
            text: "run stubborn tool".into(),
            llm_text: None,
            images: vec![],
            files: vec![],
            message_id: "u1".into(),
            user_agent: None,
            skill_invocation: None,
        })
        .await
        .unwrap();

    llm_entered.notified().await;
    llm_release.notify_one();
    tool_started.notified().await;

    // Press Stop -> actor transitions to CancellingTool (3s deadline)
    event_tx
        .send(Event::UserCancel {
            reason: None,
            cause: CancelCause::UserRequested,
        })
        .await
        .unwrap();
    state_rx
        .wait_for(|s| matches!(s, ConvState::CancellingTool { .. }))
        .await
        .unwrap();

    // Wait 2.5s (0.5s before the 3s backstop fires), then hold SQLite write lock for 7.5s
    // so the 3s backstop (`ToolCancellationRetired`) hits SQLITE_BUSY!
    phoenix_time::timer::sleep(Duration::from_millis(2500)).await;
    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(7500)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");
    locker.await.unwrap();

    // Lock is released: actor MUST NOT stay wedged in CancellingTool with deadline=None!
    assert_liveness_or_fatal_exit(
        "busy_cancelling_tool_backstop",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(15),
    )
    .await;
    db.pool().close().await;
}

/// Scenario 3: ServerOverloadRetrying RetryTimeout fires while SQLite returns SQLITE_BUSY!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_retry_timeout_liveness() {
    let path = db_path("busy_retry_timeout.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-retry-timeout";
    let now = phoenix_time::utc_now();
    let initial = ConvState::ServerOverloadRetrying {
        retry: ServerOverloadRetry {
            target: ServerOverloadTarget::Ordinary,
            phase: ServerOverloadPhase::Waiting {
                retry_at: now + chrono::Duration::seconds(2),
            },
            attempt: 2,
            started_at: now - chrono::Duration::seconds(5),
            deadline_at: now + chrono::Duration::seconds(295),
            logical_request_id: "retry-req-1".into(),
            model_id: "claude-sonnet-5-5".into(),
        },
    };
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();
    db.update_conversation_state(conv_id, &initial)
        .await
        .unwrap();

    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(initial.clone());

    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        initial,
        DatabaseStorage::new(db.clone()),
        Arc::new(MockLlmClient::new("claude-sonnet-5-5")),
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    // Hold SQLite write lock across the 2s RetryTimeout fire (9s > 2s + 5s busy_timeout)
    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(9000)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");

    let actor = tokio::spawn(runtime.run());
    locker.await.unwrap();

    assert_liveness_or_fatal_exit(
        "busy_retry_timeout",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(15),
    )
    .await;
    db.pool().close().await;
}

/// Scenario 4: AwaitingRecovery (OverloadRetryDeadlineExpired) hits SQLITE_BUSY!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_awaiting_recovery_overload_deadline_liveness() {
    let path = db_path("busy_recovery_deadline.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-recovery-deadline";
    let now = phoenix_time::utc_now();
    let initial = ConvState::AwaitingRecovery {
        message: "waiting for credential helper during overload retry".into(),
        error_kind: ErrorKind::Auth,
        recovery_kind: RecoveryKind::Credential,
        resume: RecoveryResumeTarget::ServerOverloadRetry {
            retry: ServerOverloadRetry {
                target: ServerOverloadTarget::Ordinary,
                phase: ServerOverloadPhase::Waiting {
                    retry_at: now + chrono::Duration::seconds(2),
                },
                attempt: 1,
                started_at: now - chrono::Duration::seconds(298),
                deadline_at: now + chrono::Duration::seconds(2),
                logical_request_id: "overload-req-1".into(),
                model_id: "claude-sonnet-5-5".into(),
            },
        },
    };
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();
    db.update_conversation_state(conv_id, &initial)
        .await
        .unwrap();

    // Attach a RUNNING credential helper so startup stays in AwaitingRecovery until
    // the 2-second overload retry deadline expires (`OverloadRetryDeadlineExpired`)
    // right inside the SQLITE_BUSY window!
    let helper = phoenix_llm::CredentialHelper::new(
        "sleep 1200; exit 1".to_string(),
        Duration::from_secs(3600),
    );
    use phoenix_llm::CredentialSource as _;
    let _ = helper.get().await;
    assert!(helper.is_recovering().await, "helper must be Running");

    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(initial.clone());
    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        initial,
        DatabaseStorage::new(db.clone()),
        Arc::new(MockLlmClient::new("claude-sonnet-5-5")),
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_credential_helper(Some(Arc::clone(&helper)))
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    // Hold SQLite write lock across the ~2s overload retry deadline expiry!
    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(9000)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");

    let actor = tokio::spawn(runtime.run());
    locker.await.unwrap();

    assert_liveness_or_fatal_exit(
        "busy_awaiting_recovery_overload_deadline",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(15),
    )
    .await;
    db.pool().close().await;
}

/// Scenario 5: AwaitingSubAgents 20-minute timeout (virtual time ~10ms!) hits SQLITE_BUSY!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_sub_agent_timeout_liveness() {
    let path = db_path("busy_subagent_timeout.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-subagent-timeout";
    let initial = ConvState::AwaitingSubAgents {
        pending: vec![PendingSubAgent {
            agent_id: "child-1".into(),
            child_id: None,
            task: "long task".into(),
            mode: SubAgentMode::Explore,
        }],
        completed_results: vec![],
        spawn_tool_id: Some("spawn-1".into()),
    };
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();
    db.update_conversation_state(conv_id, &initial)
        .await
        .unwrap();

    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(initial.clone());
    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        initial,
        DatabaseStorage::new(db.clone()),
        Arc::new(MockLlmClient::new("claude-sonnet-5-5")),
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());

    // Sleep 19m58s (virtual time -> instant under Patina!), then hold SQLite lock across 20m timeout
    phoenix_time::timer::sleep(Duration::from_secs(20 * 60 - 2)).await;
    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(9000)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");
    locker.await.unwrap();

    assert_liveness_or_fatal_exit(
        "busy_sub_agent_timeout",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(30),
    )
    .await;
    db.pool().close().await;
}

/// Scenario 6: AwaitingRecovery credential-helper settlement hits SQLITE_BUSY!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_credential_settlement_liveness() {
    let path = db_path("busy_cred_settlement.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-cred-settlement";
    let initial = ConvState::AwaitingRecovery {
        message: "waiting for credential helper".into(),
        error_kind: ErrorKind::Auth,
        recovery_kind: RecoveryKind::Credential,
        resume: RecoveryResumeTarget::ConversationTurn,
    };
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();
    db.update_conversation_state(conv_id, &initial)
        .await
        .unwrap();

    let gate_dir = tempfile::tempdir().unwrap();
    let gate_file = gate_dir.path().join("go");
    let helper = phoenix_llm::CredentialHelper::new(
        format!(
            "while [ ! -e '{}' ]; do sleep 0.05; done; exit 1",
            gate_file.display()
        ),
        Duration::from_secs(3600),
    );
    // Start helper running before spawning actor
    use phoenix_llm::CredentialSource as _;
    let _ = helper.get().await;

    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(initial.clone());
    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        initial,
        DatabaseStorage::new(db.clone()),
        Arc::new(MockLlmClient::new("claude-sonnet-5-5")),
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_credential_helper(Some(Arc::clone(&helper)))
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());
    phoenix_time::timer::sleep(Duration::from_millis(200)).await;

    // Lock SQLite for 9s, then let credential helper settle with exit 1 inside the SQLITE_BUSY window!
    // Wait until helper actually reaches Failed status while the lock is STILL held so the
    // actor's `handle_credential_settlement` DB write deterministically hits SQLITE_BUSY (> 5s).
    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(9000)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");
    std::fs::write(&gate_file, b"go").unwrap();
    locker.await.unwrap();

    assert_liveness_or_fatal_exit(
        "busy_credential_settlement",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(15),
    )
    .await;
    db.pool().close().await;
}

/// Scenario 7: Sub-agent in AwaitingRecovery hits CredentialRecoveryExpired deadline during SQLITE_BUSY!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_subagent_credential_recovery_expired_liveness() {
    let path = db_path("busy_subagent_cred_exp.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-subagent-cred-exp";
    let initial = ConvState::AwaitingRecovery {
        message: "sub-agent waiting for credential helper".into(),
        error_kind: ErrorKind::Auth,
        recovery_kind: RecoveryKind::Credential,
        resume: RecoveryResumeTarget::ConversationTurn,
    };
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        false,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();
    db.update_conversation_state(conv_id, &initial)
        .await
        .unwrap();

    let helper = phoenix_llm::CredentialHelper::new(
        "sleep 1200; exit 1".to_string(),
        Duration::from_secs(3600),
    );
    use phoenix_llm::CredentialSource as _;
    let _ = helper.get().await;
    assert!(helper.is_recovering().await, "helper must be Running");

    let mut ctx = ConvContext::new(
        conv_id,
        std::path::PathBuf::from("/tmp"),
        "claude-sonnet-5-5",
        200_000,
        16_384,
        Some("anthropic".into()),
    );
    ctx.is_sub_agent = true;

    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(initial.clone());
    let runtime = ConversationRuntime::new(
        ctx,
        initial,
        DatabaseStorage::new(db.clone()),
        Arc::new(MockLlmClient::new("claude-sonnet-5-5")),
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_credential_helper(Some(Arc::clone(&helper)))
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());

    // Sub-agent credential recovery bound is 600s (virtual time ~10ms under Patina!);
    // sleep 598s then hold SQLite write lock across the 600s expiry!
    phoenix_time::timer::sleep(Duration::from_secs(598)).await;
    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(9000)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");
    locker.await.unwrap();

    let verdict = assert_liveness_or_fatal_exit(
        "busy_subagent_credential_recovery_expired",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(15),
    )
    .await;
    if let LivenessVerdict::Settled(state) = verdict {
        assert!(
            matches!(
                state,
                ConvState::Failed {
                    error_kind: ErrorKind::TimedOut,
                    ..
                }
            ),
            "sub-agent credential expiry must settle via TimedOut (CredentialRecoveryExpired), got {state:?}"
        );
    }
    db.pool().close().await;
}

/// Scenario 9: Plain-text end-turn LLM response hits SQLITE_BUSY!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_llm_text_end_turn_liveness() {
    let path = db_path("busy_llm_text.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-llm-text";
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let llm = Arc::new(GatedLlm {
        calls: AtomicUsize::new(0),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        kind: LlmScenarioKind::TextEndTurn,
    });
    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(ConvState::Idle);

    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        ConvState::Idle,
        DatabaseStorage::new(db.clone()),
        llm,
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());
    event_tx
        .send(Event::UserMessage {
            text: "plain text turn".into(),
            llm_text: None,
            images: vec![],
            files: vec![],
            message_id: "u1".into(),
            user_agent: None,
            skill_invocation: None,
        })
        .await
        .unwrap();

    entered.notified().await;
    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(6500)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");
    release.notify_one();
    locker.await.unwrap();

    assert_liveness_or_fatal_exit(
        "busy_llm_text_end_turn",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(10),
    )
    .await;
    db.pool().close().await;
}

/// Scenario 10: Parent in AwaitingSubAgents receives SubAgentResult while SQLITE_BUSY is held!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_sub_agent_result_liveness() {
    use phoenix_core::domain::db_schema::MessageContent;
    use phoenix_core::domain::sm_state::SubAgentOutcome;

    let path = db_path("busy_subagent_result.db");
    let db = open_fresh_db(&path).await;
    let conv_id = "busy-subagent-parent";
    let initial = ConvState::AwaitingSubAgents {
        pending: vec![PendingSubAgent {
            agent_id: "child-1".into(),
            child_id: None,
            task: "explore".into(),
            mode: SubAgentMode::Explore,
        }],
        completed_results: vec![],
        spawn_tool_id: Some("spawn-1".into()),
    };
    db.create_conversation(
        conv_id,
        conv_id,
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();
    // Seed the real originating assistant ToolUse + spawn_agents ToolResult messages
    // AND the real admitted+terminal child sub_agent_run row so parent acceptance is 100% realistic.
    db.create_conversation(
        "child-1",
        "child-1",
        "/tmp",
        false,
        Some(conv_id),
        Some("claude-sonnet-5-5"),
    )
    .await
    .unwrap();
    db.admit_sub_agent_batch(&phoenix_db::SubAgentBatchAdmission {
        batch_id: "batch-busy-1".into(),
        parent_conversation_id: conv_id.into(),
        parallel_work_qualified: true,
        runs: vec![phoenix_db::SubAgentRunAdmission {
            child_conversation_id: "child-1".into(),
            execution_authority: phoenix_db::SubAgentExecutionAuthority::ReadOnly,
        }],
    })
    .await
    .unwrap();
    db.update_child_state_and_record_sub_agent_terminal(
        "child-1",
        &ConvState::Completed {
            result: "child finished".into(),
        },
        phoenix_time::utc_now(),
        phoenix_db::SubAgentTerminalCause::SubmitResult,
        phoenix_time::utc_now(),
    )
    .await
    .established()
    .expect("child terminal established")
    .expect("child terminal ok");

    db.add_message_with_seq(
        "m-user-1",
        conv_id,
        1,
        &MessageContent::user("spawn a child"),
        None,
        None,
    )
    .await
    .unwrap();
    db.add_message_with_seq(
        "m-asst-1",
        conv_id,
        2,
        &MessageContent::agent(vec![ContentBlock::tool_use(
            "spawn-1",
            "spawn_agents",
            serde_json::json!({"tasks": [{"task": "explore"}]}),
        )]),
        None,
        None,
    )
    .await
    .unwrap();
    db.add_message_with_seq(
        "m-spawn-1",
        conv_id,
        3,
        &MessageContent::tool("spawn-1", "Spawning 1 sub-agent...", false),
        None,
        None,
    )
    .await
    .unwrap();
    db.update_conversation_state(conv_id, &initial)
        .await
        .unwrap();

    let llm = Arc::new(MockLlmClient::new("claude-sonnet-5-5"));
    llm.queue_response(LlmResponse {
        provider_replay: None,
        content: vec![ContentBlock::text("parent synthesized child result")],
        end_turn: true,
        usage: Usage::default(),
        usage_observation: UsageObservation::default(),
        stream_telemetry: ProviderStreamTelemetry::non_streaming(),
    });

    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (state_tx, mut state_rx) = watch::channel(initial.clone());

    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        initial,
        DatabaseStorage::new(db.clone()),
        llm,
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());
    phoenix_time::timer::sleep(Duration::from_millis(50)).await;

    let (locker, lock_rx) =
        spawn_sqlite_write_stall(path.clone(), Duration::from_millis(6500)).await;
    lock_rx
        .await
        .expect("lock holder exited before acquiring BEGIN IMMEDIATE");

    event_tx
        .send(Event::SubAgentResult {
            agent_id: "child-1".into(),
            outcome: SubAgentOutcome::Success {
                result: "child finished".into(),
            },
        })
        .await
        .unwrap();
    locker.await.unwrap();

    assert_liveness_or_fatal_exit(
        "busy_sub_agent_result",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(15),
    )
    .await;
    db.pool().close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn busy_seed_db() {
    let path = db_path("phoenix.db");
    let db = open_fresh_db(&path).await;
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(db.pool())
        .await
        .expect("checkpoint");
    db.pool().close().await;
    emit("BUSY_SEED_OK");
}

fn is_injected_disk_io_error(err: &impl std::fmt::Display) -> bool {
    let s = err.to_string().to_lowercase();
    // Never swallow schema / seed-setup errors ("no such table", "no such column", etc.)
    if s.contains("no such table")
        || s.contains("no such column")
        || s.contains("syntax error")
        || s.contains("constraint")
    {
        return false;
    }
    s.contains("disk i/o")
        || s.contains("ioerr")
        || s.contains("unable to open")
        || s.contains("cantopen")
        || s.contains("readonly")
        || s.contains("locked")
        || s.contains("busy")
        || s.contains("full")
        || s.contains("malformed")
        || s.contains("corrupt")
        || s.contains("protocol")
}

/// Scenario 8: Full multi-turn actor workload under Patina `--faults disk` (SQLITE_IOERR).
/// Uses a pre-migrated `--disk` seed DB so injected `fs-error`/`fsync-error` hits the
/// LIVE ConversationRuntime actor rather than initial 210-migration bootstrap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn disk_fault_live_actor_liveness() {
    let mode: usize = std::env::args()
        .find_map(|a| a.strip_prefix("--skip=m:").map(|s| s.parse().unwrap()))
        .unwrap_or(0);
    let path = db_path("phoenix.db");
    let db = match Database::open(&path).await {
        Ok(db) => db,
        Err(e) if is_injected_disk_io_error(&e) => {
            emit("DISK_ACTOR_OPEN_ERR_CLEAN");
            return;
        }
        Err(e) => panic!("unexpected non-I/O Database::open error on seed DB: {e}"),
    };
    let conv_id = "disk-fault-actor";
    match db
        .create_conversation(
            conv_id,
            conv_id,
            "/tmp",
            true,
            None,
            Some("claude-sonnet-5-5"),
        )
        .await
    {
        Ok(_) => {}
        Err(e) if is_injected_disk_io_error(&e) => {
            emit("DISK_ACTOR_CREATE_ERR_CLEAN");
            return;
        }
        Err(e) => panic!(
            "unexpected non-I/O create_conversation error (seed DB missing migrations?): {e}"
        ),
    }

    let kind = match mode % 3 {
        0 => LlmScenarioKind::ToolCall,
        1 => LlmScenarioKind::TextEndTurn,
        _ => LlmScenarioKind::StubbornToolCall,
    };
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let llm = Arc::new(GatedLlm {
        calls: AtomicUsize::new(0),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        kind,
    });

    let tool_started = Arc::new(Notify::new());
    let tools = Arc::new(StubbornToolExecutor {
        started: Arc::clone(&tool_started),
    });
    let fence = Arc::new(FatalLocalAuthorityFence::new());
    let (event_tx, event_rx) = mpsc::channel(32);
    let (ack_tx, ack_rx) = mpsc::channel(8);
    let (_conv_sender, ack_sender, cancel_rx) =
        crate::runtime::cancellation_inbox::channel(event_tx.clone(), ack_tx);
    let (state_tx, mut state_rx) = watch::channel(ConvState::Idle);

    let runtime = ConversationRuntime::new(
        ConvContext::new(
            conv_id,
            std::path::PathBuf::from("/tmp"),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        ConvState::Idle,
        DatabaseStorage::new(db.clone()),
        Arc::clone(&llm),
        tools,
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_cancellation_input_receiver(cancel_rx)
    .with_acknowledged_event_receiver(ack_rx)
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());

    // Submit UserMessage via AcknowledgedEventRequest so we observe causal turn admission
    // before ever accepting a subsequent Idle as a completed turn.
    let (admit_tx, admit_rx) = oneshot::channel();
    let (_retire_guard, retire_rx) = oneshot::channel();
    ack_sender
        .send(crate::runtime::AcknowledgedEventRequest {
            event: Event::UserMessage {
                text: "turn under disk faults".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "df-1".into(),
                user_agent: None,
                skill_invocation: None,
            },
            acknowledgement: admit_tx,
            retirement: retire_rx,
        })
        .await
        .expect("send acknowledged UserMessage");

    match phoenix_time::timer::timeout(Duration::from_secs(15), admit_rx).await {
        Ok(Ok(Ok(_))) => {
            // Turn was admitted into LlmRequesting; wait for the LLM request to enter (or actor
            // to exit fatally / settle to Error during prompt load under disk faults) before
            // releasing the gated LLM response.
            let _ = phoenix_time::timer::timeout(Duration::from_secs(10), async {
                tokio::select! {
                    () = entered.notified() => {}
                    _ = state_rx.wait_for(|s| matches!(s, ConvState::Error { .. } | ConvState::Failed { .. })) => {}
                }
            })
            .await;
            release.notify_one();
            if matches!(kind, LlmScenarioKind::StubbornToolCall) {
                let _ = phoenix_time::timer::timeout(Duration::from_secs(5), async {
                    tokio::select! {
                        () = tool_started.notified() => {}
                        _ = state_rx.wait_for(|s| matches!(s, ConvState::Idle | ConvState::Error { .. } | ConvState::Failed { .. })) => {}
                    }
                })
                .await;
                let _ = event_tx
                    .send(Event::UserCancel {
                        reason: None,
                        cause: CancelCause::UserRequested,
                    })
                    .await;
            }
        }
        Ok(Ok(Err(e))) if is_injected_disk_io_error(&e) => {
            // Admission itself failed cleanly under injected disk I/O error; verify actor stays
            // Idle/healthy (not wedged) and shuts down cleanly.
            emit("DISK_ACTOR_ADMIT_IO_ERR_CLEAN");
        }
        Ok(Ok(Err(e))) => {
            panic!("unexpected non-I/O UserMessage admission rejection: {e}");
        }
        Ok(Err(_)) => {
            // Actor exited during admission; verify it exited with FatalLocalAuthorityLoss below.
        }
        Err(_) => {
            panic!("UserMessage admission hung under disk faults");
        }
    }

    assert_liveness_or_fatal_exit(
        "disk_fault_live_actor",
        actor,
        &event_tx,
        &mut state_rx,
        &fence,
        Duration::from_secs(15),
    )
    .await;
    db.pool().close().await;
}
