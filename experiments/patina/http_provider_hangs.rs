//! Two-machine real HTTP/TCP provider & MCP hang/fault probes (#2).
//!
//! Exercises Phoenix's REAL `phoenix_llm::LlmServiceImpl` (reqwest + Anthropic SSE parser +
//! StreamAccumulator + LlmAttemptDeadline) and REAL `phoenix_mcp::McpClientManager` (Streamable
//! HTTP JSON-RPC + tool_call_timeout + Stop cancellation) against `mock_provider_server.py`
//! running on `[machine.provider]` under Patina `--faults net,pause,partition`.

use crate::db::Database;
use crate::platform::PlatformCapability;
use crate::runtime::{RuntimeManager, SseEvent};
use crate::state_machine::event::{CancelCause, Event};
use phoenix_core::builtin_models::BuiltinModelId;
use phoenix_core::domain::db_schema::MessageType;
use phoenix_core::domain::sm_state::ConvState;
use phoenix_llm::{
    all_models, AuthStyle, CredentialSource, LlmAuth, LlmService, LlmServiceImpl, ModelRegistry,
    RejectionRecovery, RejectionTerminal,
};
use phoenix_mcp::{HttpAuth, McpClientManager, McpServerConfig};
use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug)]
struct TestApiKey(&'static str);

#[async_trait::async_trait]
impl CredentialSource for TestApiKey {
    async fn get(&self) -> Option<String> {
        Some(self.0.to_string())
    }
    async fn invalidate(&self) -> bool {
        false
    }
    async fn on_rejected(&self, _rejected: &str) -> RejectionRecovery {
        RejectionRecovery::Terminal(RejectionTerminal::NotRefreshable)
    }
}

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

fn provider_base() -> String {
    std::env::var("PHOENIX_PROVIDER_URL").unwrap_or_else(|_| "http://provider:9000".to_string())
}

async fn fetch_provider_stat(base: &str, key: &str) -> u64 {
    let host_port = base
        .strip_prefix("http://")
        .unwrap_or(base)
        .split('/')
        .next()
        .unwrap_or("provider:9000");
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let Ok(mut stream) = tokio::net::TcpStream::connect(host_port).await else {
        return 0;
    };
    let req = format!("GET /stats HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).await.is_err() {
        return 0;
    }
    let mut raw = Vec::new();
    if stream.read_to_end(&mut raw).await.is_err() {
        return 0;
    }
    let text = String::from_utf8_lossy(&raw);
    let Some((_, body)) = text.split_once("\r\n\r\n") else {
        return 0;
    };
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get(key).and_then(serde_json::Value::as_u64))
        .unwrap_or(0)
}

