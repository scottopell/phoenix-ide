use crate::db::Database;
use crate::platform::PlatformCapability;
use crate::runtime::RuntimeManager;
use crate::state_machine::event::Event;
use phoenix_core::domain::db_schema::{InputOrigin, MessageType};
use phoenix_core::domain::llm_types::{ContentBlock, Usage, UsageObservation};
use phoenix_core::domain::sm_state::ConvState;
use phoenix_llm::{
    LlmError, LlmRequest, LlmResponse, LlmService, ModelRegistry, ProviderStreamTelemetry,
};
use phoenix_mcp::McpClientManager;
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

fn boot_num() -> u32 {
    std::env::var("PATINA_BOOT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
}

fn db_path() -> String {
    std::env::var("PHOENIX_RUNTIME_DB").unwrap_or_else(|_| "/work/phoenix.db".to_string())
}

fn validate_llm_request_pairing(
    request: &LlmRequest,
    label: &str,
    validation_errors: &Mutex<Vec<String>>,
) {
    let record = |msg: String| {
        validation_errors.lock().unwrap().push(msg.clone());
        panic!("{msg}");
    };

    // Validate every LLM request has strict bidirectional tool_use <-> tool_result pairing:
    // - No duplicate tool_use_ids across tool results.
    // - Every ToolUse in an assistant message must be matched by a ToolResult in the
    //   immediately following consecutive tool-result messages (`render_messages_with_locator`
    //   renders one user-role message per persisted Tool row).
    // - Every ToolResult must match an outstanding ToolUse from the immediately preceding
    //   assistant message (no orphan ToolResults without a matching ToolUse).
    let mut seen_result_ids = HashSet::new();
    let mut outstanding_uses: HashSet<&str> = HashSet::new();
    for msg in &request.messages {
        let mut msg_uses: Vec<&str> = Vec::new();
        let mut msg_results: Vec<&str> = Vec::new();
        for block in &msg.content {
            match block {
                ContentBlock::ToolUse { id, .. } => msg_uses.push(id.as_str()),
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    if !seen_result_ids.insert(tool_use_id.clone()) {
                        record(format!("{label}: duplicate tool_use_id {tool_use_id}"));
                    }
                    msg_results.push(tool_use_id.as_str());
                }
                _ => {}
            }
        }
        if !msg_results.is_empty() {
            for rid in msg_results {
                if !outstanding_uses.remove(rid) {
                    record(format!(
                        "{label}: orphan ToolResult {rid} with no matching preceding ToolUse"
                    ));
                }
            }
        } else if !outstanding_uses.is_empty() {
            record(format!(
                "{label}: orphan ToolUse {outstanding_uses:?} missing ToolResult before next message"
            ));
        }
        if !msg_uses.is_empty() {
            if !outstanding_uses.is_empty() {
                record(format!(
                    "{label}: previous ToolUse {outstanding_uses:?} unresolved before new ToolUse {msg_uses:?}"
                ));
            }
            for tu in msg_uses {
                outstanding_uses.insert(tu);
            }
        }
    }
    if !outstanding_uses.is_empty() {
        record(format!(
            "{label}: orphan ToolUse {outstanding_uses:?} at end of LLM request"
        ));
    }
}

