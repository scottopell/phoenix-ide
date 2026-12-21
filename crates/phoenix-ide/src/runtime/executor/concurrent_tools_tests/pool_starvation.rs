use super::*;
use crate::runtime::traits::DatabaseStorage;

mod live_execution;

type PoolRuntime =
    ConversationRuntime<DatabaseStorage, Arc<MockLlmClient>, Arc<ControlledOrdinaryTools>>;

/// Below the pool's acquire timeout, so a failure is the stall itself.
const STALL: Duration = Duration::from_secs(10);

async fn database(directory: &std::path::Path) -> crate::db::Database {
    let path = directory.join("pool.db");
    let db = crate::db::Database::open_migrated_for_test(path.to_str().unwrap())
        .await
        .unwrap();
    let mut warm = Vec::new();
    for _ in 0..db.pool().options().get_max_connections() {
        warm.push(db.pool().acquire().await.unwrap());
    }
    db
}

async fn preparing(db: &crate::db::Database, id: &str, count: usize) -> PoolRuntime {
    db.create_conversation(id, id, "/tmp", true, None, None)
        .await
        .unwrap();
    let calls: Vec<_> = (0..count)
        .map(|ordinal| {
            ToolCall::new(
                format!("call-{ordinal}"),
                ToolInput::from_name_and_value(
                    "bash",
                    serde_json::json!({"op": "run", "cmd": "fast-command"}),
                ),
            )
        })
        .collect();
    let state = ConvState::ToolExecuting {
        current_tool: calls[0].clone(),
        remaining_tools: calls[1..].to_vec(),
        completed_results: vec![],
        pending_sub_agents: vec![],
        assistant_message: crate::state_machine::AssistantMessage {
            message_id: format!("{id}-assistant"),
            content: calls
                .iter()
                .map(|call| ContentBlock::tool_use(&call.id, call.name(), call.input.to_value()))
                .collect(),
            ..Default::default()
        },
    };
    db.update_conversation_state(id, &state).await.unwrap();
    let (started, _) = mpsc::unbounded_channel();
    let (events, receiver) = mpsc::channel(16);
    let mut runtime = ConversationRuntime::new(
        ConvContext::new(
            id,
            std::path::PathBuf::from("/tmp"),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        state,
        DatabaseStorage::new(db.clone()),
        Arc::new(MockLlmClient::new("test-model")),
        Arc::new(ControlledOrdinaryTools {
            started,
            release_first: Arc::new(Semaphore::new(0)),
            fail_fast: false,
            tokens: std::sync::Mutex::default(),
            progress: std::sync::Mutex::default(),
            fast_release: std::sync::Mutex::default(),
            finished: std::sync::Mutex::default(),
            execution_finished: tokio::sync::Notify::new(),
        }),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        receiver,
        events,
        SseBroadcaster::new(128, 0),
    );
    runtime.begin_tool_preparation(&calls[0]).unwrap();
    runtime
}

/// The runtime loop's foreground branch: observe one sibling, then settle it
/// without polling the others.
async fn settle_one(runtime: &mut PoolRuntime) -> bool {
    phoenix_time::timer::timeout(STALL, async {
        let observation = runtime.foreground_dispatch.observe().await;
        let event = runtime
            .accept_foreground_observation(observation)
            .unwrap()
            .expect("an undeclared tool prepares to a completed result");
        Box::pin(runtime.process_event(event)).await.unwrap();
    })
    .await
    .is_ok()
}

async fn one_batch_settles(free: u32, calls: usize) -> bool {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let mut runtime = preparing(&db, "scarce", calls).await;
    let limit = db.pool().options().get_max_connections();
    let mut held = Vec::new();
    for _ in free..limit {
        held.push(db.pool().acquire().await.unwrap());
    }
    settle_one(&mut runtime).await
}

#[tokio::test]
async fn batch_settles_with_one_free_connection_and_two_calls() {
    assert!(one_batch_settles(1, 2).await);
}

#[tokio::test]
async fn batch_settles_with_two_free_connections_and_three_calls() {
    assert!(one_batch_settles(2, 3).await);
}

#[tokio::test]
async fn full_batch_settles_with_seven_free_connections() {
    assert!(one_batch_settles(7, 8).await);
}

/// Control: with a connection for every call, nothing has to queue.
#[tokio::test]
async fn full_batch_settles_with_eight_free_connections() {
    assert!(one_batch_settles(8, 8).await);
}

/// The production pool with nothing else using it: two ordinary batches alone.
#[tokio::test]
async fn two_full_batches_settle_on_the_whole_production_pool() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    assert_eq!(db.pool().options().get_max_connections(), 10);
    let mut first = preparing(&db, "first", 8).await;
    let mut second = preparing(&db, "second", 8).await;
    let settled = tokio::join!(settle_one(&mut first), settle_one(&mut second));
    assert_eq!(settled, (true, true));
}