async fn wait_provider_stat_at_least(base: &str, key: &str, min_val: u64, limit: Duration) {
    phoenix_time::timer::timeout(limit, async {
        loop {
            if fetch_provider_stat(base, key).await >= min_val {
                return;
            }
            phoenix_time::timer::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("provider stat {key} never reached {min_val} within {limit:?}"));
}

fn real_anthropic_service(base: &str) -> Arc<dyn LlmService> {
    let spec = all_models()
        .into_iter()
        .find(|m| m.id == BuiltinModelId::ClaudeSonnet55.as_str())
        .expect("ClaudeSonnet55 spec");
    let auth = LlmAuth::new(Arc::new(TestApiKey("patina-test-key")), AuthStyle::ApiKey);
    Arc::new(LlmServiceImpl::new(
        spec,
        auth,
        Some(format!("{base}/v1/messages")),
        None,
        None,
        vec![],
        BTreeMap::new(),
    ))
}

async fn setup_real_runtime(
    db_name: &str,
    base: &str,
    mcp_timeout: Duration,
    connect_mcp: bool,
) -> (Database, Arc<RuntimeManager>, Arc<McpClientManager>) {
    let path = format!("/work/{db_name}");
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{path}-wal"));
    let _ = std::fs::remove_file(format!("{path}-shm"));
    let db = Database::open(&path).await.expect("open db");
    crate::db::run_pending_migrations(db.pool())
        .await
        .expect("migrate");

    let llm = real_anthropic_service(base);
    let llm_registry = Arc::new(ModelRegistry::for_test_with_sonnet(llm));
    let mcp = Arc::new(McpClientManager::new());

    if connect_mcp {
        let cfg = McpServerConfig::Http {
            url: format!("{base}/mcp"),
            headers: HashMap::new(),
            auth: HttpAuth::None,
            tool_call_timeout: mcp_timeout,
        };
        let _ = mcp.reload_with_configs(vec![("remote".into(), cfg)]).await;
        mcp.wait_for_servers_settled().await;
    }

    let runtime = Arc::new(RuntimeManager::new(
        db.clone(),
        llm_registry,
        PlatformCapability::None {
            details: "patina-http-provider".into(),
        },
        Arc::clone(&mcp),
        None,
    ));
    runtime
        .start_direct_turn_worker()
        .await
        .expect("start_direct_turn_worker");
    (db, runtime, mcp)
}

async fn wait_for_settled_state(
    runtime: &Arc<RuntimeManager>,
    db: &Database,
    conv_id: &str,
    limit: Duration,
) -> ConvState {
    phoenix_time::timer::timeout(limit, async {
        loop {
            let state = match runtime.effective_conversation_state(conv_id).await {
                Some(s) => s,
                None => {
                    db.get_conversation(conv_id)
                        .await
                        .expect("get_conversation")
                        .state
                }
            };
            if matches!(state, ConvState::Idle | ConvState::Error { .. }) {
                return state;
            }
            phoenix_time::timer::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("HTTP HANG BUG: conversation {conv_id} failed to settle within {limit:?}")
    })
}

async fn wait_for_reply_after(
    runtime: &Arc<RuntimeManager>,
    db: &Database,
    conv_id: &str,
    user_msg_id: &str,
    limit: Duration,
) -> (ConvState, String) {
    phoenix_time::timer::timeout(limit, async {
        loop {
            let state = match runtime.effective_conversation_state(conv_id).await {
                Some(s) => s,
                None => {
                    db.get_conversation(conv_id)
                        .await
                        .expect("get_conversation")
                        .state
                }
            };
            let msgs = db.get_messages(conv_id).await.expect("get_messages");
            let pos = msgs.iter().position(|m| m.message_id == user_msg_id);
            if let Some(p) = pos {
                if matches!(state, ConvState::Error { .. }) {
                    return (state, String::new());
                }
                if matches!(state, ConvState::Idle) {
                    if let Some(agent) = msgs[p + 1..]
                        .iter()
                        .rev()
                        .find(|m| m.message_type == MessageType::Agent)
                    {
                        return (state, agent.content.to_json().to_string());
                    }
                }
            }
            phoenix_time::timer::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("HTTP HANG BUG: no reply/error after {user_msg_id} within {limit:?}")
    })
}

/// Test A: Real Anthropic SSE + real HTTP MCP `tools/call` under `--faults net` / `net,pause`.
/// Asserts zero corrupted UTF-8, zero truncated assistant messages, zero hung actors,
/// and clean recovery after `patina ctl settle`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn http_llm_sse_and_mcp_under_net_faults() {
    let base = provider_base();
    let do_settle = std::env::var("PHOENIX_HTTP_SETTLE").unwrap_or_else(|_| "1".into()) == "1";
    let (db, runtime, mcp) =
        setup_real_runtime("http_net.db", &base, Duration::from_secs(20), true).await;
    let conv_id = "http-net-conv";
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

    // Turn 1 under live network faults: real Anthropic SSE -> real HTTP MCP `remote__echo` -> SSE reply
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "MCP_TOOL run echo".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-mcp-1".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send m-mcp-1");
    let (st1, reply1) = wait_for_reply_after(
        &runtime,
        &db,
        conv_id,
        "m-mcp-1",
        Duration::from_secs(35 * 60),
    )
    .await;
    if matches!(st1, ConvState::Idle) {
        // Under heavy pause/partition faults, the MCP tool itself may hit its 20s
        // tool_call_timeout or fail initial registration under partition (producing a
        // clean tool error fed back to the LLM), OR succeed with the echoed UTF-8 payload.
        assert!(
            reply1.contains("TOOL_DONE:")
                && (reply1.contains("hello-mcp-🦀日本語")
                    || reply1.contains("deadline exceeded")
                    || reply1.contains("timed out")
                    || reply1.contains("EUNAVAIL:")
                    || reply1.contains("MCP server 'remote'")),
            "corrupted or truncated MCP/SSE reply under net faults: {reply1}"
        );
    }

    // Turn 2 under live network faults: multi-byte UTF-8 SSE stream
    if matches!(st1, ConvState::Error { .. }) {
        let _ = runtime.send_event(conv_id, Event::DismissError).await;
        wait_for_settled_state(&runtime, &db, conv_id, Duration::from_secs(10)).await;
    }
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "TEXT_OK multi-byte utf8".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-text-2".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send m-text-2");
    let (st2, reply2) = wait_for_reply_after(
        &runtime,
        &db,
        conv_id,
        "m-text-2",
        Duration::from_secs(35 * 60),
    )
    .await;
    if matches!(st2, ConvState::Idle) {
        assert!(
            reply2.contains("HELLO_SSE_🦀🔥日本語_COMPLETE"),
            "corrupted/truncated UTF-8 SSE stream under net faults: {reply2}"
        );
    }

    // Settle faults -> reconnect MCP if dropped during net faults -> verify clean recovery turn!
    if do_settle {
        let out = std::process::Command::new("patina")
            .args(["ctl", "settle", "20"])
            .output()
            .expect("patina ctl settle");
        assert!(out.status.success(), "settle failed: {:?}", out.stderr);
    }
    if matches!(st2, ConvState::Error { .. }) {
        let _ = runtime.send_event(conv_id, Event::DismissError).await;
        wait_for_settled_state(&runtime, &db, conv_id, Duration::from_secs(10)).await;
    }
    let cfg = McpServerConfig::Http {
        url: format!("{base}/mcp"),
        headers: HashMap::new(),
        auth: HttpAuth::None,
        tool_call_timeout: Duration::from_secs(20),
    };
    let _ = mcp.reload_with_configs(vec![("remote".into(), cfg)]).await;
    mcp.wait_for_servers_settled().await;

    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "MCP_TOOL post-settle verification".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-post-3".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send m-post-3");
    let (st3, reply3) =
        wait_for_reply_after(&runtime, &db, conv_id, "m-post-3", Duration::from_secs(30)).await;
    assert!(
        matches!(st3, ConvState::Idle),
        "post-settle turn failed: {st3:?}"
    );
    assert!(
        reply3.contains("hello-mcp-🦀日本語"),
        "post-settle MCP+SSE reply mismatch: {reply3}"
    );

    runtime.begin_process_shutdown();
    runtime.drain_process_shutdown().await;
    db.pool().close().await;
    emit(&format!(
        "HTTP_NET_OK st1={} st2={} st3=Idle",
        st1.variant_name(),
        st2.variant_name()
    ));
}

