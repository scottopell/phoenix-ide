use super::*;
use futures::FutureExt as _;
use sqlx::{pool::PoolConnection, Sqlite};

type LiveRuntime = ConversationRuntime<DatabaseStorage, Arc<MockLlmClient>, Arc<LiveTools>>;

struct Started {
    ordinal: usize,
    cancel: CancellationToken,
}

struct LiveTools {
    starts: mpsc::UnboundedSender<Started>,
    finishes: mpsc::UnboundedSender<usize>,
    releases: Vec<Semaphore>,
}

struct Finished<'a>(&'a LiveTools, usize);

impl Drop for Finished<'_> {
    fn drop(&mut self) {
        let _ = self.0.finishes.send(self.1);
    }
}

#[async_trait::async_trait]
impl ToolExecutor for LiveTools {
    fn foreground_execution(&self, _: &str) -> crate::tools::ForegroundExecution {
        crate::tools::ForegroundExecution::Concurrent
    }

    async fn execute(
        &self,
        call: crate::runtime::deny_gate::CheckedToolCall,
        context: ToolContext,
    ) -> Option<ToolOutput> {
        let (name, input) = call.into_parts();
        assert_eq!(name, "bash");
        let ordinal = input["cmd"].as_str().unwrap().parse::<usize>().unwrap();
        let _finished = Finished(self, ordinal);
        self.starts
            .send(Started {
                ordinal,
                cancel: context.cancel,
            })
            .unwrap();
        // Intentionally uncooperative: only the owning task's retirement ends a held call.
        self.releases[ordinal].acquire().await.unwrap().forget();
        Some(ToolOutput::success(format!("authentic output {ordinal}")))
    }

    async fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "bash".into(),
            description: "Controlled execution under pool pressure".into(),
            input_schema: serde_json::json!({"type":"object"}),
            defer_loading: false,
        }]
    }
}