/// Draining a batch accepts each call exactly once, whatever order they finish in.
#[tokio::test]
async fn every_call_of_a_batch_settles_exactly_once_on_one_connection() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let mut runtime = preparing(&db, "exactly-once", 8).await;
    let mut held = Vec::new();
    for _ in 1..db.pool().options().get_max_connections() {
        held.push(db.pool().acquire().await.unwrap());
    }
    for settled in 1..8 {
        assert!(settle_one(&mut runtime).await, "call {settled} stalled");
        let ConvState::ToolExecuting {
            completed_results, ..
        } = &runtime.state
        else {
            panic!("the round ends only with its last call")
        };
        let ids: std::collections::HashSet<_> = completed_results
            .iter()
            .map(|result| result.tool_use_id().to_string())
            .collect();
        assert_eq!((completed_results.len(), ids.len()), (settled, settled));
    }
    assert!(!runtime.fatal_local_authority_fence.is_closed());
}

/// Every preparation is a live task waiting for admission, so each one that is
/// not aborted still owns its reference when the test looks.
async fn batch_queued_at_admission(
    db: &crate::db::Database,
    id: &str,
) -> (PoolRuntime, usize, tokio::sync::OwnedSemaphorePermit) {
    let admission = db.tool_preparation_admission();
    let all = u32::try_from(phoenix_db::TOOL_PREPARATION_READS).unwrap();
    let closed = Arc::clone(&admission)
        .acquire_many_owned(all)
        .await
        .unwrap();
    let before = Arc::strong_count(&admission);
    let runtime = preparing(db, id, 8).await;
    wait_for_owners(&admission, |owners| owners >= before + 8).await;
    (runtime, before, closed)
}

async fn wait_for_owners(admission: &Arc<Semaphore>, accept: impl Fn(usize) -> bool) {
    phoenix_time::timer::timeout(STALL, async {
        while !accept(Arc::strong_count(admission)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} owners remain", Arc::strong_count(admission)));
}

/// Cancellation ends every queued preparation and accepts none of them.
#[tokio::test]
async fn cancelling_a_preparing_batch_ends_its_tasks_and_accepts_no_result() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let (mut runtime, before, _closed) = batch_queued_at_admission(&db, "cancelled").await;
    assert!(runtime.cancel_ordinary_batch());
    wait_for_owners(&db.tool_preparation_admission(), |owners| {
        owners <= before + 1
    })
    .await;
    assert!(matches!(
        &runtime.state,
        ConvState::ToolExecuting { completed_results, .. } if completed_results.is_empty()
    ));
}

/// Fatal exit and shutdown drop the runtime; its preparations end with it.
#[tokio::test]
async fn dropping_the_runtime_ends_its_preparation_tasks() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let (runtime, before, _closed) = batch_queued_at_admission(&db, "dropped").await;
    drop(runtime);
    wait_for_owners(&db.tool_preparation_admission(), |owners| {
        owners <= before + 1
    })
    .await;
}