struct ScriptedCrashLlm {
    boot: u32,
    calls: AtomicUsize,
    on_call_started: Arc<tokio::sync::Notify>,
    recorded: Mutex<Vec<LlmRequest>>,
    validation_errors: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl LlmService for ScriptedCrashLlm {
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        self.recorded.lock().unwrap().push(request.clone());
        self.on_call_started.notify_waiters();

        validate_llm_request_pairing(
            request,
            &format!("boot {} request #{idx}", self.boot),
            &self.validation_errors,
        );

        // Small virtual-time yield so concurrent steering / cancellation can race with in-flight LLM
        if self.boot == 1 && idx == 2 {
            phoenix_time::timer::sleep(Duration::from_millis(25)).await;
        }

        if self.boot == 1 {
            match idx {
                // Turn 1, step 1: invoke fast `think` tool so a real tool round persists
                0 => Ok(LlmResponse {
                    provider_replay: None,
                    content: vec![ContentBlock::tool_use(
                        "call-t1-think",
                        "think",
                        serde_json::json!({"thoughts": "verifying crash durability"}),
                    )],
                    end_turn: false,
                    usage: Usage::default(),
                    usage_observation: UsageObservation::default(),
                    stream_telemetry: ProviderStreamTelemetry::non_streaming(),
                }),
                // Turn 1, step 2: complete Turn 1
                1 => Ok(LlmResponse {
                    provider_replay: None,
                    content: vec![ContentBlock::text("answer-turn-1")],
                    end_turn: true,
                    usage: Usage::default(),
                    usage_observation: UsageObservation::default(),
                    stream_telemetry: ProviderStreamTelemetry::non_streaming(),
                }),
                // Turn 2, step 1: invoke `think` tool (steering drains around this boundary!)
                2 => Ok(LlmResponse {
                    provider_replay: None,
                    content: vec![ContentBlock::tool_use(
                        "call-t2-think",
                        "think",
                        serde_json::json!({"thoughts": "processing turn 2 with steer"}),
                    )],
                    end_turn: false,
                    usage: Usage::default(),
                    usage_observation: UsageObservation::default(),
                    stream_telemetry: ProviderStreamTelemetry::non_streaming(),
                }),
                // Subsequent turns: finish cleanly
                other => Ok(LlmResponse {
                    provider_replay: None,
                    content: vec![ContentBlock::text(format!("answer-step-{other}"))],
                    end_turn: true,
                    usage: Usage::default(),
                    usage_observation: UsageObservation::default(),
                    stream_telemetry: ProviderStreamTelemetry::non_streaming(),
                }),
            }
        } else {
            // Boot 2+: post-recovery turn must finish cleanly with valid history
            Ok(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::text(format!(
                    "recovered-reply-b{}-{idx}",
                    self.boot
                ))],
                end_turn: true,
                usage: Usage::default(),
                usage_observation: UsageObservation::default(),
                stream_telemetry: ProviderStreamTelemetry::non_streaming(),
            })
        }
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model_id(&self) -> &str {
        "claude-sonnet-5-5"
    }
}

async fn run_production_startup_recovery(
    db: &Database,
    llm: Arc<dyn LlmService>,
) -> Arc<RuntimeManager> {
    db.clear_direct_turn_retirements()
        .await
        .expect("clear_direct_turn_retirements");
    db.abandon_all_unactivated_sub_agent_batches(phoenix_time::utc_now())
        .await
        .expect("abandon_all_unactivated_sub_agent_batches");
    db.reset_all_to_idle().await.expect("reset_all_to_idle");

    let llm_registry = Arc::new(ModelRegistry::for_test_with_sonnet(llm));
    let platform = PlatformCapability::None {
        details: "patina-runtime-crash".into(),
    };
    let mcp_manager = Arc::new(McpClientManager::new());
    let runtime = Arc::new(RuntimeManager::new(
        db.clone(),
        llm_registry,
        platform,
        mcp_manager,
        None,
    ));
    let obligated = db
        .terminal_obligated_conversation_ids()
        .await
        .expect("terminal_obligated_conversation_ids");
    runtime.set_startup_obligated_conversations(obligated).await;
    runtime
        .start_direct_turn_worker()
        .await
        .expect("start_direct_turn_worker");
    runtime
        .settle_persisted_llm_requests()
        .await
        .expect("settle_persisted_llm_requests");
    runtime
}