struct Fixture {
    runtime: LiveRuntime,
    db: crate::db::Database,
    starts: mpsc::UnboundedReceiver<Started>,
    finishes: mpsc::UnboundedReceiver<usize>,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new(denial: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let db = sqlite_batch_database(directory.path()).await;
        let content = (0..10)
            .map(|ordinal| {
                let command = if denial && ordinal == 1 {
                    "git add -A".into()
                } else {
                    ordinal.to_string()
                };
                ContentBlock::tool_use(
                    format!("call-{ordinal}"),
                    "bash",
                    serde_json::json!({"op":"run","cmd":command}),
                )
            })
            .collect();
        let state = sqlite_batch_state(content);
        let (starts, started) = mpsc::unbounded_channel();
        let (finishes, retired_calls) = mpsc::unbounded_channel();
        let tools = Arc::new(LiveTools {
            starts,
            finishes,
            releases: (0..10).map(|_| Semaphore::new(0)).collect(),
        });
        seed_sqlite_tool_policy(&db, &tools.definitions().await).await;
        db.update_conversation_state("ordinary-batch", &state)
            .await
            .unwrap();
        let (events, receiver) = mpsc::channel(32);
        let llm = Arc::new(MockLlmClient::new("test-model"));
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text("complete batch observed")],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });
        let runtime = ConversationRuntime::new(
            ConvContext::new(
                "ordinary-batch",
                directory.path().to_path_buf(),
                "test-model",
                200_000,
                16_384,
                Some("anthropic".into()),
            ),
            state,
            DatabaseStorage::new(db.clone()),
            llm,
            tools,
            Arc::new(BrowserSessionManager::default()),
            Arc::new(crate::tools::BashHandleRegistry::new()),
            Arc::new(crate::tools::TmuxRegistry::new()),
            Arc::new(ModelRegistry::new_empty()),
            crate::terminal::ActiveTerminals::new(),
            receiver,
            events,
            SseBroadcaster::new(128, 0),
        );
        Self {
            runtime,
            db,
            starts: started,
            finishes: retired_calls,
            _directory: directory,
        }
    }

    fn begin(&mut self) {
        let ConvState::ToolExecuting { current_tool, .. } = &self.runtime.state else {
            panic!("fixture")
        };
        let first = current_tool.clone();
        self.runtime.begin_tool_preparation(&first).unwrap();
    }

    async fn begin_finished_preparations(&mut self) {
        self.begin();
        phoenix_time::timer::timeout(Duration::from_secs(60), async {
            while !self
                .runtime
                .foreground_dispatch
                .every_preparation_finished_or_unissued()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the independent preparation tasks finish before their outcomes are selected");
    }

    async fn observe(&mut self) -> Option<Event> {
        let observation = phoenix_time::timer::timeout(
            Duration::from_secs(60),
            self.runtime.foreground_dispatch.observe(),
        )
        .await
        .expect("the owned foreground observation completes");
        self.runtime
            .accept_foreground_observation(observation)
            .unwrap()
    }

    async fn launch_eight(&mut self) -> Vec<Started> {
        self.begin();
        for _ in 0..8 {
            assert!(self.observe().await.is_none());
        }
        let mut started = Vec::new();
        for _ in 0..8 {
            started.push(self.next_start().await);
        }
        started
    }

    async fn next_start(&mut self) -> Started {
        phoenix_time::timer::timeout(Duration::from_secs(60), self.starts.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn result(&mut self, ordinal: usize) -> Event {
        self.runtime.tool_executor.releases[ordinal].add_permits(1);
        phoenix_time::timer::timeout(
            Duration::from_secs(60),
            self.runtime
                .join_batch_call_for_test(&format!("call-{ordinal}")),
        )
        .await
        .expect("the released execution produces its typed receipt");
        let event = self
            .observe()
            .await
            .expect("the actual execution produced its receipt");
        assert!(matches!(&event, Event::ToolComplete { tool_use_id, result }
            if tool_use_id == &format!("call-{ordinal}") && !result.is_error()
            && result.output() == format!("authentic output {ordinal}")));
        event
    }

    async fn hold_connections(&self, free: u32) -> Vec<PoolConnection<Sqlite>> {
        let mut held = Vec::new();
        for _ in free..self.db.pool().options().get_max_connections() {
            held.push(
                phoenix_time::timer::timeout(Duration::from_secs(60), self.db.pool().acquire())
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        held
    }

    async fn drain_cancelled(&mut self) {
        phoenix_time::timer::timeout(Duration::from_secs(60), async {
            while !matches!(self.runtime.state, ConvState::Idle) {
                if let Some(event) = self.observe().await {
                    self.runtime.process_event(event).await.unwrap();
                }
            }
        })
        .await
        .expect("the committed cancellation drains every owner");
        assert!(self.starts.try_recv().is_err());
        assert!(self.runtime.llm_client.recorded_requests().is_empty());
    }

    async fn results(&self) -> Vec<phoenix_core::domain::db_schema::ToolContent> {
        self.db
            .get_messages("ordinary-batch")
            .await
            .unwrap()
            .into_iter()
            .filter_map(|message| {
                if let MessageContent::Tool(result) = message.content {
                    Some(result)
                } else {
                    None
                }
            })
            .collect()
    }

    async fn assert_clean_pool(&self) {
        let _all = self.hold_connections(0).await;
        assert_eq!(
            self.db.tool_preparation_admission().available_permits(),
            phoenix_db::TOOL_PREPARATION_READS
        );
    }
}

#[tokio::test]
async fn ten_executed_calls_refill_and_commit_on_one_free_connection() {
    let mut fixture = Fixture::new(false).await;
    let held = fixture.hold_connections(1).await;
    let started = fixture.launch_eight().await;
    assert_eq!(started.len(), 8);
    assert!(fixture.starts.try_recv().is_err());
    let event = fixture.result(1).await;
    assert!(!fixture.runtime.foreground_dispatch.any_preparing());
    assert!(
        fixture.starts.try_recv().is_err(),
        "a received result alone cannot release a slot"
    );
    fixture.runtime.process_event(event).await.unwrap();
    assert!(fixture.observe().await.is_none());
    assert_eq!(fixture.next_start().await.ordinal, 8);
    assert!(fixture.starts.try_recv().is_err());
    let event = fixture.result(2).await;
    fixture.runtime.process_event(event).await.unwrap();
    assert!(fixture.observe().await.is_none());
    assert_eq!(fixture.next_start().await.ordinal, 9);
    for ordinal in [9, 8, 7, 6, 5, 4, 3, 0] {
        assert!(fixture.runtime.llm_client.recorded_requests().is_empty());
        assert!(fixture.runtime.llm_task_handle.is_none());
        let event = fixture.result(ordinal).await;
        fixture.runtime.process_event(event).await.unwrap();
    }
    let results = fixture.results().await;
    assert_eq!(results.len(), 10);
    for (ordinal, result) in results.iter().enumerate() {
        assert_eq!(result.tool_use_id, format!("call-{ordinal}"));
        assert_eq!(result.content(), format!("authentic output {ordinal}"));
        assert!(!result.is_error);
    }
    assert!(matches!(
        fixture.runtime.state,
        ConvState::LlmRequesting { .. }
    ));
    assert!(!fixture.runtime.fatal_local_authority_fence.is_closed());
    if let Some(task) = &mut fixture.runtime.llm_task_handle {
        phoenix_time::timer::timeout(Duration::from_secs(60), task)
            .await
            .unwrap()
            .unwrap();
    } else {
        panic!("the complete batch dispatches its one model request");
    }
    assert_model_round(&fixture.runtime.llm_client.recorded_requests());
    drop(held);
    fixture.runtime.abort_external_effects_in_memory();
    fixture.assert_clean_pool().await;
}

#[tokio::test]
async fn stop_retires_live_siblings_while_sqlite_save_and_preparation_are_blocked() {
    let mut fixture = Fixture::new(false).await;
    let started = fixture.launch_eight().await;
    let admission = fixture.db.tool_preparation_admission();
    let closed = Arc::clone(&admission)
        .acquire_many_owned(u32::try_from(phoenix_db::TOOL_PREPARATION_READS).unwrap())
        .await
        .unwrap();
    let event = fixture.result(0).await;
    fixture.runtime.process_event(event).await.unwrap();
    assert!(fixture.runtime.foreground_dispatch.any_preparing());
    let event = fixture.result(1).await;
    let held = fixture.hold_connections(0).await;
    let (acknowledged, _) = mpsc::channel(4);
    let (events, _, inbox) = crate::runtime::cancellation_inbox::channel(
        fixture.runtime.event_tx.clone_for_detached_task(),
        acknowledged,
    );
    fixture.runtime = fixture.runtime.with_cancellation_input_receiver(inbox);
    let llm = Arc::clone(&fixture.runtime.llm_client);
    let mut publications = fixture.runtime.broadcast_tx.subscribe();
    let save = Box::pin(fixture.runtime.process_event(event));
    let control = async {
        events.send(user_cancel()).await.unwrap();
        for call in started.iter().filter(|call| call.ordinal >= 2) {
            call.cancel.cancelled().await;
        }
        let mut finished = std::collections::HashSet::new();
        while finished.len() != 8 {
            finished.insert(
                phoenix_time::timer::timeout(Duration::from_secs(60), fixture.finishes.recv())
                    .await
                    .expect("every held execution retires before database connections are released")
                    .unwrap(),
            );
        }
        assert!(fixture.starts.try_recv().is_err());
        assert!(llm.recorded_requests().is_empty());
        assert!(
            publications.try_recv().is_err(),
            "neither the save nor Stop may publish before the pool is released"
        );
        drop(held);
    };
    let (saved, ()) = phoenix_time::timer::timeout(Duration::from_secs(60), async {
        tokio::join!(save, control)
    })
    .await
    .expect("the original resource cutoff retires uncooperative tools before the pool is released");
    saved.unwrap();
    assert!(fixture.runtime.has_pending_cancellation());
    assert!(!fixture.runtime.foreground_dispatch.any_preparing());
    assert_eq!(fixture.runtime.settle_cancellation_input().await, None);
    drop(closed);
    fixture.drain_cancelled().await;
    let results = fixture.results().await;
    assert_eq!(results.len(), 10);
    for (ordinal, result) in results.iter().enumerate().take(2) {
        assert_eq!(result.content(), format!("authentic output {ordinal}"));
        assert!(!result.is_error);
    }
    assert_eq!(results[8].content(), "Cancelled by user");
    assert_eq!(results[9].content(), "Skipped due to cancellation");
    assert!(results[2..].iter().all(|result| !result.is_error));
    fixture.assert_clean_pool().await;
}

async fn finished_results_and_rejected_stop(reject: bool) {
    let mut fixture = Fixture::new(true).await;
    fixture.begin_finished_preparations().await;
    assert!(fixture.observe().await.is_none());
    assert_eq!(fixture.next_start().await.ordinal, 0);
    fixture.runtime.tool_executor.releases[0].add_permits(1);
    phoenix_time::timer::timeout(
        Duration::from_secs(60),
        fixture.runtime.join_batch_call_for_test("call-0"),
    )
    .await
    .expect("the released call completes before cancellation");
    let initial = fixture.runtime.state.clone();
    if reject {
        sqlx::query("CREATE TRIGGER reject_cancel BEFORE UPDATE OF state ON conversations BEGIN SELECT RAISE(ABORT, 'cancellation checkpoint rejected'); END")
            .execute(fixture.db.pool()).await.unwrap();
    }
    let held = fixture.hold_connections(0).await;
    let mut publications = fixture.runtime.broadcast_tx.subscribe();
    {
        let mut stop = Box::pin(fixture.runtime.process_event(user_cancel()));
        assert!(matches!(
            futures::poll!(&mut stop),
            std::task::Poll::Pending
        ));
        assert!(fixture.starts.try_recv().is_err());
        assert!(publications.try_recv().is_err());
        drop(held);
        let outcome = phoenix_time::timer::timeout(Duration::from_secs(60), stop)
            .await
            .unwrap();
        if reject {
            assert!(outcome
                .unwrap_err()
                .contains("cancellation checkpoint rejected"));
        } else {
            outcome.unwrap();
        }
    }
    if reject {
        assert_eq!(fixture.runtime.state, initial);
        assert_eq!(
            fixture
                .db
                .get_conversation("ordinary-batch")
                .await
                .unwrap()
                .state,
            initial
        );
        assert!(fixture.results().await.is_empty());
        assert!(publications.try_recv().is_err());
        assert!(fixture
            .runtime
            .foreground_dispatch
            .observe()
            .now_or_never()
            .is_none());
        assert!(!fixture.runtime.fatal_local_authority_fence.is_closed());
        sqlx::query("DROP TRIGGER reject_cancel")
            .execute(fixture.db.pool())
            .await
            .unwrap();
        fixture.runtime.process_event(user_cancel()).await.unwrap();
    }
    fixture.drain_cancelled().await;
    let results = fixture.results().await;
    assert_eq!(results.len(), 10);
    assert_eq!(results[0].tool_use_id, "call-0");
    assert_eq!(results[0].content(), "authentic output 0");
    assert!(!results[0].is_error);
    assert_eq!(results[1].tool_use_id, "call-1");
    assert!(results[1].is_error);
    let denial: serde_json::Value = serde_json::from_str(results[1].content()).unwrap();
    assert_eq!(denial["error"], "command_safety_rejected");
    assert!(denial["reason"].as_str().unwrap().contains("blind git add"));
    for (ordinal, result) in results.iter().enumerate().skip(2) {
        assert_eq!(result.tool_use_id, format!("call-{ordinal}"));
        assert_eq!(
            result.content(),
            if ordinal < 8 {
                "Cancelled by user"
            } else {
                "Skipped due to cancellation"
            }
        );
        assert!(!result.is_error);
    }
    fixture.assert_clean_pool().await;
}

#[tokio::test]
async fn rejected_sqlite_stop_parks_finished_execution_and_preparation_results() {
    finished_results_and_rejected_stop(true).await;
}

#[tokio::test]
async fn successful_sqlite_stop_keeps_the_same_finished_results() {
    finished_results_and_rejected_stop(false).await;
}

fn assert_model_round(requests: &[phoenix_llm::LlmRequest]) {
    assert_eq!(requests.len(), 1);
    let source = requests[0]
        .messages
        .iter()
        .find(|message| message.source_message_id.as_deref() == Some("sqlite-batch-owner"))
        .expect("the model sees the owning assistant source");
    assert_eq!(source.content.len(), 10);
    let results: Vec<_> = requests[0]
        .messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => Some((tool_use_id.clone(), content.clone(), *is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        (0..10)
            .map(|ordinal| (
                format!("call-{ordinal}"),
                format!("authentic output {ordinal}"),
                false
            ))
            .collect::<Vec<_>>()
    );
}
