use super::*;
use crate::runtime::traits::DatabaseStorage;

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
    tokio::time::timeout(STALL, async {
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
    tokio::time::timeout(STALL, async {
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
    tokio::time::timeout(STALL, async {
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
        let observation = tokio::time::timeout(STALL, runtime.foreground_dispatch.observe())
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