/// Test B: Stalled real Anthropic SSE socket + Stop (`UserCancel`) MUST abort promptly
/// (< 2s virtual time, NOT waiting 10m for reqwest timeout), leave no truncated message,
/// and accept a fresh follow-up turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn http_llm_mid_stream_stall_stop_aborts_promptly() {
    let base = provider_base();
    let (db, runtime, _mcp) =
        setup_real_runtime("http_llm_stop.db", &base, Duration::from_secs(10), false).await;
    let conv_id = "http-llm-stop";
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

    // Subscribe to the conversation SSE stream BEFORE sending the prompt so we
    // deterministically observe the live `partial-before-stall` delta arriving inside
    // Phoenix before measuring Stop latency.
    let mut sse_rx = runtime.subscribe(conv_id).await.expect("subscribe sse");

    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "STALL_MID_STREAM".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-stall-1".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send STALL_MID_STREAM");

    // Wait for BOTH the provider to enter its stall AND Phoenix to emit the partial token delta.
    phoenix_time::timer::timeout(Duration::from_secs(10), async {
        let mut streamed = String::new();
        loop {
            match sse_rx.recv().await {
                Ok(SseEvent::Token { text, .. }) => {
                    streamed.push_str(&text);
                    if streamed.contains("partial-before-stall") {
                        return;
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(e) => panic!("SSE broadcast closed before partial delta arrived: {e}"),
            }
        }
    })
    .await
    .expect("never observed partial-before-stall SSE delta before Stop");
    wait_provider_stat_at_least(&base, "stall_sse_started", 1, Duration::from_secs(5)).await;

    let stop_budget = Duration::from_secs(2);
    let t_stop = phoenix_time::Instant::now();
    let st = phoenix_time::timer::timeout(stop_budget, async {
        runtime
            .send_event(
                conv_id,
                Event::UserCancel {
                    reason: Some("stop stalled stream".into()),
                    cause: CancelCause::UserRequested,
                },
            )
            .await
            .expect("send UserCancel");
        wait_for_settled_state(&runtime, &db, conv_id, stop_budget).await
    })
    .await
    .expect("Stop delivery + Idle settlement exceeded 2s budget on stalled SSE stream");
    let stop_ms = t_stop.elapsed().as_secs_f64() * 1000.0;
    assert!(
        stop_ms <= 2_000.0,
        "Stop latency exceeded 2000ms budget: {stop_ms:.2}ms"
    );
    assert!(
        matches!(st, ConvState::Idle),
        "Stop on stalled SSE stream did not return to Idle: {st:?}"
    );

    // Truncated "partial-before-stall" must NOT be persisted as a completed Agent message!
    let msgs = db.get_messages(conv_id).await.unwrap();
    assert!(
        !msgs.iter().any(|m| m
            .content
            .to_json()
            .to_string()
            .contains("partial-before-stall")),
        "truncated mid-stream partial text leaked into persisted DB: {msgs:?}"
    );

    // Fresh follow-up turn must succeed cleanly!
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "TEXT_OK after stop".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-after-stop".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send follow-up");
    let (st2, reply2) = wait_for_reply_after(
        &runtime,
        &db,
        conv_id,
        "m-after-stop",
        Duration::from_secs(15),
    )
    .await;
    assert!(matches!(st2, ConvState::Idle));
    assert!(reply2.contains("HELLO_SSE_🦀🔥日本語_COMPLETE"));

    runtime.begin_process_shutdown();
    runtime.drain_process_shutdown().await;
    db.pool().close().await;
    emit(&format!("HTTP_LLM_STOP_OK stop_ms={stop_ms:.2}"));
}

