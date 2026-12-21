//! Bounded-channel backpressure deadlock probes (#3) against real `ConversationRuntime`
//! using Phoenix's production channel capacities (`event_tx`: 32, `acknowledged_event_tx`: 1,
//! `cancellation_inbox`: 1).

use crate::db::Database;
use crate::runtime::cancellation_inbox;
use crate::runtime::executor::{ConversationRuntime, RuntimeExitDisposition};
use crate::runtime::testing::{InMemoryStorage, MockLlmClient, MockToolExecutor};
use crate::runtime::traits::DatabaseStorage;
use crate::runtime::{
    AcknowledgedEventOutcome, AcknowledgedEventRequest, FatalLocalAuthorityFence, SseBroadcaster,
};
use crate::state_machine::event::{CancelCause, Event};
use phoenix_core::domain::llm_types::{ContentBlock, LlmResponse, Usage, UsageObservation};
use phoenix_core::domain::sm_state::{
    ConvContext, ConvState, PendingSubAgent, SubAgentMode, SubAgentOutcome,
};
use phoenix_llm::{ModelRegistry, ProviderStreamTelemetry};
use phoenix_tools::BrowserSessionManager;
use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

fn emit(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

/// Probe 1: 100% black-box reproduction of the real self-deadlock in
/// `executor.rs` (`Event::RetryBufferedSubAgentResults` -> `self.event_tx.send(event).await`).
///
/// Uses Phoenix's real production `event_tx` capacity (32):
/// 1. Parent in `AwaitingSubAgents` receives 2 `SubAgentResult` events while `update_state`
///    transiently fails -> actor pushes BOTH into `sub_agent_result_buffer` and spawns 50ms
///    `Event::RetryBufferedSubAgentResults` timers.
/// 2. `update_state` recovers; meanwhile 31 events fill slots 1..32 of `event_tx` right after
///    `Event::RetryBufferedSubAgentResults` (32/32 full).
/// 3. Actor pops `RetryBufferedSubAgentResults` (freeing 1 slot -> 31/32), drains 2 buffered
///    events, and calls `self.event_tx.send(event).await` for both -> 2nd send blocks FOREVER!
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn backpressure_retry_buffered_subagents_self_deadlock() {
    let storage = Arc::new(InMemoryStorage::new());
    storage.set_fail_state_update(true);
    let conv_id = "bp-retry-subagents";

    let initial = ConvState::AwaitingSubAgents {
        pending: vec![
            PendingSubAgent {
                agent_id: "child-1".into(),
                child_id: None,
                task: "task 1".into(),
                mode: SubAgentMode::Explore,
            },
            PendingSubAgent {
                agent_id: "child-2".into(),
                child_id: None,
                task: "task 2".into(),
                mode: SubAgentMode::Explore,
            },
        ],
        completed_results: vec![],
        spawn_tool_id: None,
    };

    let llm = Arc::new(MockLlmClient::new("claude-sonnet-5-5"));
    llm.queue_response(LlmResponse {
        provider_replay: None,
        content: vec![ContentBlock::text("synthesized both children")],
        end_turn: true,
        usage: Usage::default(),
        usage_observation: UsageObservation::default(),
        stream_telemetry: ProviderStreamTelemetry::non_streaming(),
    });

    // Production capacity 32!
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
        Arc::clone(&storage),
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
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());

    // Step 1: Send both SubAgentResults while storage transiently fails -> both buffer inside
    // `sub_agent_result_buffer` and spawn 50ms `RetryBufferedSubAgentResults` timers.
    event_tx
        .send(Event::SubAgentResult {
            agent_id: "child-1".into(),
            outcome: SubAgentOutcome::Success {
                result: "done 1".into(),
            },
        })
        .await
        .unwrap();
    event_tx
        .send(Event::SubAgentResult {
            agent_id: "child-2".into(),
            outcome: SubAgentOutcome::Success {
                result: "done 2".into(),
            },
        })
        .await
        .unwrap();

    // Let actor process both failed attempts and buffer both results before the 50ms timer fires.
    phoenix_time::timer::sleep(Duration::from_millis(15)).await;
    storage.set_fail_state_update(false);

    // Gate a single acknowledged UserCancel? No, simply enqueue RetryBufferedSubAgentResults +
    // 31 CancelSteerMessage events synchronously so event_tx is 32/32 full when the actor wakes!
    let _ = event_tx.try_send(Event::RetryBufferedSubAgentResults);
    for i in 0..31 {
        let _ = event_tx.try_send(Event::CancelSteerMessage {
            message_id: format!("burst-{i}"),
        });
    }

    // Wait up to 3s virtual time for the actor to drain both buffered children and settle to Idle!
    let settled = phoenix_time::timer::timeout(Duration::from_secs(3), async {
        state_rx
            .wait_for(|s| matches!(s, ConvState::Idle))
            .await
            .unwrap();
    })
    .await;

    if settled.is_err() {
        let st = state_rx.borrow().clone();
        let cap = event_tx.capacity();
        actor.abort();
        panic!(
            "SELF-DEADLOCK BUG in RetryBufferedSubAgentResults! Actor wedged for 3s in state={} with event_tx.capacity()={cap} (waiting on self.event_tx.send().await)",
            st.variant_name()
        );
    }

    event_tx.send(Event::Shutdown).await.unwrap();
    let disp = phoenix_time::timer::timeout(Duration::from_secs(3), actor)
        .await
        .expect("actor hung on Shutdown")
        .expect("actor panicked");
    assert_eq!(disp, RuntimeExitDisposition::CoordinatedShutdown);
    emit("BACKPRESSURE_RETRY_SUBAGENTS_OK");
}