async fn wait_for_idle(runtime: &Arc<RuntimeManager>, db: &Database, conv_id: &str) {
    phoenix_time::timer::timeout(Duration::from_secs(15), async {
        loop {
            let eff = runtime.effective_conversation_state(conv_id).await;
            let state = match eff {
                Some(s) => s,
                None => {
                    db.get_conversation(conv_id)
                        .await
                        .expect("get_conversation")
                        .state
                }
            };
            if matches!(state, ConvState::Idle) {
                return;
            }
            phoenix_time::timer::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("conversation {conv_id} wedged — failed to reach Idle within 15s"));
}

async fn verify_db_and_emit_recovered(
    db: &Database,
    db_file_path: &str,
    conv_id: &str,
    emit_recovered: bool,
) {
    // 1. Fresh-connection SQLite integrity + foreign keys
    {
        use sqlx::Connection as _;
        let opts = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(db_file_path)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));
        let mut fresh = sqlx::SqliteConnection::connect_with(&opts)
            .await
            .expect("fresh integrity connection");
        let integrity: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_all(&mut fresh)
            .await
            .expect("PRAGMA integrity_check");
        assert_eq!(
            integrity,
            vec!["ok".to_string()],
            "SQLite corruption: {integrity:?}"
        );
        let fks = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&mut fresh)
            .await
            .expect("PRAGMA foreign_key_check");
        assert!(fks.is_empty(), "FK violation: {} rows", fks.len());
        let _ = fresh.close().await;
    }

    // 2. If conv_id exists, check monotonic sequence_ids, zero duplicate message_ids,
    // and zero overlap between steering_messages and messages.
    if let Ok(msgs) = db.get_messages(conv_id).await {
        let mut prev_seq = 0i64;
        let mut seen_ids = HashSet::new();
        for m in &msgs {
            assert!(
                m.sequence_id > prev_seq,
                "non-monotonic sequence_id in {conv_id}: prev={prev_seq} curr={}",
                m.sequence_id
            );
            prev_seq = m.sequence_id;
            assert!(
                seen_ids.insert(m.message_id.clone()),
                "duplicate message_id {} in {conv_id}",
                m.message_id
            );
            if emit_recovered {
                emit(&format!("RECOVERED msg:{}", m.message_id));
            }
        }
        let steering: Vec<String> = sqlx::query_scalar(
            "SELECT message_id FROM steering_messages WHERE conversation_id = ?1",
        )
        .bind(conv_id)
        .fetch_all(db.pool())
        .await
        .expect("select steering_messages");
        for sid in steering {
            assert!(
                !seen_ids.contains(&sid),
                "steering message {sid} duplicated in both steering_messages and messages"
            );
            if emit_recovered {
                emit(&format!("RECOVERED msg:{sid}"));
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn runtime_seed_db() {
    let path = db_path();
    let db = Database::open(&path).await.expect("open seed db");
    crate::db::run_pending_migrations(db.pool())
        .await
        .expect("migrate seed db");
    db.create_conversation(
        "conv-crash",
        "conv-crash",
        "/tmp",
        true,
        None,
        Some("claude-sonnet-5-5"),
    )
    .await
    .expect("create seeded conv");
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(db.pool())
        .await
        .expect("checkpoint");
    db.pool().close().await;
    emit("RUNTIME_SEED_OK");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn runtime_crash_recovery() {
    let boot = boot_num();
    let path = db_path();
    let conv_id = "conv-crash";

    let db = Database::open(&path)
        .await
        .unwrap_or_else(|e| panic!("boot {boot}: open DB failed: {e}"));
    crate::db::run_pending_migrations(db.pool())
        .await
        .unwrap_or_else(|e| panic!("boot {boot}: migrations failed: {e}"));

    let on_call = Arc::new(tokio::sync::Notify::new());
    let validation_errors = Arc::new(Mutex::new(Vec::new()));
    let llm = Arc::new(ScriptedCrashLlm {
        boot,
        calls: AtomicUsize::new(0),
        on_call_started: Arc::clone(&on_call),
        recorded: Mutex::new(Vec::new()),
        validation_errors: Arc::clone(&validation_errors),
    });

    if boot >= 2 {
        // Boot 2: run EXACT production startup recovery sequence
        let runtime = run_production_startup_recovery(&db, llm.clone()).await;
        verify_db_and_emit_recovered(&db, &path, conv_id, true).await;

        // Post-recovery liveness check: conversation MUST NOT be wedged, and sending
        // a brand-new message MUST reach the LLM with valid tool_use/tool_result history!
        let post_id = format!("post-recovery-b{boot}");
        // Wait if startup recovery triggered any queued steering drain first
        wait_for_idle(&runtime, &db, conv_id).await;

        runtime
            .send_event(
                conv_id,
                Event::UserMessage {
                    text: "hello after crash recovery".into(),
                    llm_text: None,
                    images: vec![],
                    files: vec![],
                    message_id: post_id.clone(),
                    user_agent: None,
                    skill_invocation: None,
                },
            )
            .await
            .unwrap_or_else(|e| panic!("boot {boot}: post-recovery send_event failed: {e}"));

        // Wait until post-recovery message has a persisted Agent reply AND runtime returns to Idle
        phoenix_time::timer::timeout(Duration::from_secs(15), async {
            loop {
                let msgs = db.get_messages(conv_id).await.expect("get_messages");
                let has_reply = msgs
                    .iter()
                    .position(|m| m.message_id == post_id)
                    .is_some_and(|pos| {
                        msgs[pos + 1..]
                            .iter()
                            .any(|m| m.message_type == MessageType::Agent)
                    });
                let eff = runtime.effective_conversation_state(conv_id).await;
                let state = match eff {
                    Some(s) => s,
                    None => {
                        db.get_conversation(conv_id)
                            .await
                            .expect("get_conversation")
                            .state
                    }
                };
                if has_reply && matches!(state, ConvState::Idle) {
                    return;
                }
                phoenix_time::timer::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("boot {boot}: post-recovery turn wedged — no Agent reply + Idle within 15s")
        });

        verify_db_and_emit_recovered(&db, &path, conv_id, false).await;
        let errs = validation_errors.lock().unwrap();
        assert!(
            errs.is_empty(),
            "boot {boot}: provider history validation failed: {errs:?}"
        );
        drop(errs);
        runtime.begin_process_shutdown();
        runtime.drain_process_shutdown().await;
        db.pool().close().await;
        emit(&format!("RUNTIME_RECOVERY_OK {boot}"));
        return;
    }

    // Boot 1: full multi-turn lifecycle with real tool execution + concurrent durable steering
    let runtime = run_production_startup_recovery(&db, llm.clone()).await;

    // Turn 1: UserMessage -> `think` tool round -> Agent reply
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "turn 1 with tool".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "msg-1".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send msg-1");
    emit("ACK msg:msg-1");
    wait_for_idle(&runtime, &db, conv_id).await;

    // Turn 2: UserMessage + concurrent durable SteerMessage while LLM call #2 is in-flight
    let notify = on_call.notified();
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "turn 2 with steering".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "msg-2".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send msg-2");
    emit("ACK msg:msg-2");

    let _ = phoenix_time::timer::timeout(Duration::from_secs(5), notify).await;
    let steer_res = runtime
        .enqueue_steer_message(
            conv_id,
            Event::SteerMessage {
                origin: InputOrigin::UnknownHistorical,
                text: "durable steering message".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "steer-1".into(),
                user_agent: None,
                skill_invocation: None,
            },
            "fp-steer-1",
        )
        .await;
    if steer_res.is_ok() {
        emit("ACK msg:steer-1");
    }
    // Wait until msg-2 (and steer-1 if accepted) finish settling to Idle
    phoenix_time::timer::timeout(Duration::from_secs(15), async {
        loop {
            let msgs = db.get_messages(conv_id).await.expect("get_messages");
            let has_t2_reply = msgs
                .iter()
                .position(|m| m.message_id == "msg-2")
                .is_some_and(|pos| {
                    msgs[pos + 1..]
                        .iter()
                        .any(|m| m.message_type == MessageType::Agent)
                });
            let steer_done = steer_res.is_err()
                || msgs
                    .iter()
                    .position(|m| m.message_id == "steer-1")
                    .is_some_and(|pos| {
                        msgs[pos + 1..]
                            .iter()
                            .any(|m| m.message_type == MessageType::Agent)
                    });
            let eff = runtime.effective_conversation_state(conv_id).await;
            let state = match eff {
                Some(s) => s,
                None => {
                    db.get_conversation(conv_id)
                        .await
                        .expect("get_conversation")
                        .state
                }
            };
            if has_t2_reply && steer_done && matches!(state, ConvState::Idle) {
                return;
            }
            phoenix_time::timer::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("boot 1 turn 2 + steer wedged");

    // Verify all acked messages present in Boot 1 cleanly
    let msgs = db.get_messages(conv_id).await.expect("get_messages");
    let ids: HashMap<&str, i64> = msgs
        .iter()
        .map(|m| (m.message_id.as_str(), m.sequence_id))
        .collect();
    assert!(ids.contains_key("msg-1"));
    assert!(ids.contains_key("msg-2"));
    let errs = validation_errors.lock().unwrap();
    assert!(
        errs.is_empty(),
        "boot 1: provider history validation failed: {errs:?}"
    );
    drop(errs);
    runtime.begin_process_shutdown();
    runtime.drain_process_shutdown().await;
    db.pool().close().await;
    emit("RUNTIME_BOOT1_DONE");
}

struct SequenceLlm {
    steps: Vec<char>,
    calls: AtomicUsize,
    on_call: Arc<tokio::sync::Notify>,
    validation_errors: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl LlmService for SequenceLlm {
    async fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, LlmError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        self.on_call.notify_waiters();

        validate_llm_request_pairing(
            request,
            &format!("sequence request #{idx}"),
            &self.validation_errors,
        );

        // Decide response based on the latest user message text tag
        let last_user = request
            .messages
            .iter()
            .rev()
            .find_map(|m| {
                m.content.iter().find_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
            })
            .unwrap_or("");
        let already_has_tool_result_after_last_user = request.messages.last().is_some_and(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
        });

        if !already_has_tool_result_after_last_user && last_user.starts_with("TOOL:") {
            phoenix_time::timer::sleep(Duration::from_millis(5)).await;
            return Ok(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::tool_use(
                    format!("seq-tool-{idx}"),
                    "think",
                    serde_json::json!({"thoughts": format!("step {idx}")}),
                )],
                end_turn: false,
                usage: Usage::default(),
                usage_observation: UsageObservation::default(),
                stream_telemetry: ProviderStreamTelemetry::non_streaming(),
            });
        }
        if !already_has_tool_result_after_last_user && last_user.starts_with("MULTI:") {
            phoenix_time::timer::sleep(Duration::from_millis(5)).await;
            return Ok(LlmResponse {
                provider_replay: None,
                content: vec![
                    ContentBlock::tool_use(
                        format!("seq-multi-a-{idx}"),
                        "think",
                        serde_json::json!({"thoughts": "branch a"}),
                    ),
                    ContentBlock::tool_use(
                        format!("seq-multi-b-{idx}"),
                        "think",
                        serde_json::json!({"thoughts": "branch b"}),
                    ),
                ],
                end_turn: false,
                usage: Usage::default(),
                usage_observation: UsageObservation::default(),
                stream_telemetry: ProviderStreamTelemetry::non_streaming(),
            });
        }
        if !already_has_tool_result_after_last_user && last_user.starts_with("SLOW:") {
            phoenix_time::timer::sleep(Duration::from_millis(30)).await;
        }
        let _ = &self.steps;
        Ok(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text(format!("reply-{idx}"))],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: UsageObservation::default(),
            stream_telemetry: ProviderStreamTelemetry::non_streaming(),
        })
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model_id(&self) -> &str {
        "claude-sonnet-5-5"
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn runtime_joint_sequence() {
    let ops = std::env::args()
        .find_map(|a| a.strip_prefix("--skip=ops:").map(ToOwned::to_owned))
        .unwrap_or_else(|| "PTMSC".to_string());
    let path = db_path();
    let conv_id = "conv-crash";
    let db = Database::open(&path).await.expect("open db");
    crate::db::run_pending_migrations(db.pool())
        .await
        .expect("migrate");
    let on_call = Arc::new(tokio::sync::Notify::new());
    let validation_errors = Arc::new(Mutex::new(Vec::new()));
    let llm = Arc::new(SequenceLlm {
        steps: ops.chars().collect(),
        calls: AtomicUsize::new(0),
        on_call: Arc::clone(&on_call),
        validation_errors: Arc::clone(&validation_errors),
    });
    let runtime = run_production_startup_recovery(&db, llm).await;

    let mut acked_ids = Vec::new();
    for (i, op) in ops.chars().enumerate() {
        match op {
            'P' | 'T' | 'M' => {
                wait_for_idle(&runtime, &db, conv_id).await;
                let tag = match op {
                    'T' => "TOOL:run think",
                    'M' => "MULTI:run two thinks",
                    _ => "PLAIN:hello",
                };
                let mid = format!("seq-m-{i}");
                runtime
                    .send_event(
                        conv_id,
                        Event::UserMessage {
                            text: tag.into(),
                            llm_text: None,
                            images: vec![],
                            files: vec![],
                            message_id: mid.clone(),
                            user_agent: None,
                            skill_invocation: None,
                        },
                    )
                    .await
                    .unwrap_or_else(|e| {
                        panic!("ordinary turn op='{op}' ({mid}) rejected after Idle: {e}")
                    });
                acked_ids.push(mid);
            }
            'S' => {
                wait_for_idle(&runtime, &db, conv_id).await;
                let mid = format!("seq-slow-{i}");
                let notify = on_call.notified();
                runtime
                    .send_event(
                        conv_id,
                        Event::UserMessage {
                            text: "SLOW:trigger steer".into(),
                            llm_text: None,
                            images: vec![],
                            files: vec![],
                            message_id: mid.clone(),
                            user_agent: None,
                            skill_invocation: None,
                        },
                    )
                    .await
                    .unwrap_or_else(|e| {
                        panic!("initiating turn for op='S' ({mid}) rejected after Idle: {e}")
                    });
                acked_ids.push(mid);
                let _ = phoenix_time::timer::timeout(Duration::from_millis(500), notify).await;
                let sid = format!("seq-steer-{i}");
                if runtime
                    .enqueue_steer_message(
                        conv_id,
                        Event::SteerMessage {
                            origin: InputOrigin::UnknownHistorical,
                            text: "PLAIN:steered".into(),
                            llm_text: None,
                            images: vec![],
                            files: vec![],
                            message_id: sid.clone(),
                            user_agent: None,
                            skill_invocation: None,
                        },
                        &format!("fp-{sid}"),
                    )
                    .await
                    .is_ok()
                {
                    acked_ids.push(sid);
                }
            }
            'C' => {
                let _ = runtime
                    .send_event(
                        conv_id,
                        Event::UserCancel {
                            reason: Some("fuzz cancel".into()),
                            cause: crate::state_machine::event::CancelCause::UserRequested,
                        },
                    )
                    .await;
            }
            _ => {}
        }
    }

    wait_for_idle(&runtime, &db, conv_id).await;
    {
        let errs = validation_errors.lock().unwrap();
        assert!(
            errs.is_empty(),
            "provider-side history validation failed before restart: {errs:?}"
        );
    }
    verify_db_and_emit_recovered(&db, &path, conv_id, false).await;

    // Every accepted UserMessage / SteerMessage must exist in messages OR steering_messages
    let persisted: HashSet<String> = db
        .get_messages(conv_id)
        .await
        .expect("get_messages")
        .into_iter()
        .map(|m| m.message_id)
        .collect();
    let queued: HashSet<String> =
        sqlx::query_scalar("SELECT message_id FROM steering_messages WHERE conversation_id = ?1")
            .bind(conv_id)
            .fetch_all(db.pool())
            .await
            .expect("steering")
            .into_iter()
            .collect();
    for id in acked_ids {
        assert!(
            persisted.contains(&id) || queued.contains(&id),
            "accepted message/steer {id} vanished from SQLite!"
        );
    }

    // Re-run startup recovery on the same DB to confirm restart idempotency!
    runtime.begin_process_shutdown();
    runtime.drain_process_shutdown().await;
    let llm2 = Arc::new(SequenceLlm {
        steps: vec![],
        calls: AtomicUsize::new(0),
        on_call: Arc::new(tokio::sync::Notify::new()),
        validation_errors: Arc::clone(&validation_errors),
    });
    let runtime2 = run_production_startup_recovery(&db, llm2.clone()).await;
    wait_for_idle(&runtime2, &db, conv_id).await;

    // Exercise a live post-recovery turn on runtime2 so sequences ending in cancellation
    // (e.g., `TC` or `MC`) still send the recovered history through provider-side pairing
    // validation and prove the conversation is not wedged after restart.
    let post_id = "seq-post-recovery".to_string();
    runtime2
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "PLAIN:post-restart verification".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: post_id.clone(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("post-restart verification turn rejected: {e}"));
    phoenix_time::timer::timeout(Duration::from_secs(15), async {
        loop {
            let msgs = db.get_messages(conv_id).await.expect("get_messages");
            let has_reply = msgs
                .iter()
                .position(|m| m.message_id == post_id)
                .is_some_and(|pos| {
                    msgs[pos + 1..]
                        .iter()
                        .any(|m| m.message_type == MessageType::Agent)
                });
            let eff = runtime2.effective_conversation_state(conv_id).await;
            let state = match eff {
                Some(s) => s,
                None => {
                    db.get_conversation(conv_id)
                        .await
                        .expect("get_conversation")
                        .state
                }
            };
            if has_reply && matches!(state, ConvState::Idle) {
                return;
            }
            phoenix_time::timer::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("post-restart verification turn wedged");
    assert!(
        llm2.calls.load(Ordering::SeqCst) >= 1,
        "post-restart verification turn never reached provider"
    );

    verify_db_and_emit_recovered(&db, &path, conv_id, false).await;
    let errs = validation_errors.lock().unwrap();
    assert!(
        errs.is_empty(),
        "provider-side history validation failed during sequence: {errs:?}"
    );
    drop(errs);
    runtime2.begin_process_shutdown();
    runtime2.drain_process_shutdown().await;
    db.pool().close().await;
    emit("RUNTIME_JOINT_OK");
}