/// Test C: Stalled real Anthropic SSE socket with NO Stop MUST time out cleanly under
/// Phoenix's real 10m reqwest / attempt deadline (~50ms wall time under Patina's virtual clock!)
/// and accept a fresh follow-up turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn http_llm_mid_stream_stall_times_out_cleanly() {
    let base = provider_base();
    let (db, runtime, _mcp) =
        setup_real_runtime("http_llm_to.db", &base, Duration::from_secs(10), false).await;
    let conv_id = "http-llm-timeout";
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

    let stalls_before = fetch_provider_stat(&base, "stall_sse_started").await;
    let t0 = phoenix_time::Instant::now();
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "STALL_MID_STREAM".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-stall-to".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send STALL_MID_STREAM");

    // Allow up to 40 minutes virtual time so we measure the EXACT real stall-to-Error duration
    // (10m DEFAULT_LLM_ATTEMPT_DEADLINE × retries; Patina fast-forwards it in seconds!).
    let st = wait_for_settled_state(&runtime, &db, conv_id, Duration::from_secs(40 * 60)).await;
    let timeout_s = t0.elapsed().as_secs_f64();
    let stalls_after = fetch_provider_stat(&base, "stall_sse_started").await;
    assert!(
        stalls_after > stalls_before,
        "stalled SSE request never reached provider (before={stalls_before}, after={stalls_after})"
    );
    match &st {
        ConvState::Error {
            message,
            error_kind,
            ..
        } => {
            let msg_lower = message.to_lowercase();
            assert!(
                matches!(
                    error_kind,
                    crate::db::ErrorKind::TimedOut | crate::db::ErrorKind::Network
                ) && (msg_lower.contains("timed out") || msg_lower.contains("timeout")),
                "expected timeout classification after stalled SSE, got kind={error_kind:?} msg={message:?}"
            );
        }
        other => panic!("expected Error after stalled SSE timeout, got {other:?}"),
    }
    assert!(
        timeout_s >= 60.0,
        "stalled SSE failed too early ({timeout_s:.2}s) — expected real timeout deadline to elapse"
    );

    // Dismiss error and confirm fresh turn succeeds
    runtime
        .send_event(conv_id, Event::DismissError)
        .await
        .expect("dismiss error");
    wait_for_settled_state(&runtime, &db, conv_id, Duration::from_secs(5)).await;
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "TEXT_OK after timeout".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-after-to".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send after timeout");
    let (st2, reply2) = wait_for_reply_after(
        &runtime,
        &db,
        conv_id,
        "m-after-to",
        Duration::from_secs(15),
    )
    .await;
    assert!(matches!(st2, ConvState::Idle));
    assert!(reply2.contains("HELLO_SSE_🦀🔥日本語_COMPLETE"));

    runtime.begin_process_shutdown();
    runtime.drain_process_shutdown().await;
    db.pool().close().await;
    emit(&format!(
        "HTTP_LLM_TIMEOUT_OK virtual_timeout_s={timeout_s:.1}"
    ));
}