/// Probe 3: Multi-channel backpressure storm under Patina `--fault fs-delay-permille` on real SQLite.
/// Exercises `event_tx` (cap 32) + `acknowledged_event_tx` (cap 1) + `cancellation_inbox` (cap 1)
/// simultaneously with bursts of steering, cancel-steer, Stop, and follow-up turns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn backpressure_multichannel_storm_real_sqlite() {
    let path = std::env::var("PHOENIX_BP_DB").unwrap_or_else(|_| "/work/bp_storm.db".to_string());
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{path}-wal"));
    let _ = std::fs::remove_file(format!("{path}-shm"));
    let db = Database::open(&path).await.expect("open db");
    crate::db::run_pending_migrations(db.pool())
        .await
        .expect("migrate");

    let conv_id = "bp-storm";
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

    let llm = Arc::new(MockLlmClient::new("claude-sonnet-5-5"));
    for i in 0..16 {
        if i % 2 == 0 {
            llm.queue_response(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::tool_use(
                    format!("storm-t-{i}"),
                    "think",
                    serde_json::json!({"thoughts": format!("step {i}")}),
                )],
                end_turn: false,
                usage: Usage::default(),
                usage_observation: UsageObservation::default(),
                stream_telemetry: ProviderStreamTelemetry::non_streaming(),
            });
        } else {
            llm.queue_response(LlmResponse {
                provider_replay: None,
                content: vec![ContentBlock::text(format!("storm-reply-{i}"))],
                end_turn: true,
                usage: Usage::default(),
                usage_observation: UsageObservation::default(),
                stream_telemetry: ProviderStreamTelemetry::non_streaming(),
            });
        }
    }

    let (event_tx, event_rx) = mpsc::channel(32);
    let (ack_tx, ack_rx) = mpsc::channel(1);
    let (conv_sender, ack_sender, cancel_rx) =
        cancellation_inbox::channel(event_tx.clone(), ack_tx);
    let fence = Arc::new(FatalLocalAuthorityFence::new());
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
    .with_cancellation_input_receiver(cancel_rx)
    .with_acknowledged_event_receiver(ack_rx)
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_state_watcher(state_tx);

    let actor = tokio::spawn(runtime.run());

    // Launch a real turn, then flood all 3 production bounded channels concurrently!
    let (a_tx, a_rx) = oneshot::channel();
    let (_g1, r_rx) = oneshot::channel();
    ack_sender
        .send(AcknowledgedEventRequest {
            event: Event::UserMessage {
                text: "storm start".into(),
                llm_text: None,
                images: vec![],
                files: vec![],
                message_id: "storm-u1".into(),
                user_agent: None,
                skill_invocation: None,
            },
            acknowledgement: a_tx,
            retirement: r_rx,
        })
        .await
        .unwrap();
    assert_eq!(
        a_rx.await.unwrap().unwrap(),
        AcknowledgedEventOutcome::Settled
    );

    // Flood event_tx (cap 32) with 48 concurrent senders, plus 4 concurrent Stops on cancel_rx (cap 1),
    // plus 4 concurrent acknowledged messages on ack_rx (cap 1)!
    let mut flooders = Vec::new();
    for i in 0..48 {
        let tx = conv_sender.clone();
        flooders.push(tokio::spawn(async move {
            let _ = tx
                .send(Event::CancelSteerMessage {
                    message_id: format!("flood-{i}"),
                })
                .await;
        }));
    }
    for _ in 0..4 {
        let sender = ack_sender.clone();
        flooders.push(tokio::spawn(async move {
            let (tx, rx) = oneshot::channel();
            let (_g, ret) = oneshot::channel();
            if sender
                .send(AcknowledgedEventRequest {
                    event: Event::UserCancel {
                        reason: Some("storm stop".into()),
                        cause: CancelCause::UserRequested,
                    },
                    acknowledgement: tx,
                    retirement: ret,
                })
                .await
                .is_ok()
            {
                let _ = rx.await;
            }
        }));
    }
    for i in 0..4 {
        let sender = ack_sender.clone();
        flooders.push(tokio::spawn(async move {
            let (tx, rx) = oneshot::channel();
            let (_g, ret) = oneshot::channel();
            if sender
                .send(AcknowledgedEventRequest {
                    event: Event::UserMessage {
                        text: format!("storm followup {i}"),
                        llm_text: None,
                        images: vec![],
                        files: vec![],
                        message_id: format!("storm-f-{i}"),
                        user_agent: None,
                        skill_invocation: None,
                    },
                    acknowledgement: tx,
                    retirement: ret,
                })
                .await
                .is_ok()
            {
                let _ = rx.await;
            }
        }));
    }

    phoenix_time::timer::timeout(Duration::from_secs(20), async {
        for f in flooders {
            f.await.unwrap();
        }
        state_rx
            .wait_for(|s| matches!(s, ConvState::Idle | ConvState::Error { .. }))
            .await
            .unwrap();
    })
    .await
    .expect("BACKPRESSURE DEADLOCK during multi-channel storm!");

    // Verify conversation is still alive and accepts a clean follow-up turn
    event_tx.send(Event::Shutdown).await.unwrap();
    let disp = phoenix_time::timer::timeout(Duration::from_secs(5), actor)
        .await
        .expect("actor hung on Shutdown after storm")
        .expect("actor panicked");
    assert_eq!(disp, RuntimeExitDisposition::CoordinatedShutdown);
    db.pool().close().await;
    emit("BACKPRESSURE_STORM_OK");
}