/// Results that already exist when cancellation is selected stay authentic.
#[tokio::test]
async fn cancelling_after_preparations_finished_keeps_their_results() {
    let directory = tempfile::tempdir().unwrap();
    let db = database(directory.path()).await;
    let mut runtime = preparing(&db, "finished", 3).await;
    phoenix_time::timer::timeout(STALL, async {
        while !runtime.foreground_dispatch.every_preparation_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    runtime
        .process_event(Event::UserCancel {
            reason: None,
            cause: crate::state_machine::event::CancelCause::UserRequested,
        })
        .await
        .unwrap();
    let mut kept = Vec::new();
    while !matches!(runtime.state, ConvState::Idle) {
        let observation =
            phoenix_time::timer::timeout(STALL, runtime.foreground_dispatch.observe())
                .await
                .expect("every finished sibling is drained");
        let event = runtime
            .accept_foreground_observation(observation)
            .unwrap()
            .unwrap();
        if let Event::ToolComplete { result, .. } = &event {
            kept.push(result.output().to_string());
        }
        runtime.process_event(event).await.unwrap();
    }
    assert_eq!(kept.len(), 3, "{kept:?}");
    assert!(kept.iter().all(|output| output.starts_with("EUNAVAIL")));
}

/// Long enough to act in, short enough to test: the pool's own first wait.
const FIRST_WAIT: Duration = Duration::from_secs(2);

/// A ready call whose settlement has no connection to get, waiting again for one.
/// `during` runs while it waits; the pool is released when `during` ends.
async fn settle_while_starved(
    runtime: &mut PoolRuntime,
    db: &crate::db::Database,
    during: impl std::future::Future<Output = ()>,
) -> Result<(), String> {
    phoenix_time::timer::timeout(STALL, async {
        while !runtime
            .foreground_dispatch
            .every_preparation_finished_or_unissued()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut held = Vec::new();
    for _ in 0..db.pool().options().get_max_connections() {
        held.push(db.pool().acquire().await.unwrap());
    }
    let observation = runtime.foreground_dispatch.observe().await;
    let event = runtime
        .accept_foreground_observation(observation)
        .unwrap()
        .unwrap();
    let settled = std::cell::Cell::new(false);
    let settle = async {
        let outcome = Box::pin(runtime.process_event(event)).await;
        settled.set(true);
        outcome
    };
    let retried = async {
        // A settlement that fails before it waits again ends this too.
        while db.pool_observer().settlement_retries().0 == 0 && !settled.get() {
            tokio::task::yield_now().await;
        }
        during.await;
        drop(held);
    };
    phoenix_time::timer::timeout(Duration::from_secs(20), async {
        tokio::join!(settle, retried).0
    })
    .await
    .expect("the wait is bounded")
}

async fn starved_batch(
    directory: &std::path::Path,
    id: &str,
) -> (PoolRuntime, crate::db::Database) {
    let path = directory.join("starved.db");
    let db = crate::db::Database::open_for_settlement_wait_test(path.to_str().unwrap(), FIRST_WAIT)
        .await;
    let runtime = preparing(&db, id, 10).await;
    (runtime, db)
}

#[tokio::test]
async fn a_settlement_waits_again_and_keeps_the_process_up() {
    let directory = tempfile::tempdir().unwrap();
    let (mut runtime, db) = starved_batch(directory.path(), "recovers").await;
    settle_while_starved(&mut runtime, &db, async {})
        .await
        .unwrap();
    assert!(!runtime.fatal_local_authority_fence.is_closed());
    assert!(matches!(
        &runtime.state,
        ConvState::ToolExecuting { completed_results, .. } if completed_results.len() == 1
    ));
}

/// The round's last result takes another write than the ones before it.
#[tokio::test]
async fn the_last_settlement_of_a_round_waits_again_too() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("last.db");
    let db = crate::db::Database::open_for_settlement_wait_test(path.to_str().unwrap(), FIRST_WAIT)
        .await;
    let mut runtime = preparing(&db, "last", 2).await;
    assert!(settle_one(&mut runtime).await);
    settle_while_starved(&mut runtime, &db, async {})
        .await
        .unwrap();
    assert!(!runtime.fatal_local_authority_fence.is_closed());
    assert_eq!(db.pool_observer().settlement_retries(), (1, 0));
    let messages = db.get_messages("last").await.unwrap();
    assert_eq!(messages.len(), 3, "the assistant message and both results");
}

/// A Stop during the wait is seen at once, does not end it, and applies before
/// anything else launches.
#[tokio::test]
async fn a_stop_during_the_wait_launches_nothing_afterwards() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, db) = starved_batch(directory.path(), "stopped").await;
    let (acknowledged, _acknowledged) = mpsc::channel(4);
    let (events, _acknowledged_events, inbox) = crate::runtime::cancellation_inbox::channel(
        runtime.event_tx.clone_for_detached_task(),
        acknowledged,
    );
    let mut runtime = runtime.with_cancellation_input_receiver(inbox);
    let llm = Arc::clone(&runtime.llm_client);
    let tools = Arc::clone(&runtime.tool_executor);
    settle_while_starved(&mut runtime, &db, async {
        events.send(user_cancel()).await.unwrap();
        // The settlement polls the inbox while it waits; give it turns to do so.
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!runtime.fatal_local_authority_fence.is_closed());
    assert!(
        runtime.has_pending_cancellation(),
        "the Stop was seen during the wait and is owed next"
    );
    assert!(!runtime.foreground_dispatch.any_preparing());
    assert_eq!(runtime.settle_cancellation_input().await, None);
    let mut skipped = 0;
    while !matches!(runtime.state, ConvState::Idle) {
        let observation =
            phoenix_time::timer::timeout(STALL, runtime.foreground_dispatch.observe())
                .await
                .unwrap();
        if let Some(event) = runtime.accept_foreground_observation(observation).unwrap() {
            if let Event::ToolComplete { result, .. } = &event {
                skipped += usize::from(result.output().contains("Skipped due to cancellation"));
            }
            runtime.process_event(event).await.unwrap();
        }
    }
    assert_eq!(skipped, 2, "the two unissued calls never start");
    assert!(tools.tokens.lock().unwrap().is_empty());
    assert!(llm.recorded_requests().is_empty());
}

/// Well inside the 30 s budget: the wait ends with the process.
#[tokio::test]
async fn shutdown_during_the_wait_ends_it_without_waiting_out_the_budget() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, db) = starved_batch(directory.path(), "shutdown").await;
    let fence = crate::runtime::FatalLocalAuthorityFence::new();
    let mut runtime = runtime.with_fatal_local_authority_fence(Arc::clone(&fence));
    let closing = Arc::clone(&fence);
    let released = Arc::new(Semaphore::new(0));
    let hold = Arc::clone(&released);
    let started = std::cell::Cell::new(None);
    let outcome = {
        let settle = settle_while_starved(&mut runtime, &db, async {
            closing.close_for_process_shutdown();
            started.set(Some(phoenix_time::Instant::now()));
            // Connections stay held: only the closed fence can end the wait.
            let _ = phoenix_time::timer::timeout(Duration::from_secs(5), hold.acquire()).await;
        });
        let ended = async {
            phoenix_time::timer::timeout(Duration::from_secs(10), async {
                while db.pool_observer().settlement_retries() != (1, 0) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the closed fence ends the one wait");
            let waited = started.get().map(|at| at.elapsed());
            released.add_permits(1);
            waited
        };
        tokio::join!(settle, ended)
    };
    assert!(outcome.0.is_err());
    assert!(
        outcome.1.unwrap() < Duration::from_secs(1),
        "{:?}",
        outcome.1
    );
}

/// A round whose other call has settled: what is left makes the reads before its
/// save, and the first of them is where it waits.
async fn last_settlement(
    directory: &std::path::Path,
    id: &str,
) -> (PoolRuntime, crate::db::Database) {
    let path = directory.join("last.db");
    let db = crate::db::Database::open_for_settlement_wait_test(path.to_str().unwrap(), FIRST_WAIT)
        .await;
    let mut runtime = preparing(&db, id, 2).await;
    assert!(settle_one(&mut runtime).await);
    (runtime, db)
}

#[tokio::test]
async fn a_stop_during_a_reads_wait_asks_the_model_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, db) = last_settlement(directory.path(), "read-stop").await;
    let (acknowledged, _acknowledged) = mpsc::channel(4);
    let (events, _acknowledged_events, inbox) = crate::runtime::cancellation_inbox::channel(
        runtime.event_tx.clone_for_detached_task(),
        acknowledged,
    );
    let mut runtime = runtime.with_cancellation_input_receiver(inbox);
    let llm = Arc::clone(&runtime.llm_client);
    settle_while_starved(&mut runtime, &db, async {
        events.send(user_cancel()).await.unwrap();
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!runtime.fatal_local_authority_fence.is_closed());
    let seen_or_queued = runtime.has_pending_cancellation()
        || runtime
            .cancellation_input_rx
            .as_mut()
            .is_some_and(|inbox| inbox.try_recv().is_ok());
    assert!(seen_or_queued, "the Stop is still owed");
    assert!(
        runtime.llm_task_handle.is_none() && llm.recorded_requests().is_empty(),
        "the model was asked although a Stop was already waiting"
    );
}

/// The control for the test above: the same settlement without a Stop asks.
#[tokio::test]
async fn the_same_wait_without_a_stop_asks_the_model() {
    let directory = tempfile::tempdir().unwrap();
    let (mut runtime, db) = last_settlement(directory.path(), "read-control").await;
    settle_while_starved(&mut runtime, &db, async {})
        .await
        .unwrap();
    assert!(runtime.llm_task_handle.is_some());
}

/// Starved only between the two reads, so the wait is the steering queue's read.
#[tokio::test]
async fn the_steering_queues_read_waits_again_too() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, db) = last_settlement(directory.path(), "read-queue").await;
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let mut runtime = runtime.with_steering_projection_gate(Arc::clone(&gate));
    let closed = Arc::clone(&gate).lock_owned().await;
    let observation = runtime.foreground_dispatch.observe().await;
    let event = runtime
        .accept_foreground_observation(observation)
        .unwrap()
        .unwrap();
    let before = Arc::strong_count(&gate);
    let settled = std::cell::Cell::new(false);
    let settle = async {
        let outcome = Box::pin(runtime.process_event(event)).await;
        settled.set(true);
        outcome
    };
    let starve = async {
        // The settlement clones the gate to wait on it, after its first read.
        while Arc::strong_count(&gate) == before && !settled.get() {
            tokio::task::yield_now().await;
        }
        assert!(!settled.get(), "the settlement waits at the gate");
        let mut held = Vec::new();
        for _ in 0..db.pool().options().get_max_connections() {
            held.push(db.pool().acquire().await.unwrap());
        }
        drop(closed);
        while db.pool_observer().settlement_retries().0 == 0 && !settled.get() {
            tokio::task::yield_now().await;
        }
        drop(held);
    };
    phoenix_time::timer::timeout(Duration::from_secs(20), async {
        tokio::join!(settle, starve).0
    })
    .await
    .expect("the wait is bounded")
    .unwrap();
    assert!(!runtime.fatal_local_authority_fence.is_closed());
    assert_eq!(db.pool_observer().settlement_retries(), (1, 0));
}

#[tokio::test]
async fn shutdown_during_a_reads_wait_ends_it_at_once() {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, db) = last_settlement(directory.path(), "read-shutdown").await;
    let fence = crate::runtime::FatalLocalAuthorityFence::new();
    let mut runtime = runtime.with_fatal_local_authority_fence(Arc::clone(&fence));
    let closed_at = std::cell::Cell::new(None);
    let outcome = settle_while_starved(&mut runtime, &db, async {
        fence.close_for_process_shutdown();
        closed_at.set(Some(phoenix_time::Instant::now()));
        // Held on: only the closed fence can end the wait.
        while db.pool_observer().settlement_retries() != (1, 0) {
            tokio::task::yield_now().await;
        }
        assert!(closed_at.get().unwrap().elapsed() < Duration::from_secs(1));
    })
    .await;
    assert!(outcome.is_err());
}