/// Test D: Stalled real Streamable HTTP MCP `tools/call` — verifies BOTH:
/// (1) Stop (`UserCancel`) aborts the stalled MCP call promptly (< 5s virtual time, not 30s/15m)
/// (2) Without Stop, `tool_call_timeout` (15s) fires cleanly and feeds the error back to the LLM.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn http_mcp_stall_stop_and_timeout_liveness() {
    let base = provider_base();
    let (db, runtime, _mcp) =
        setup_real_runtime("http_mcp_stall.db", &base, Duration::from_secs(15), true).await;
    let conv_id = "http-mcp-stall";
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

    // Part 1: Stall MCP tool call and press Stop -> must abort promptly (< 5s, NOT 15s!)
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "MCP_STALL part 1 stop".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-mcp-stop".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send MCP_STALL 1");

    // Wait until ToolExecuting is active (LLM returned tool_use remote__stall_tool)
    phoenix_time::timer::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(
                runtime.effective_conversation_state(conv_id).await,
                Some(ConvState::ToolExecuting { .. })
            ) {
                return;
            }
            phoenix_time::timer::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("never entered ToolExecuting for MCP_STALL");

    // Confirm the MCP HTTP request actually reached the provider's stall_tool before Stop.
    wait_provider_stat_at_least(&base, "stall_mcp_started", 1, Duration::from_secs(10)).await;
    let mcp_stop_budget = Duration::from_secs(5);
    let t_stop = phoenix_time::Instant::now();
    let st1 = phoenix_time::timer::timeout(mcp_stop_budget, async {
        runtime
            .send_event(
                conv_id,
                Event::UserCancel {
                    reason: Some("stop stalled MCP".into()),
                    cause: CancelCause::UserRequested,
                },
            )
            .await
            .expect("send UserCancel");
        wait_for_settled_state(&runtime, &db, conv_id, mcp_stop_budget).await
    })
    .await
    .expect("Stop delivery + Idle settlement exceeded 5s budget on stalled MCP call");
    let stop_ms = t_stop.elapsed().as_secs_f64() * 1000.0;
    assert!(
        stop_ms <= 5_000.0,
        "MCP Stop latency exceeded 5000ms budget: {stop_ms:.2}ms"
    );
    assert!(matches!(st1, ConvState::Idle), "MCP Stop failed: {st1:?}");

    // Part 2: Stall MCP tool call with NO Stop -> 15s tool_call_timeout fires cleanly -> LLM replies
    let stalls_before_part2 = fetch_provider_stat(&base, "stall_mcp_started").await;
    let t_to = phoenix_time::Instant::now();
    runtime
        .send_event(
            conv_id,
            Event::UserMessage {
                text: "MCP_STALL part 2 timeout".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "m-mcp-to".into(),
                user_agent: None,
                skill_invocation: None,
            },
        )
        .await
        .expect("send MCP_STALL 2");
    let (st2, reply2) =
        wait_for_reply_after(&runtime, &db, conv_id, "m-mcp-to", Duration::from_secs(45)).await;
    let to_s = t_to.elapsed().as_secs_f64();
    let stalls_after_part2 = fetch_provider_stat(&base, "stall_mcp_started").await;
    assert!(
        matches!(st2, ConvState::Idle),
        "MCP timeout did not settle to Idle: {st2:?}"
    );
    assert!(
        stalls_after_part2 > stalls_before_part2,
        "Part 2 MCP stall never reached the provider (before={stalls_before_part2}, after={stalls_after_part2})"
    );
    assert!(
        to_s >= 14.0,
        "expected ~15s MCP tool_call_timeout to elapse, got {to_s:.2}s"
    );
    let msgs = db.get_messages(conv_id).await.expect("get_messages");
    let part2_pos = msgs
        .iter()
        .position(|m| m.message_id == "m-mcp-to")
        .expect("m-mcp-to missing");
    let part2_tool = msgs[part2_pos + 1..]
        .iter()
        .find(|m| m.message_type == MessageType::Tool)
        .expect("Part 2 persisted Tool result missing")
        .content
        .to_json()
        .to_string()
        .to_lowercase();
    assert!(
        part2_tool.contains("timed out") || part2_tool.contains("deadline"),
        "expected persisted MCP tool result to report timeout expiration, got: {part2_tool}"
    );
    assert!(
        reply2.contains("TOOL_DONE:")
            && (reply2.to_lowercase().contains("timed out")
                || reply2.to_lowercase().contains("deadline")),
        "expected LLM follow-up reply echoing MCP timeout error, got: {reply2}"
    );

    runtime.begin_process_shutdown();
    runtime.drain_process_shutdown().await;
    db.pool().close().await;
    emit(&format!(
        "HTTP_MCP_STALL_OK stop_ms={stop_ms:.2} virtual_timeout_s={to_s:.1}"
    ));
}
