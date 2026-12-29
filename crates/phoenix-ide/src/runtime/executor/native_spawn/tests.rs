use super::*;
use crate::runtime::executor::{LlmToolSurface, OrdinaryRequestPurpose, RuntimeExitDisposition};
use crate::runtime::testing::{MockLlmClient, MockToolExecutor};
use crate::runtime::traits::{DatabaseStorage, StateStore};
use crate::runtime::{RuntimeManager, SseBroadcaster, SubAgentSpawnRequest};
use crate::state_machine::ConvContext;
use crate::tools::BrowserSessionManager;
use phoenix_core::domain::sm_state::{
    AssistantMessage, ConversationExecutionEnvironment, SpawnAgentsInput, SubAgentMode,
    SubAgentOutcome, SubAgentTask, ToolInput,
};
use phoenix_llm::{ContentBlock, ModelRegistry};
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};

type TestRuntime = ConversationRuntime<DatabaseStorage, Arc<MockLlmClient>, Arc<MockToolExecutor>>;

async fn pending_native_spawn() -> (Arc<RuntimeManager>, TestRuntime, SubAgentSpawnRequest) {
    let manager = Arc::new(crate::runtime::scope_liveness_tests::test_manager().await);
    let parent = manager
        .db()
        .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
        .await
        .unwrap();
    let call = ToolCall::new(
        "spawn",
        ToolInput::SpawnAgents(SpawnAgentsInput {
            tasks: (0..2)
                .map(|index| SubAgentTask {
                    task: format!("task {index}"),
                    cwd: None,
                    mode: Some(SubAgentMode::Explore),
                    execution: None,
                    max_turns: Some(1),
                    agent_type: None,
                })
                .collect(),
        }),
    );
    let state = ConvState::ToolExecuting {
        current_tool: call.clone(),
        remaining_tools: vec![],
        completed_results: vec![],
        pending_sub_agents: vec![],
        assistant_message: AssistantMessage::new(
            "assistant".into(),
            vec![ContentBlock::tool_use(
                "spawn",
                "spawn_agents",
                call.input.to_value(),
            )],
            None,
            None,
        ),
    };
    manager
        .db()
        .update_conversation_state(&parent.id, &state)
        .await
        .unwrap();
    let mut context = ConvContext::new(
        &parent.id,
        "/tmp".into(),
        "gpt-6.2-sol",
        200_000,
        16_384,
        Some("openai_responses".into()),
    );
    context.profile = phoenix_core::domain::sm_state::RuntimeProfile::Ember;
    context.execution_environment = ConversationExecutionEnvironment::NoFilesystem;
    context.resource_scope = phoenix_core::work_scope::ResourceScopeKey::Coordinator;
    let (event_tx, event_rx) = mpsc::channel(32);
    let (spawn_tx, mut spawn_rx) = mpsc::channel(1);
    let (cancel_tx, _) = mpsc::channel(1);
    let mut runtime = ConversationRuntime::new(
        context,
        state,
        DatabaseStorage::new(manager.db().clone()),
        Arc::new(MockLlmClient::new("gpt-6.2-sol")),
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new(&phoenix_llm::LlmConfig {
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        })),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx,
        SseBroadcaster::new(128, 0),
    )
    .with_spawn_channels(spawn_tx, cancel_tx)
    .with_fatal_local_authority_fence(Arc::clone(&manager.fatal_local_authority_fence));
    assert!(runtime.start_spawn_agents_tool(&call).unwrap().is_none());
    let request = spawn_rx
        .try_recv()
        .expect("native admission request was submitted");
    (manager, runtime, request)
}

async fn cancel(runtime: &mut TestRuntime) {
    runtime
        .process_event(Event::UserCancel {
            reason: None,
            cause: crate::state_machine::event::CancelCause::UserRequested,
        })
        .await
        .unwrap();
    assert!(matches!(runtime.state, ConvState::CancellingTool { .. }));
}

async fn issue_native_spawn(
    manager: &Arc<RuntimeManager>,
    request: SubAgentSpawnRequest,
) -> tokio::task::JoinHandle<()> {
    let mut admitted = request.control.subscribe_batch_admitted();
    let manager = Arc::clone(manager);
    let task = tokio::spawn(async move { manager.handle_spawn_request(request).await });
    phoenix_time::timer::timeout(
        Duration::from_secs(60),
        admitted.wait_for(|admitted| *admitted),
    )
    .await
    .expect("the real native batch admission committed")
    .unwrap();
    task
}

#[tokio::test]
async fn native_parent_authority_rejection_prevents_child_admission() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let control = Arc::clone(&request.control);
    sqlx::query(
        "CREATE TRIGGER reject_native_parent_action BEFORE INSERT ON startup_parent_actions
        BEGIN SELECT RAISE(ABORT, 'native parent authority rejected'); END",
    )
    .execute(manager.db().pool())
    .await
    .unwrap();
    manager.handle_spawn_request(request).await;
    let admission = runtime.observe_native_spawn().await;
    let event = runtime
        .native_spawn_observed(admission)
        .await
        .unwrap()
        .unwrap();
    let Event::ToolComplete {
        tool_use_id,
        result,
    } = event
    else {
        panic!("known parent-write failure must return its paired rejection")
    };
    assert_eq!(tool_use_id, "spawn");
    assert!(result.is_error() && result.output().contains("native parent authority rejected"));
    let children: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs")
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
    let actions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM startup_parent_actions")
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
    assert_eq!((children, actions), (0, 0));
    assert!(!manager.fatal_local_authority_fence.is_closed());
    assert_eq!(control.publication_count(), 1);
}

#[tokio::test]
async fn native_full_submission_stays_owned_and_cancels_in_the_real_loop() {
    let (manager, mut runtime, filler) = pending_native_spawn().await;
    runtime
        .native_spawn_handoff
        .take()
        .unwrap()
        .request_cancel();
    if let ConvState::ToolExecuting {
        assistant_message, ..
    } = &mut runtime.state
    {
        assistant_message.message_id = "full-submission-round".into();
    }
    manager
        .db()
        .update_conversation_state(&runtime.context.conversation_id, &runtime.state)
        .await
        .unwrap();
    let (sender, mut requests) = mpsc::channel(1);
    sender.try_send(filler).unwrap();
    runtime.spawn_tx = Some(sender);
    let ConvState::ToolExecuting { current_tool, .. } = &runtime.state else {
        unreachable!()
    };
    let current_tool = current_tool.clone();
    assert!(runtime
        .start_spawn_agents_tool(&current_tool)
        .unwrap()
        .is_none());
    let handoff = runtime.native_spawn_handoff.as_mut().unwrap();
    let control = Arc::clone(&handoff.control);
    let NativeSpawnPhase::Submission { send, .. } = &mut handoff.phase else {
        panic!("the full channel must retain submission")
    };
    let future = send.get_mut().unwrap();
    let original = std::mem::replace(future, Box::pin(std::future::pending()));
    let (entered, observed) = tokio::sync::oneshot::channel();
    *future = Box::pin(async move {
        let _ = entered.send(());
        original.await
    });
    let event_tx = runtime.event_tx.clone_for_detached_task();
    let (state_tx, mut states) = watch::channel(runtime.state.clone());
    let task = tokio::spawn(runtime.with_state_watcher(state_tx).run());
    phoenix_time::timer::timeout(Duration::from_secs(60), observed)
        .await
        .unwrap()
        .unwrap();
    phoenix_time::timer::pause();
    event_tx
        .send(Event::UserCancel {
            reason: None,
            cause: crate::state_machine::event::CancelCause::UserRequested,
        })
        .await
        .unwrap();
    let interrupted = phoenix_time::timer::timeout(Duration::from_millis(100), control.cancelled())
        .await
        .is_ok();
    phoenix_time::timer::resume();
    let settled_before_capacity = phoenix_time::timer::timeout(
        Duration::from_secs(60),
        states.wait_for(|state| matches!(state, ConvState::Idle)),
    )
    .await
    .is_ok();
    let filler = requests.try_recv().unwrap();
    let no_late_request = matches!(requests.try_recv(), Err(mpsc::error::TryRecvError::Empty));
    event_tx.send(Event::Shutdown).await.unwrap();
    assert_eq!(
        task.await.unwrap(),
        RuntimeExitDisposition::CoordinatedShutdown
    );
    manager.handle_spawn_request(filler).await;
    assert!(interrupted, "native interruption must occur within 100ms");
    assert!(
        settled_before_capacity,
        "cancellation must not await bounded send capacity"
    );
    assert!(no_late_request);
    assert!(control.is_closed());
    assert_eq!(control.publication_count(), 1);
    assert!(!manager.fatal_local_authority_fence.is_closed());
    let children: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs")
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
    let actions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM startup_parent_actions")
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
    assert_eq!((children, actions), (0, 0));
}

#[tokio::test]
async fn native_parent_write_owner_loss_or_cutoff_cannot_claim_unissued_batch() {
    for cutoff in [false, true] {
        let (manager, mut runtime, request) = pending_native_spawn().await;
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        *manager.native_admission_prewrite_barrier.lock().await = Some(Arc::clone(&barrier));
        let mut issued = request.control.subscribe_issue_attempt();
        let task = tokio::spawn({
            let manager = Arc::clone(&manager);
            async move { manager.handle_spawn_request(request).await }
        });
        barrier.wait().await;
        let held_connection = manager.db().pool().acquire().await.unwrap();
        barrier.wait().await;
        phoenix_time::timer::timeout(
            Duration::from_secs(60),
            issued.wait_for(|issued| *issued == Some(true)),
        )
        .await
        .unwrap()
        .unwrap();
        let next = crate::state_machine::transition(
            &runtime.state,
            &runtime.context,
            Event::UserCancel {
                reason: None,
                cause: crate::state_machine::event::CancelCause::UserRequested,
            },
        )
        .unwrap();
        runtime.state = next.new_state;
        runtime
            .native_spawn_handoff
            .as_mut()
            .unwrap()
            .request_cancel();
        if cutoff {
            assert!(matches!(
                runtime.classify_native_spawn_cutoff("spawn").await,
                NativeSpawnCutoff::Stop
            ));
        }
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(manager
            .fatal_local_authority_fence
            .fatal_authority_loss_is_latched());
        assert!(runtime.native_spawn_handoff.is_some());
        assert!(matches!(runtime.state, ConvState::CancellingTool { .. }));
        drop(held_connection);
        let children: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs")
            .fetch_one(manager.db().pool())
            .await
            .unwrap();
        assert_eq!(children, 0);
        assert!(runtime.llm_client.recorded_requests().is_empty());
    }
}

async fn install_ordinary_tool_policy(runtime: &mut TestRuntime) -> Arc<MockToolExecutor> {
    let tools = Arc::new(
        MockToolExecutor::new()
            .with_tool("bash", crate::tools::ToolOutput::success("must not run")),
    );
    runtime.tool_executor = Arc::new(Arc::clone(&tools));
    let definitions = tools.definitions().await;
    runtime
        .storage
        .prepare_tool_availability(
            &runtime.context.conversation_id,
            "native-cancel-failure",
            None,
            &definitions,
            &std::collections::BTreeSet::from(["bash".into()]),
            &[],
            &[],
            phoenix_core::domain::tool_discovery::ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
    tools
}

#[tokio::test]
async fn native_cancel_persistence_failure_retains_closing_origin_and_stops_queued_work() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let tools = install_ordinary_tool_policy(&mut runtime).await;
    let later = ToolCall::new(
        "later",
        ToolInput::from(crate::tools::BashToolInput::run("git status --short")),
    );
    if let ConvState::ToolExecuting {
        remaining_tools,
        assistant_message,
        ..
    } = &mut runtime.state
    {
        remaining_tools.push(later.clone());
        assistant_message.content.push(ContentBlock::tool_use(
            &later.id,
            later.name(),
            later.input.to_value(),
        ));
    }
    manager
        .db()
        .update_conversation_state(&runtime.context.conversation_id, &runtime.state)
        .await
        .unwrap();
    let control = Arc::clone(&request.control);
    let task = issue_native_spawn(&manager, request).await;
    let admitted = runtime.observe_native_spawn().await;
    assert!(matches!(
        &admitted,
        NativeSpawnObservation::Admission(Ok(SubAgentAdmissionReceipt {
            outcome: SubAgentAdmissionResponse::Admitted,
            ..
        }))
    ));
    sqlx::query("CREATE TRIGGER reject_native_cancel_checkpoint BEFORE INSERT ON execution_cancel_observations
        BEGIN SELECT RAISE(ABORT, 'native cancellation persistence failed'); END")
        .execute(manager.db().pool()).await.unwrap();
    let error = runtime
        .process_event(Event::UserCancel {
            reason: None,
            cause: crate::state_machine::event::CancelCause::UserRequested,
        })
        .await
        .unwrap_err();
    assert!(error.contains("native cancellation persistence failed"));
    let signalled_before_failed_write = control.is_cancelled();
    if !signalled_before_failed_write {
        runtime
            .native_spawn_handoff
            .as_mut()
            .unwrap()
            .request_cancel();
    }
    assert!(runtime
        .native_spawn_observed(admitted)
        .await
        .unwrap()
        .is_none());
    task.await.unwrap();
    let closure = runtime.observe_native_spawn().await;
    if let Some(event) = runtime.native_spawn_observed(closure).await.unwrap() {
        runtime.process_event(event).await.unwrap();
    }
    let ordinary_generation_before_teardown = runtime.serial_dispatch().execution.generation();
    runtime.abort_external_effects_in_memory();
    assert!(
        signalled_before_failed_write,
        "native interruption must precede the failing cancellation evidence write"
    );
    assert!(matches!(
        &runtime.state,
        ConvState::Error {
            error_kind: crate::db::ErrorKind::SubAgentError,
            message, ..
        } if message.contains("native cancellation persistence failed")
    ));
    assert_eq!(ordinary_generation_before_teardown, 0);
    assert!(tools.recorded_executions().is_empty());
    assert!(runtime.llm_client.recorded_requests().is_empty());
    assert!(!manager.fatal_local_authority_fence.is_closed());
    let owed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs WHERE parent_accepted_at_unix_micros IS NULL AND terminal_at_unix_micros IS NOT NULL AND initial_dispatch_claimed_at_unix_micros IS NULL").fetch_one(manager.db().pool()).await.unwrap();
    assert_eq!(owed, 2);
    let messages = manager
        .db()
        .get_messages(&runtime.context.conversation_id)
        .await
        .unwrap();
    assert!(!messages
        .iter()
        .any(|message| serde_json::to_string(&message.content)
            .unwrap()
            .contains("Cancellation completed")));
}

#[tokio::test]
async fn native_admitted_manager_loss_before_closure_write_is_known_failure() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let control = Arc::clone(&request.control);
    let manager_task = issue_native_spawn(&manager, request).await;
    let admission = runtime.observe_native_spawn().await;
    assert!(matches!(
        runtime.native_spawn_observed(admission).await.unwrap(),
        Some(Event::SpawnAgentsComplete { .. })
    ));
    manager_task.abort();
    assert!(manager_task.await.unwrap_err().is_cancelled());
    cancel(&mut runtime).await;
    let receipt = runtime
        .native_spawn_handoff
        .as_mut()
        .unwrap()
        .closure
        .try_recv()
        .expect("manager lifetime publishes its known pre-closure-write failure");
    assert!(matches!(
        receipt.evidence,
        NativeSpawnTerminalEvidence::Failed(_)
    ));
    assert!(runtime
        .native_spawn_observed(NativeSpawnObservation::Closure(Ok(receipt)))
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        runtime.state,
        ConvState::Error {
            error_kind: crate::db::ErrorKind::SubAgentError,
            ..
        }
    ));
    assert!(!manager.fatal_local_authority_fence.is_closed());
    assert_eq!(control.publication_count(), 1);
    let owed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs WHERE parent_accepted_at_unix_micros IS NULL AND terminal_at_unix_micros IS NULL AND initial_dispatch_claimed_at_unix_micros IS NULL").fetch_one(manager.db().pool()).await.unwrap();
    assert_eq!(owed, 2);
    assert!(runtime.tool_executor.recorded_executions().is_empty());
    assert!(runtime.llm_client.recorded_requests().is_empty());
}

#[tokio::test]
async fn native_prewrite_refusal_is_known_without_unknown_authority_or_false_completion() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    manager
        .fatal_local_authority_fence
        .close_for_process_shutdown();
    manager.handle_spawn_request(request).await;
    let response = runtime.observe_native_spawn().await;
    assert!(matches!(
        &response,
        NativeSpawnObservation::Admission(Ok(SubAgentAdmissionReceipt {
            outcome: SubAgentAdmissionResponse::Rejected(_),
            ..
        }))
    ));
    assert!(runtime.native_spawn_observed(response).await.is_err());
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs")
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(!manager
        .fatal_local_authority_fence
        .fatal_authority_loss_is_latched());

    let (manager, runtime, request) = pending_native_spawn().await;
    let mut lifecycle =
        crate::runtime::native_spawn::NativeSpawnLifecycleOwner::new(Arc::clone(&request.control));
    manager
        .admit_sub_agent_batch(
            &request.invocation.batch_id,
            spawn_request_specs(&request),
            &request.invocation.parent_conversation_id,
            request.parent_scope.clone(),
            request.parallel_work_qualified,
            &mut lifecycle,
        )
        .await
        .unwrap();
    let batch = phoenix_db::SubAgentBatchAdmission {
        batch_id: request.invocation.batch_id.clone(),
        parent_conversation_id: request.invocation.parent_conversation_id.clone(),
        parallel_work_qualified: request.parallel_work_qualified,
        runs: spawn_request_specs(&request)
            .iter()
            .map(|spec| phoenix_db::SubAgentRunAdmission {
                child_conversation_id: spec.agent_id.clone(),
                execution_authority: phoenix_db::SubAgentExecutionAuthority::ReadOnly,
            })
            .collect(),
    };
    manager
        .fatal_local_authority_fence
        .close_for_process_shutdown();
    assert!(matches!(
        manager
            .close_native_spawn_batch(&batch, &mut lifecycle)
            .await,
        NativeSpawnTerminalEvidence::Failed(_)
    ));
    let owed: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs WHERE parent_accepted_at_unix_micros IS NULL AND terminal_at_unix_micros IS NULL AND initial_dispatch_claimed_at_unix_micros IS NULL").fetch_one(manager.db().pool()).await.unwrap();
    assert_eq!(owed, 2);
    assert!(!manager
        .fatal_local_authority_fence
        .fatal_authority_loss_is_latched());
    assert!(matches!(runtime.state, ConvState::ToolExecuting { .. }));
    drop(request);
}

#[tokio::test]
async fn native_run_loop_accepts_cancellation_while_admission_response_is_outstanding() {
    let (manager, runtime, request) = pending_native_spawn().await;
    let origin = request.invocation.clone();
    let control = Arc::clone(&request.control);
    let manager_task = issue_native_spawn(&manager, request).await;
    let event_tx = runtime.event_tx.clone_for_detached_task();
    let (state_tx, mut state_rx) = watch::channel(runtime.state.clone());
    event_tx
        .send(Event::UserCancel {
            reason: None,
            cause: crate::state_machine::event::CancelCause::UserRequested,
        })
        .await
        .unwrap();
    let task = tokio::spawn(runtime.with_state_watcher(state_tx).run());
    phoenix_time::timer::timeout(Duration::from_secs(60), control.cancelled())
        .await
        .expect("native cancellation disposition was signalled");
    phoenix_time::timer::timeout(
        Duration::from_secs(60),
        state_rx.wait_for(|state| matches!(state, ConvState::Idle)),
    )
    .await
    .expect("native cancellation reaches real parent fan-in")
    .unwrap();
    assert!(manager
        .db()
        .owed_sub_agent_terminals(&origin.parent_conversation_id)
        .await
        .unwrap()
        .is_empty());
    let accepted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs WHERE parent_accepted_at_unix_micros IS NOT NULL AND initial_dispatch_claimed_at_unix_micros IS NULL").fetch_one(manager.db().pool()).await.unwrap();
    assert_eq!(accepted, 2);
    manager_task.await.unwrap();
    event_tx.send(Event::Shutdown).await.unwrap();
    assert_eq!(
        task.await.unwrap(),
        RuntimeExitDisposition::CoordinatedShutdown
    );
}

#[tokio::test]
async fn native_cancel_and_late_admission_join_one_closure_then_atomic_fan_in() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let origin = request.invocation.clone();
    let children: Vec<_> = spawn_request_specs(&request)
        .iter()
        .map(|spec| spec.agent_id.clone())
        .collect();
    sqlx::query("CREATE TABLE closure_counts(child TEXT PRIMARY KEY, n INTEGER NOT NULL)")
        .execute(manager.db().pool())
        .await
        .unwrap();
    sqlx::query("CREATE TRIGGER count_live_closure AFTER UPDATE OF cancellation_requested_at_unix_micros ON sub_agent_runs BEGIN INSERT INTO closure_counts VALUES (NEW.child_conversation_id, 1) ON CONFLICT(child) DO UPDATE SET n = n + 1; END").execute(manager.db().pool()).await.unwrap();
    let control = Arc::clone(&request.control);
    let manager_task = issue_native_spawn(&manager, request).await;
    cancel(&mut runtime).await;
    let cancellation_entered_at = runtime.state_updated_at;
    let cancellation_deadline = runtime.deadline;
    runtime
        .native_spawn_handoff
        .as_mut()
        .unwrap()
        .request_cancel();
    manager_task.await.unwrap();
    assert_eq!(control.publication_count(), 1);
    let observation = runtime.observe_native_spawn().await;
    let event = runtime
        .native_spawn_observed(observation)
        .await
        .unwrap()
        .expect("one reconciled cancellation receipt");
    assert_eq!(runtime.state_updated_at, cancellation_entered_at);
    assert_eq!(runtime.deadline, cancellation_deadline);
    assert!(
        matches!(&event, Event::ToolAborted { tool_use_id } if *tool_use_id == origin.tool_use_id)
    );
    let persisted = manager
        .db()
        .get_conversation(&origin.parent_conversation_id)
        .await
        .unwrap()
        .state;
    assert!(
        matches!(persisted, ConvState::CancellingTool { ref pending_sub_agents, .. } if pending_sub_agents.iter().map(|member| &member.agent_id).eq(children.iter()))
    );
    for child in &children {
        assert!(!manager
            .db()
            .sub_agent_terminal_is_accepted(child)
            .await
            .unwrap());
        let claims: Option<i64> = sqlx::query_scalar("SELECT initial_dispatch_claimed_at_unix_micros FROM sub_agent_runs WHERE child_conversation_id = ?1").bind(child).fetch_one(manager.db().pool()).await.unwrap();
        assert_eq!(claims, None);
        let count: i64 = sqlx::query_scalar("SELECT n FROM closure_counts WHERE child = ?1")
            .bind(child)
            .fetch_one(manager.db().pool())
            .await
            .unwrap();
        assert_eq!(
            count, 1,
            "cancellation and dropped late response joined one transaction"
        );
    }
    runtime.process_event(event).await.unwrap();
    assert!(matches!(runtime.state, ConvState::Idle));
    assert!(runtime.native_spawn_handoff.is_none());
    assert!(runtime.llm_client.recorded_requests().is_empty());
    for child in children {
        assert!(manager
            .db()
            .sub_agent_terminal_is_accepted(&child)
            .await
            .unwrap());
        let before = manager
            .db()
            .get_messages(&origin.parent_conversation_id)
            .await
            .unwrap();
        runtime
            .process_event(Event::SubAgentResult {
                agent_id: child,
                outcome: SubAgentOutcome::Failure {
                    error: "duplicate".into(),
                    error_kind: crate::db::ErrorKind::Cancelled,
                },
            })
            .await
            .unwrap();
        assert_eq!(
            manager
                .db()
                .get_messages(&origin.parent_conversation_id)
                .await
                .unwrap()
                .len(),
            before.len()
        );
    }
}

#[tokio::test]
async fn native_lost_admission_response_reconciles_without_administrative_acceptance() {
    let (manager, mut runtime, mut request) = pending_native_spawn().await;
    let origin = request.invocation.clone();
    let (replacement, dropped) = oneshot::channel();
    drop(dropped);
    drop(std::mem::replace(&mut request.response_tx, replacement));
    manager.handle_spawn_request(request).await;
    let response_loss = runtime.observe_native_spawn().await;
    assert!(runtime
        .native_spawn_observed(response_loss)
        .await
        .unwrap()
        .is_none());
    let closure = runtime.observe_native_spawn().await;
    let completion = runtime
        .native_spawn_observed(closure)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(completion, Event::ToolComplete { ref result, .. } if result.is_error()));
    assert_eq!(
        manager
            .db()
            .owed_sub_agent_terminals(&origin.parent_conversation_id)
            .await
            .unwrap()
            .len(),
        2
    );
    runtime.process_event(completion).await.unwrap();
    assert!(manager
        .db()
        .owed_sub_agent_terminals(&origin.parent_conversation_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn native_activation_loss_is_observed_by_retained_admitted_owner() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let invocation = request.invocation.clone();
    let manager_task = tokio::spawn({
        let manager = Arc::clone(&manager);
        async move { manager.handle_spawn_request(request).await }
    });
    let response = runtime.observe_native_spawn().await;
    assert!(matches!(
        runtime.native_spawn_observed(response).await.unwrap(),
        Some(Event::SpawnAgentsComplete { .. })
    ));
    assert!(runtime
        .native_spawn_observed(NativeSpawnObservation::Admission(Ok(
            SubAgentAdmissionReceipt {
                invocation,
                outcome: SubAgentAdmissionResponse::Admitted
            }
        )))
        .await
        .unwrap()
        .is_none());
    assert!(runtime.native_spawn_activation_pending());
    runtime.native_spawn_handoff.as_mut().unwrap().phase = NativeSpawnPhase::Closing;
    manager_task.await.unwrap();
    let closure = runtime.observe_native_spawn().await;
    let completion = runtime
        .native_spawn_observed(closure)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(completion, Event::ToolComplete { ref result, .. } if result.is_error()));
    assert!(runtime.native_spawn_handoff.is_none());
    runtime.process_event(completion).await.unwrap();
    assert!(manager
        .db()
        .owed_sub_agent_terminals(&runtime.context.conversation_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn native_definite_closure_failure_is_non_resumable_and_keeps_admission() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    sqlx::query("CREATE TRIGGER reject_live_closure BEFORE UPDATE OF terminal_cause ON sub_agent_runs BEGIN SELECT RAISE(ABORT, 'known live closure failure'); END").execute(manager.db().pool()).await.unwrap();
    let manager_task = issue_native_spawn(&manager, request).await;
    cancel(&mut runtime).await;
    manager_task.await.unwrap();
    let closure = runtime.observe_native_spawn().await;
    assert!(runtime
        .native_spawn_observed(closure)
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        runtime.state,
        ConvState::Error {
            error_kind: crate::db::ErrorKind::SubAgentError,
            ..
        }
    ));
    assert!(!manager.fatal_local_authority_fence.is_closed());
    let admitted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs WHERE parent_accepted_at_unix_micros IS NULL AND terminal_at_unix_micros IS NULL").fetch_one(manager.db().pool()).await.unwrap();
    assert_eq!(admitted, 2);
    assert!(manager
        .db()
        .get_messages(&runtime.context.conversation_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn native_queued_before_consumer_cancellation_cutoff_is_not_sqlite_uncertainty() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let control = Arc::clone(&request.control);
    let mut issue_attempt = control.subscribe_issue_attempt();
    manager.spawn_tx.send(request).await.unwrap();
    cancel(&mut runtime).await;
    runtime.handle_cancelling_tool_timeout().await;
    let fenced_without_any_admission = manager
        .fatal_local_authority_fence
        .fatal_authority_loss_is_latched();
    manager.start_sub_agent_handler().await;
    assert!(
        !fenced_without_any_admission,
        "an exactly owned unissued batch can be revoked without inventing unknown SQLite authority"
    );
    assert!(matches!(runtime.state, ConvState::Idle));
    assert!(
        control.is_closed(),
        "revocation permanently closes admission for this exact native command"
    );
    phoenix_time::timer::timeout(
        Duration::from_secs(60),
        issue_attempt.wait_for(|issued| *issued == Some(false)),
    )
    .await
    .expect("queued manager reaches revoked command gate")
    .unwrap();
    assert_eq!(control.publication_count(), 1);
    let admitted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs")
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
    assert_eq!(admitted, 0);
}

#[tokio::test]
async fn native_issued_unresolved_backstop_cannot_acknowledge_or_replace_origin() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let origin = request.invocation.clone();
    assert!(request.control.try_issue());
    let _issued_write = crate::runtime::native_spawn::NativeSpawnWriteAuthority {
        owner: Some(manager.acquire_local_authority_pass().unwrap()),
    };
    cancel(&mut runtime).await;
    runtime.handle_cancelling_tool_timeout().await;
    assert!(runtime
        .native_spawn_handoff
        .as_ref()
        .is_some_and(|owner| owner.invocation == origin));
    assert!(matches!(runtime.state, ConvState::CancellingTool { .. }));
    assert!(manager.fatal_local_authority_fence.is_closed());
    assert!(manager
        .db()
        .get_messages(&origin.parent_conversation_id)
        .await
        .unwrap()
        .is_empty());
    drop(request);
}

#[tokio::test]
async fn native_membership_write_failure_cannot_publish_reconciled_or_accept_children() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let manager_task = issue_native_spawn(&manager, request).await;
    cancel(&mut runtime).await;
    manager_task.await.unwrap();
    sqlx::query("CREATE TRIGGER reject_native_membership BEFORE UPDATE OF state ON conversations WHEN json_array_length(json_extract(NEW.state, '$.pending_sub_agents')) > 0 BEGIN SELECT RAISE(ABORT, 'known native membership failure'); END").execute(manager.db().pool()).await.unwrap();
    let closure = runtime.observe_native_spawn().await;
    assert!(runtime
        .native_spawn_observed(closure)
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        runtime.state,
        ConvState::Error {
            error_kind: crate::db::ErrorKind::SubAgentError,
            ..
        }
    ));
    assert!(!manager.fatal_local_authority_fence.is_closed());
    assert_eq!(
        manager
            .db()
            .owed_sub_agent_terminals(&runtime.context.conversation_id)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(runtime.sub_agent_result_buffer.is_empty());
    assert!(runtime.llm_client.recorded_requests().is_empty());
    assert!(manager
        .db()
        .get_messages(&runtime.context.conversation_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn native_unclassified_receipt_closes_shared_fence_even_after_origin_replacement() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let origin = request.invocation.clone();
    runtime.state = ConvState::Idle;
    let result = runtime
        .native_spawn_observed(NativeSpawnObservation::Closure(Ok(
            NativeSpawnClosureReceipt {
                invocation: origin,
                evidence: NativeSpawnTerminalEvidence::Unclassified,
            },
        )))
        .await;
    assert!(result.is_err());
    assert!(manager.fatal_local_authority_fence.is_closed());
    assert!(runtime.llm_client.recorded_requests().is_empty());
    drop(request);
}

#[tokio::test]
async fn native_missing_prewrite_owner_uses_affirmative_no_command_proof() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    drop(request);
    cancel(&mut runtime).await;
    let observation = runtime.observe_native_spawn().await;
    let event = runtime
        .native_spawn_observed(observation)
        .await
        .unwrap()
        .expect("exact unissued owner proves no admission");
    runtime.process_event(event).await.unwrap();
    assert!(matches!(runtime.state, ConvState::Idle));
    assert!(!manager.fatal_local_authority_fence.is_closed());
    let admitted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs")
        .fetch_one(manager.db().pool())
        .await
        .unwrap();
    assert_eq!(admitted, 0);
}

#[tokio::test]
async fn native_postcommit_activation_receiver_loss_stops_effect_tail_without_fencing() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let mut lifecycle =
        crate::runtime::native_spawn::NativeSpawnLifecycleOwner::new(Arc::clone(&request.control));
    manager
        .admit_sub_agent_batch(
            &request.invocation.batch_id,
            spawn_request_specs(&request),
            &request.invocation.parent_conversation_id,
            request.parent_scope.clone(),
            request.parallel_work_qualified,
            &mut lifecycle,
        )
        .await
        .unwrap();
    let next = ToolCall::new(
        "later",
        ToolInput::from(crate::tools::BashToolInput::run("true")),
    );
    if let ConvState::ToolExecuting {
        remaining_tools,
        assistant_message,
        ..
    } = &mut runtime.state
    {
        remaining_tools.push(next.clone());
        assistant_message.content.push(ContentBlock::tool_use(
            "later",
            next.name(),
            next.input.to_value(),
        ));
    }
    manager
        .db()
        .update_conversation_state(&runtime.context.conversation_id, &runtime.state)
        .await
        .unwrap();
    request
        .response_tx
        .send(SubAgentAdmissionReceipt {
            invocation: request.invocation.clone(),
            outcome: SubAgentAdmissionResponse::Admitted,
        })
        .unwrap();
    drop(request.activation_rx);
    let response = runtime.observe_native_spawn().await;
    let event = runtime
        .native_spawn_observed(response)
        .await
        .unwrap()
        .unwrap();
    runtime.process_event(event).await.unwrap();
    assert!(matches!(
        runtime.state,
        ConvState::Error {
            error_kind: crate::db::ErrorKind::SubAgentError,
            ..
        }
    ));
    assert!(!manager.fatal_local_authority_fence.is_closed());
    assert!(runtime.tool_executor.recorded_executions().is_empty());
    assert!(runtime.llm_client.recorded_requests().is_empty());
    assert!(runtime
        .native_spawn_handoff
        .as_ref()
        .is_some_and(|handoff| handoff.invocation == request.invocation));
    let accepted: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs WHERE parent_accepted_at_unix_micros IS NOT NULL OR initial_dispatch_claimed_at_unix_micros IS NOT NULL").fetch_one(manager.db().pool()).await.unwrap();
    assert_eq!(accepted, 0);
    assert!(request.control.publish(NativeSpawnTerminalEvidence::Failed(
        "activation owner was lost after classified admission".into()
    )));
    let missing_receipt = runtime.observe_native_spawn().await;
    assert!(runtime
        .native_spawn_observed(missing_receipt)
        .await
        .unwrap()
        .is_none());
    assert!(!manager.fatal_local_authority_fence.is_closed());
}

#[tokio::test]
async fn native_replaced_admitted_origin_cannot_release_transferred_activation() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let manager_task = tokio::spawn({
        let manager = Arc::clone(&manager);
        async move { manager.handle_spawn_request(request).await }
    });
    let response = runtime.observe_native_spawn().await;
    assert!(matches!(
        runtime.native_spawn_observed(response).await.unwrap(),
        Some(Event::SpawnAgentsComplete { .. })
    ));
    let members = runtime
        .native_spawn_handoff
        .as_ref()
        .unwrap()
        .members
        .clone();
    if let ConvState::ToolExecuting {
        assistant_message,
        pending_sub_agents,
        ..
    } = &mut runtime.state
    {
        assistant_message.message_id = "successor-assistant".into();
        *pending_sub_agents = members;
    }
    let successor = runtime.state.clone();
    let mut authority = runtime.admit_authoritative_effect().unwrap();
    runtime
        .persist_state_effect(false, &mut authority)
        .await
        .unwrap();
    assert_eq!(runtime.state, successor);
    manager_task.await.unwrap();
    assert_eq!(manager.db().owed_sub_agent_terminals(&runtime.context.conversation_id).await.unwrap().len(), 2, "replaced native origin must withhold activation even when a successor persists the same pending children");
    assert!(!manager.fatal_local_authority_fence.is_closed());
}

#[tokio::test]
async fn native_malformed_current_payload_is_known_non_resumable_failure() {
    let (_, old_runtime, old_request) = pending_native_spawn().await;
    let old_invocation = old_request.invocation.clone();
    drop(old_request);
    drop(old_runtime);
    let (manager, mut runtime, mut request) = pending_native_spawn().await;
    assert_ne!(old_invocation, request.invocation);
    let old_receipt = NativeSpawnObservation::Admission(Ok(SubAgentAdmissionReceipt {
        invocation: old_invocation,
        outcome: SubAgentAdmissionResponse::Admitted,
    }));
    assert!(runtime
        .native_spawn_observed(old_receipt)
        .await
        .unwrap()
        .is_none());
    assert!(matches!(
        runtime.state,
        ConvState::Error {
            error_kind: crate::db::ErrorKind::SubAgentError,
            ..
        }
    ));
    assert!(runtime.native_spawn_handoff.is_none());
    assert!(matches!(
        request.activation_rx.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    ));
    assert!(!manager.fatal_local_authority_fence.is_closed());
}

#[tokio::test]
async fn native_abnormal_replaced_origin_withholds_activation_without_fencing() {
    let (manager, mut runtime, request) = pending_native_spawn().await;
    let manager_task = tokio::spawn({
        let manager = Arc::clone(&manager);
        async move { manager.handle_spawn_request(request).await }
    });
    let response = runtime.observe_native_spawn().await;
    if let ConvState::ToolExecuting {
        assistant_message, ..
    } = &mut runtime.state
    {
        assistant_message.message_id = "successor-assistant".into();
    }
    let successor = runtime.state.clone();
    assert!(runtime
        .native_spawn_observed(response)
        .await
        .unwrap()
        .is_none());
    manager_task.await.unwrap();
    assert_eq!(runtime.state, successor);
    assert!(!manager.fatal_local_authority_fence.is_closed());
    let claims: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs WHERE initial_dispatch_claimed_at_unix_micros IS NOT NULL OR parent_accepted_at_unix_micros IS NOT NULL").fetch_one(manager.db().pool()).await.unwrap();
    assert_eq!(claims, 0);
}

fn spawn_request_specs(
    request: &crate::runtime::SubAgentSpawnRequest,
) -> &[phoenix_core::domain::sm_state::SubAgentSpec] {
    match &request.kind {
        crate::runtime::SubAgentAdmissionKind::Spawn(specs) => specs,
        crate::runtime::SubAgentAdmissionKind::Continue(_) => panic!("expected spawn request"),
    }
}

const LEGACY_NO_REPORT_TEXT: &str = "Sub-agent exceeded turn limit with no terminal output";

#[derive(Clone, Copy)]
enum ContinuationTestEnding {
    Completed,
    BudgetReport,
    CancellationCutoff,
}

struct ContinuationLlm {
    requests: std::sync::Mutex<Vec<phoenix_llm::LlmRequest>>,
    ending: ContinuationTestEnding,
    cutoff_model_started: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for ContinuationLlm {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        if matches!(self.ending, ContinuationTestEnding::CancellationCutoff) {
            self.cutoff_model_started.notify_one();
            return std::future::pending().await;
        }
        let mut requests = self.requests.lock().unwrap();
        requests.push(request.clone());
        let tool = if matches!(self.ending, ContinuationTestEnding::BudgetReport) {
            if requests.len() == 1 {
                ContentBlock::tool_use(
                    "child-think",
                    "think",
                    serde_json::json!({"thoughts": "Verify what is left"}),
                )
            } else {
                ContentBlock::tool_use(
                    "child-partial",
                    "submit_partial",
                    serde_json::json!({"report": LEGACY_NO_REPORT_TEXT}),
                )
            }
        } else {
            ContentBlock::tool_use(
                "child-submit",
                "submit_result",
                serde_json::json!({"result": "follow-up verified"}),
            )
        };
        Ok(phoenix_llm::LlmResponse {
            content: vec![tool],
            provider_replay: None,
            end_turn: true,
            usage: phoenix_llm::Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        })
    }

    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

#[tokio::test]
async fn continued_child_uses_original_transcript_and_answers_the_exact_call() {
    check_child_continuation(ContinuationTestEnding::Completed, 0).await;
    check_child_continuation(ContinuationTestEnding::BudgetReport, 0).await;
}

#[tokio::test]
async fn successor_parent_receives_continuation_after_repeated_handoffs() {
    check_child_continuation(ContinuationTestEnding::Completed, 2).await;
    check_child_continuation(ContinuationTestEnding::BudgetReport, 2).await;
}

#[tokio::test]
async fn continued_coordinator_child_cutoff_joins_run_controller_before_acceptance() {
    check_child_continuation(ContinuationTestEnding::CancellationCutoff, 0).await;
    check_child_continuation(ContinuationTestEnding::CancellationCutoff, 1).await;
}

#[allow(clippy::too_many_lines)]
async fn check_child_continuation(ending: ContinuationTestEnding, handoffs: u32) {
    use crate::runtime::SubAgentAdmissionKind;
    use phoenix_core::domain::sm_state::{ContinueSubagentInput, SubAgentSpec};

    let explicit_completion = matches!(ending, ContinuationTestEnding::BudgetReport);
    let llm = Arc::new(ContinuationLlm {
        requests: std::sync::Mutex::new(Vec::new()),
        ending,
        cutoff_model_started: tokio::sync::Notify::new(),
    });
    let registry = Arc::new(ModelRegistry::for_test_with_sonnet(llm.clone()));
    let db = crate::db::Database::open_in_memory().await.unwrap();
    let manager = Arc::new(RuntimeManager::new(
        db.clone(),
        registry.clone(),
        crate::platform::PlatformCapability::None {
            details: "test".into(),
        },
        Arc::new(crate::tools::mcp::McpClientManager::new()),
        None,
    ));
    let parent = db
        .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
        .await
        .unwrap();
    let child_id = uuid::Uuid::new_v4().to_string();
    let spec = SubAgentSpec {
        agent_id: child_id.clone(),
        task: "Original child assignment".into(),
        environment: ConversationExecutionEnvironment::NoFilesystem,
        timeout: Duration::from_secs(60),
        mode: SubAgentMode::Explore,
        model_id: "claude-sonnet-5-5".into(),
        connection: "anthropic".into(),
        effort: None,
        max_turns: 1,
        agent_name: None,
        persona: None,
    };
    let mut owner = crate::runtime::native_spawn::NativeSpawnLifecycleOwner::new(
        NativeSpawnControl::test_for_batch(&parent.id, "original-batch"),
    );
    manager
        .admit_sub_agent_batch(
            "original-batch",
            &[spec],
            &parent.id,
            None,
            false,
            &mut owner,
        )
        .await
        .unwrap();
    let (prior_state, prior_cause, prior_outcome) = if explicit_completion {
        db.add_message(
            "original-submission",
            &child_id,
            &crate::db::MessageContent::Agent(vec![ContentBlock::tool_use(
                "original-submission-call",
                "submit_result",
                serde_json::json!({"result": "original done"}),
            )]),
            None,
            None,
        )
        .await
        .unwrap();
        (
            ConvState::Completed {
                result: "original done".into(),
            },
            phoenix_db::SubAgentTerminalCause::SubmitResult,
            SubAgentOutcome::Success {
                result: "original done".into(),
            },
        )
    } else {
        (
            ConvState::Failed {
                error: String::new(),
                error_kind: crate::db::ErrorKind::TurnLimitExhausted,
            },
            phoenix_db::SubAgentTerminalCause::TurnLimit,
            SubAgentOutcome::BudgetExhausted { report: None },
        )
    };
    let now = phoenix_time::utc_now();
    let next_sequence = db.get_last_sequence_id(&child_id).await.unwrap() + 1;
    assert!(matches!(
        db.record_sub_agent_terminal_with_receipt(
            &child_id,
            &prior_state,
            now,
            prior_cause,
            now,
            &|| next_sequence,
        )
        .await,
        phoenix_db::workflow::LocalAuthorityResult::DurableFactEstablished(Ok(_))
    ));
    db.accept_sub_agent_terminal(&child_id, now).await.unwrap();
    let spawning_parent_id = parent.id.clone();
    let mut parent = parent;
    for _ in 0..handoffs {
        db.update_conversation_state(
            &parent.id,
            &ConvState::ContextExhausted {
                summary: "Parent context handoff".into(),
            },
        )
        .await
        .unwrap();
        let crate::db::ContinueOutcome::Created(successor) =
            db.continue_conversation(&parent.id).await.unwrap()
        else {
            panic!("the parent should gain a successor");
        };
        assert_eq!(
            successor.product_conversation_id,
            parent.product_conversation_id
        );
        parent = successor;
    }

    let tool = ToolCall::new(
        "follow-up",
        ToolInput::ContinueSubagent(ContinueSubagentInput {
            child_id: child_id.clone(),
            after_run_id: child_id.clone(),
            additional_turns: if explicit_completion { 1 } else { 15 },
            instruction: Some("Verify what is left".into()),
        }),
    );
    let state = ConvState::ToolExecuting {
        current_tool: tool.clone(),
        remaining_tools: vec![],
        completed_results: vec![],
        pending_sub_agents: vec![],
        assistant_message: AssistantMessage::new(
            "follow-up-source".into(),
            vec![ContentBlock::tool_use(
                &tool.id,
                tool.name(),
                tool.input.to_value(),
            )],
            None,
            None,
        ),
    };
    db.update_conversation_state(&parent.id, &state)
        .await
        .unwrap();
    let mut outcomes = manager
        .inject_handle_with_event_capture_for_test(&parent.id, state.clone())
        .await;
    let mut context = ConvContext::coordinator(
        &parent.id,
        "claude-sonnet-5-5",
        200_000,
        16_384,
        Some("anthropic".into()),
    );
    context.profile = phoenix_core::domain::sm_state::RuntimeProfile::Ember;
    let (event_tx, event_rx) = mpsc::channel(32);
    let (spawn_tx, mut spawn_rx) = mpsc::channel(1);
    let (cancel_tx, _) = mpsc::channel(1);
    let mut parent_runtime = ConversationRuntime::new(
        context.clone(),
        state,
        DatabaseStorage::new(db.clone()),
        Arc::new(MockLlmClient::new("claude-sonnet-5-5")),
        Arc::new(MockToolExecutor::new()),
        Arc::new(BrowserSessionManager::default()),
        Arc::clone(&manager.bash_handles),
        Arc::new(crate::tools::TmuxRegistry::new()),
        registry,
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx,
        SseBroadcaster::new(128, 0),
    )
    .with_spawn_channels(spawn_tx, cancel_tx);
    let ToolInput::ContinueSubagent(input) = tool.input.clone() else {
        unreachable!()
    };
    assert!(parent_runtime
        .enqueue_sub_agent_admission(
            &tool,
            &context,
            "follow-up-source",
            SubAgentAdmissionKind::Continue(input),
            vec![],
            false,
        )
        .unwrap()
        .is_none());
    let request = spawn_rx.try_recv().unwrap();
    let run_id = request.invocation.batch_id.clone();
    let manager_task = issue_native_spawn(&manager, request).await;
    let observation = parent_runtime.observe_native_spawn().await;
    let admitted = parent_runtime
        .native_spawn_observed(observation)
        .await
        .unwrap()
        .unwrap();
    parent_runtime.process_event(admitted).await.unwrap();
    manager_task.await.unwrap();
    assert_eq!(
        db.sub_agent_parent_conversation_id(&run_id).await.unwrap(),
        parent.id
    );
    assert_eq!(
        db.get_conversation(&child_id)
            .await
            .unwrap()
            .parent_conversation_id
            .as_deref(),
        Some(spawning_parent_id.as_str())
    );
    if matches!(ending, ContinuationTestEnding::CancellationCutoff) {
        phoenix_time::timer::timeout(Duration::from_secs(20), llm.cutoff_model_started.notified())
            .await
            .unwrap();
        assert_continuation_cutoff_joins_controller(&mut parent_runtime, &db, &run_id).await;
        return;
    }
    let terminal = phoenix_time::timer::timeout(Duration::from_secs(20), outcomes.recv())
        .await
        .unwrap()
        .unwrap();
    let (expected_outcome, expected_text) = if explicit_completion {
        (
            SubAgentOutcome::BudgetExhausted {
                report: Some(LEGACY_NO_REPORT_TEXT.into()),
            },
            LEGACY_NO_REPORT_TEXT,
        )
    } else {
        (
            SubAgentOutcome::Success {
                result: "follow-up verified".into(),
            },
            "follow-up verified",
        )
    };
    assert!(
        matches!(&terminal, Event::SubAgentResult { agent_id, outcome }
        if agent_id == &run_id && outcome == &expected_outcome)
    );
    parent_runtime.process_event(terminal).await.unwrap();
    if handoffs > 0 {
        assert!(manager.try_get_handle(&spawning_parent_id).await.is_none());
    }

    assert_ne!(run_id, child_id);
    assert!(db.sub_agent_terminal_is_accepted(&run_id).await.unwrap());
    assert_eq!(
        db.sub_agent_terminal_outcome_for_run(&child_id)
            .await
            .unwrap(),
        Some(prior_outcome)
    );
    assert_eq!(
        db.sub_agent_terminal_outcome_for_run(&run_id)
            .await
            .unwrap(),
        Some(expected_outcome)
    );
    {
        let requests = llm.requests.lock().unwrap();
        assert_eq!(requests.len(), if explicit_completion { 2 } else { 1 });
        assert!(!requests[0].tool_availability.is_callable("submit_partial"));
        if explicit_completion {
            assert!(requests[1].tool_availability.is_callable("submit_partial"));
        }
        let model_context = format!("{:?}", requests[0].messages);
        assert!(model_context.contains("Original child assignment"));
        assert!(model_context.contains("Verify what is left"));
    }
    let messages = db.get_messages(&parent.id).await.unwrap();
    let answer_id = phoenix_core::domain::tool_result_identity::tool_result_message_id(
        "follow-up-source",
        &tool.id,
    );
    assert!(messages
        .iter()
        .any(|message| message.message_id == answer_id
            && format!("{:?}", message.content).contains(expected_text)));
}

async fn assert_continuation_cutoff_joins_controller(
    parent: &mut TestRuntime,
    db: &crate::db::Database,
    run_id: &str,
) {
    use phoenix_core::work_scope::{ResourceScopeKey, WorkScopeId};

    let registry = Arc::clone(&parent.bash_handles);
    let owner = ResourceScopeKey::Work(WorkScopeId::new());
    let controller = ResourceScopeKey::Unattached(run_id.to_owned());
    let lease = registry
        .reserve_spawn_for_controller(&owner, &controller)
        .await
        .unwrap();
    parent
        .process_event(Event::UserCancel {
            reason: None,
            cause: crate::state_machine::event::CancelCause::UserRequested,
        })
        .await
        .unwrap();

    let observe_closed_controller = async {
        loop {
            match registry
                .reserve_spawn_for_controller(&owner, &controller)
                .await
            {
                Ok(_) => tokio::task::yield_now().await,
                Err(crate::tools::BashHandleError::SpawnFenced) => break,
                Err(error) => panic!("unexpected controller admission error: {error}"),
            }
        }
        assert!(!db.sub_agent_terminal_is_accepted(run_id).await.unwrap());
        drop(lease);
    };
    phoenix_time::timer::timeout(Duration::from_secs(10), async {
        tokio::join!(
            parent.settle_continuation_cancellation_cutoff(run_id.to_owned()),
            observe_closed_controller
        );
    })
    .await
    .expect("parent cutoff must close and join the exact run controller");
    assert!(db.sub_agent_terminal_is_accepted(run_id).await.unwrap());
    assert!(registry.reserve_spawn(&owner).await.is_ok());
}

struct ResearchPromptCapture {
    requests: std::sync::Mutex<Vec<phoenix_llm::LlmRequest>>,
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for ResearchPromptCapture {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        let turn = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.clone());
            requests.len()
        };
        Ok(phoenix_llm::LlmResponse::non_streaming(
            vec![ContentBlock::tool_use(
                format!("submit-research-result-{turn}"),
                "submit_result",
                serde_json::json!({"result": "Research complete."}),
            )],
            false,
            phoenix_llm::Usage::default(),
        ))
    }

    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

async fn research_inspection_parent(
    manager: &Arc<RuntimeManager>,
    parent_id: &str,
    tool: &ToolCall,
    assistant_id: &str,
    agent_config: phoenix_agents::AgentConfig,
) -> (
    TestRuntime,
    mpsc::Receiver<SubAgentSpawnRequest>,
    mpsc::Receiver<Event>,
) {
    research_parent_with_executor(
        manager,
        parent_id,
        tool,
        assistant_id,
        agent_config,
        Arc::new(MockToolExecutor::new()),
    )
    .await
}

async fn research_parent_with_executor<T: crate::runtime::traits::ToolExecutor + 'static>(
    manager: &Arc<RuntimeManager>,
    parent_id: &str,
    tool: &ToolCall,
    assistant_id: &str,
    agent_config: phoenix_agents::AgentConfig,
    executor: T,
) -> (
    ConversationRuntime<DatabaseStorage, Arc<MockLlmClient>, T>,
    mpsc::Receiver<SubAgentSpawnRequest>,
    mpsc::Receiver<Event>,
) {
    let state = ConvState::ToolExecuting {
        current_tool: tool.clone(),
        remaining_tools: vec![],
        completed_results: vec![],
        pending_sub_agents: vec![],
        assistant_message: AssistantMessage::new(
            assistant_id.into(),
            vec![ContentBlock::tool_use(
                &tool.id,
                tool.name(),
                tool.input.to_value(),
            )],
            None,
            None,
        ),
    };
    manager
        .db()
        .update_conversation_state(parent_id, &state)
        .await
        .unwrap();
    let outcomes = manager
        .inject_handle_with_event_capture_for_test(parent_id, state.clone())
        .await;
    let mut context = ConvContext::coordinator(
        parent_id,
        "claude-sonnet-5-5",
        200_000,
        16_384,
        Some("anthropic".into()),
    );
    context.resource_scope = crate::work_scope::ResourceScopeKey::Work(
        manager
            .db()
            .get_conversation(parent_id)
            .await
            .unwrap()
            .attached_work_scope_id
            .unwrap(),
    );
    let (event_tx, event_rx) = mpsc::channel(32);
    let (spawn_tx, spawn_rx) = mpsc::channel(1);
    let (cancel_tx, _) = mpsc::channel(1);
    let runtime = ConversationRuntime::new(
        context,
        state,
        DatabaseStorage::new(manager.db().clone()),
        Arc::new(MockLlmClient::new("claude-sonnet-5-5")),
        executor,
        Arc::new(BrowserSessionManager::default()),
        Arc::clone(&manager.bash_handles),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::clone(&manager.llm_registry),
        crate::terminal::ActiveTerminals::new(),
        event_rx,
        event_tx,
        SseBroadcaster::new(128, 0),
    )
    .with_agent_config(agent_config)
    .with_spawn_channels(spawn_tx, cancel_tx);
    (runtime, spawn_rx, outcomes)
}

type JourneyRuntime = ConversationRuntime<
    DatabaseStorage,
    Arc<MockLlmClient>,
    crate::runtime::traits::ToolRegistryExecutor,
>;

async fn journey_parent_executor(
    manager: &Arc<RuntimeManager>,
    parent: &crate::db::Conversation,
    authority: crate::work_scope::ResourceAuthority,
) -> crate::runtime::traits::ToolRegistryExecutor {
    let global_read = crate::api::global_read::GlobalReadService::new(
        manager.db().clone(),
        manager.message_retriever.clone(),
    );
    let send_chat = Arc::new(crate::send_chat_service::SendChatApplicationService::new(
        manager.db().clone(),
        Arc::clone(manager),
    ));
    let writing_tools = crate::coordinator_tools::writing_tools(global_read, send_chat);
    let objective = manager
        .db()
        .get_approved_task_objective(&parent.id)
        .await
        .unwrap();
    let (registry, _) = crate::runtime::ordinary_parent_registry(
        &parent.conv_mode,
        authority,
        objective.as_ref(),
        vec![],
        writing_tools,
        "tasks",
        crate::tools::ExploreToolPolicy::from_platform(&manager.platform),
    )
    .unwrap();
    crate::runtime::traits::ToolRegistryExecutor::builtin_only(registry, Arc::from([]))
}

async fn dispatch_selected_native_tool(
    manager: &RuntimeManager,
    runtime: &mut JourneyRuntime,
    tool: &ToolCall,
) {
    use phoenix_core::domain::tool_discovery::ToolDiscoveryMode;

    let (_, definitions) = runtime
        .prepare_overhead_for_surface(OrdinaryRequestPurpose::Live, LlmToolSurface::Full)
        .await
        .unwrap();
    assert!(definitions
        .iter()
        .any(|definition| definition.name == "spawn_agents"));
    assert!(definitions
        .iter()
        .any(|definition| definition.name == "continue_subagent"));
    let callable = LlmToolSurface::Full
        .callable_tools(definitions.clone())
        .into_iter()
        .map(|definition| definition.name)
        .collect();
    manager
        .db()
        .prepare_tool_availability(
            &runtime.context.conversation_id,
            "anthropic",
            None,
            &definitions,
            &callable,
            &[],
            &[],
            ToolDiscoveryMode::Eager,
        )
        .await
        .unwrap();
    assert!(runtime.begin_tool_preparation(tool).unwrap().is_none());
    let observed = runtime
        .serial_dispatch_mut()
        .preparation
        .as_mut()
        .unwrap()
        .observe()
        .await;
    let result = runtime.accept_tool_preparation(observed).unwrap();
    assert!(result.is_none(), "native selection rejected: {result:?}");
}

struct OrdinarySkillJourney {
    requests: std::sync::Mutex<Vec<phoenix_llm::LlmRequest>>,
    grace_started: tokio::sync::Notify,
    release_grace: tokio::sync::Notify,
}

async fn journey_effect_counts(manager: &RuntimeManager) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM sub_agent_runs),
                (SELECT COUNT(*) FROM sub_agent_batches),
                (SELECT COUNT(*) FROM messages),
                (SELECT COUNT(*) FROM messages WHERE message_id LIKE 'sub-agent-continuation:%')",
    )
    .fetch_one(manager.db().pool())
    .await
    .unwrap()
}

async fn replay_ordinary_continuation(
    manager: &Arc<RuntimeManager>,
    parent: &crate::db::Conversation,
    context: ConvContext,
    followup: &ToolCall,
    invocation: &phoenix_db::SubAgentSpawnInvocation,
    capture: &OrdinarySkillJourney,
) {
    let before = journey_effect_counts(manager).await;
    let request_count = capture.requests.lock().unwrap().len();
    let executor = journey_parent_executor(manager, parent, context.resource_authority).await;
    let (mut caller, mut requests, mut outcomes) = research_parent_with_executor(
        manager,
        &parent.id,
        followup,
        &invocation.assistant_message_id,
        phoenix_agents::AgentConfig::default(),
        executor,
    )
    .await;
    caller.context = context;
    dispatch_selected_native_tool(manager, &mut caller, followup).await;
    let replay = requests.try_recv().unwrap();
    assert_eq!(
        replay.invocation.parent_conversation_id,
        invocation.parent_conversation_id
    );
    assert_eq!(
        replay.invocation.assistant_message_id,
        invocation.assistant_message_id
    );
    assert_eq!(replay.invocation.tool_use_id, invocation.tool_use_id);
    assert_eq!(replay.invocation.batch_id, invocation.batch_id);
    manager.handle_spawn_request(replay).await;
    let observed = caller.observe_native_spawn().await;
    let event = caller
        .native_spawn_observed(observed)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(event, Event::ToolComplete { ref result, .. }
        if !result.is_error() && result.output().contains("verified")),
        "{event:?}"
    );
    assert!(matches!(
        requests.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(matches!(
        outcomes.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(journey_effect_counts(manager).await, before);
    assert_eq!(capture.requests.lock().unwrap().len(), request_count);
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for OrdinarySkillJourney {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        let number = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.clone());
            requests.len()
        };
        let call = match number {
            1 => ContentBlock::tool_use(
                "skill-call",
                "skill",
                serde_json::json!({"skill_name": "journey-fixture", "args": "example"}),
            ),
            2 => {
                self.grace_started.notify_one();
                phoenix_time::timer::timeout(
                    Duration::from_secs(30),
                    self.release_grace.notified(),
                )
                .await
                .expect("test released the grace response");
                ContentBlock::tool_use(
                    "partial-call",
                    "submit_partial",
                    serde_json::json!({"report": "paused"}),
                )
            }
            3 => ContentBlock::tool_use(
                "continued-skill-call",
                "skill",
                serde_json::json!({"skill_name": "journey-fixture", "args": "again"}),
            ),
            4 => ContentBlock::tool_use(
                "patch-call",
                "patch",
                serde_json::json!({
                    "path": "journey-effect.txt",
                    "patches": [{"operation": "overwrite", "newText": "work effect"}],
                }),
            ),
            5 => ContentBlock::tool_use(
                "done-call",
                "submit_result",
                serde_json::json!({"result": "verified"}),
            ),
            _ => panic!("unexpected child request {number}"),
        };
        Ok(phoenix_llm::LlmResponse::non_streaming(
            vec![call],
            false,
            phoenix_llm::Usage::default(),
        ))
    }

    fn model_id(&self) -> &'static str {
        "claude-sonnet-5-5"
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn ordinary_spawn_skill_grace_and_continue_use_durable_authority() {
    use crate::work_scope::ResourceAuthority;
    use futures::FutureExt as _;
    use phoenix_core::domain::sm_state::ContinueSubagentInput;
    use tower::ServiceExt as _;

    for (mode, direct) in [
        (SubAgentMode::Work, true),
        (SubAgentMode::Explore, false),
        (SubAgentMode::Work, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let child_dir = if direct { outside.path() } else { root.path() }.join("child");
        std::fs::create_dir_all(&child_dir).unwrap();
        let child_dir = child_dir.canonicalize().unwrap();
        let parent_skill = root.path().join(".agents/skills/journey/SKILL.md");
        std::fs::create_dir_all(parent_skill.parent().unwrap()).unwrap();
        std::fs::write(
            &parent_skill,
            "---\nname: journey-fixture\ndescription: parent metadata\n---\nparent body $ARGUMENTS",
        )
        .unwrap();
        let skill = child_dir.join(".agents/skills/journey/SKILL.md");
        std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
        std::fs::write(&skill, "---\nname: journey-fixture\ndescription: original child metadata\n---\noriginal child body $ARGUMENTS").unwrap();
        let capture = Arc::new(OrdinarySkillJourney {
            requests: std::sync::Mutex::new(Vec::new()),
            grace_started: tokio::sync::Notify::new(),
            release_grace: tokio::sync::Notify::new(),
        });
        let db = crate::db::Database::open_in_memory().await.unwrap();
        let parent_mode = match (mode, direct) {
            (_, true) => crate::db::ConvMode::Direct,
            (SubAgentMode::Explore, false) => crate::db::ConvMode::Explore {
                worktree_path: None,
                next_taskmd_id_hint: None,
            },
            (SubAgentMode::Work, false) => crate::db::ConvMode::Explore {
                worktree_path: Some(
                    phoenix_core::domain::db_schema::NonEmptyString::new(
                        root.path().to_str().unwrap(),
                    )
                    .unwrap(),
                ),
                next_taskmd_id_hint: None,
            },
        };
        let parent = db
            .create_conversation_with_project(
                "ordinary-journey-parent",
                "parent",
                root.path().to_str().unwrap(),
                true,
                None,
                Some("claude-sonnet-5-5"),
                None,
                &parent_mode,
                None,
                None,
                None,
                phoenix_core::llm_language::LlmLanguage::default(),
                None,
            )
            .await
            .unwrap();
        if mode == SubAgentMode::Work && !direct {
            db.persist_approved_task_authority(
                &parent.id,
                &crate::resource_authority::tests::approval(),
            )
            .await
            .unwrap();
        }
        let mut app =
            crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
                db,
                capture.clone(),
            );
        let password_text = "ordinary-journey-password";
        app.password = Some(
            phoenix_core::domain::instance_identity::OwnerPassword::parse(password_text.into())
                .unwrap(),
        );
        let manager = Arc::clone(&app.runtime);
        let mut spawned_child = None;
        let result = Box::pin(std::panic::AssertUnwindSafe(async {
        Box::pin(phoenix_time::timer::timeout(Duration::from_secs(120), async {
        let scope = parent.attached_work_scope_id.clone().unwrap();
        let resolved = crate::resource_authority::resolve_resource_authority(manager.db(), &parent)
            .await.unwrap();
        let authority = resolved.authority;
        let worktree = resolved.worktree_path().map(std::path::PathBuf::from);
        assert_eq!(worktree.as_ref().map(|path| path.canonicalize().unwrap()),
            if mode == SubAgentMode::Work && !direct { Some(root.path().canonicalize().unwrap()) } else { None });
        assert_eq!(
            authority,
            if mode == SubAgentMode::Work {
                ResourceAuthority::Work
            } else {
                ResourceAuthority::Restricted
            }
        );
        let spawn = ToolCall::new(
            "ordinary-spawn",
            ToolInput::SpawnAgents(SpawnAgentsInput {
                tasks: vec![SubAgentTask {
                    task: "Read the skill".into(),
                    cwd: Some(if direct { child_dir.to_string_lossy().into_owned() } else { "child".into() }),
                    mode: Some(mode),
                    execution: None,
                    max_turns: Some(1),
                    agent_type: None,
                }],
            }),
        );
        let (mut caller, mut spawn_rx, mut outcomes) = research_parent_with_executor(
            &manager,
            &parent.id,
            &spawn,
            "ordinary-spawn-assistant",
            phoenix_agents::AgentConfig::default(),
            journey_parent_executor(&manager, &parent, authority).await,
        )
        .await;
        let mut context = ConvContext::new(
            &parent.id,
            root.path().into(),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        context.resource_scope = resolved.scope.clone();
        context.resource_authority = authority;
        context.work_scope_worktree = worktree.clone();
        context.mode_context = Some(crate::runtime::conv_mode_to_context(&parent_mode));
        caller.context = context;
        if mode == SubAgentMode::Explore {
            let rejected = ToolCall::new(
                "write-rejected",
                ToolInput::SpawnAgents(SpawnAgentsInput {
                    tasks: vec![SubAgentTask {
                        task: "write".into(),
                        cwd: None,
                        mode: Some(SubAgentMode::Work),
                        execution: None,
                        max_turns: Some(1),
                        agent_type: None,
                    }],
                }),
            );
            assert!(
                matches!(caller.start_spawn_agents_tool_from_selection(&rejected, &caller.context.clone(), "ordinary-spawn-assistant").unwrap(), Some(Event::ToolComplete { ref result, .. }) if result.is_error())
            );
            assert!(matches!(spawn_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sub_agent_runs")
                .fetch_one(manager.db().pool()).await.unwrap();
            assert_eq!(runs, 0);
        }
        if mode == SubAgentMode::Work && !direct {
            let escaped = ToolCall::new(
                "outside-rejected",
                ToolInput::SpawnAgents(SpawnAgentsInput { tasks: vec![SubAgentTask {
                    task: "outside".into(), cwd: Some(outside.path().to_string_lossy().into_owned()),
                    mode: Some(SubAgentMode::Work), execution: None, max_turns: Some(1), agent_type: None,
                }] }),
            );
            assert!(matches!(caller.start_spawn_agents_tool_from_selection(&escaped, &caller.context.clone(), "ordinary-spawn-assistant").unwrap(),
                Some(Event::ToolComplete { ref result, .. }) if result.is_error() && result.output().contains("must be inside the parent's worktree")));
            assert!(matches!(spawn_rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        }
        dispatch_selected_native_tool(&manager, &mut caller, &spawn).await;
        let request = spawn_rx.try_recv().unwrap();
        assert_eq!(spawn_request_specs(&request)[0].timeout, Duration::from_mins(20));
        let child_id = spawn_request_specs(&request)[0].agent_id.clone();
        spawned_child = Some(child_id.clone());
        let mut tasks = tokio::task::JoinSet::new();
        tasks.spawn({
            let manager = Arc::clone(&manager);
            async move { manager.handle_spawn_request(request).await }
        });
        let observed = phoenix_time::timer::timeout(Duration::from_secs(30), caller.observe_native_spawn())
            .await.expect("spawn admission receipt");
        let admitted = caller
            .native_spawn_observed(observed)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(admitted, Event::SpawnAgentsComplete { .. }), "spawn rejected: {admitted:?}");
        caller.process_event(admitted).await.unwrap();
        phoenix_time::timer::timeout(Duration::from_secs(30), tasks.join_next()).await.expect("spawn activation").unwrap().unwrap();
        phoenix_time::timer::timeout(Duration::from_secs(30), capture.grace_started.notified())
            .await
            .expect("child reached grace");
        let child = manager.db().get_conversation(&child_id).await.unwrap();
        assert_eq!(std::path::Path::new(&child.cwd), child_dir);
        assert_eq!(child.parent_conversation_id.as_deref(), Some(parent.id.as_str()));
        assert_eq!(child.attached_work_scope_id.as_ref(), Some(&scope));
        assert_eq!(
            crate::resource_authority::resolve_resource_authority(manager.db(), &child)
                .await
                .unwrap()
                .authority,
            authority
        );
        let saved = manager.db().get_messages(&child_id).await.unwrap();
        let skill_result = saved.iter().find_map(|message| match &message.content {
            crate::db::MessageContent::Tool(result) if result.tool_use_id == "skill-call" => Some(result),
            _ => None,
        }).expect("initial skill result persisted");
        assert!(!skill_result.is_error);
        assert_eq!(skill_result.content(), format!("Base directory for this skill: {}\n\noriginal child body example", skill.parent().unwrap().display()));
        assert!(!skill_result.content().contains("trusted_builtin_skill"));
        let requests = capture.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].system[0].text.contains("original child metadata"));
        assert!(!requests[0].system[0].text.contains("parent metadata"));
        assert!(requests[0].tool_availability.is_callable("skill"));
        assert!(!requests[1].tool_availability.is_callable("skill"));
        assert!(!requests[1].system[0].text.contains("<available_skills>"));
        for request in &requests {
            for denied in [
                "external_skill",
                "query_database",
                "spawn_agents",
                "ask_user_question",
            ] {
                assert!(!request.tool_availability.is_callable(denied), "{denied}");
            }
        }
        assert_eq!(
            requests[0].tool_availability.is_callable("patch"),
            mode == SubAgentMode::Work
        );
        assert!(requests[1].messages.iter().flat_map(|message| &message.content).any(|block|
            matches!(block, ContentBlock::ToolResult { tool_use_id, content, is_error: false, .. }
                if tool_use_id == "skill-call" && content == skill_result.content() && !content.contains("trusted_builtin_skill"))));
        std::fs::write(
            &skill,
            "---\nname: journey-fixture\ndescription: changed child metadata\n---\nchanged child body $ARGUMENTS",
        )
        .unwrap();
        let response = crate::api::handlers::create_router(app.clone())
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!("/api/conversations/{child_id}/system-prompt"))
                    .header("authorization", format!("Bearer {password_text}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let preview = body["system_prompt"].as_str().unwrap();
        assert!(preview.contains("<available_skills>"));
        assert!(preview.contains("changed child metadata"));
        assert!(!preview.contains("original child metadata"));
        assert!(!preview.contains("parent metadata"));
        capture.release_grace.notify_one();
        let terminal = phoenix_time::timer::timeout(Duration::from_secs(30), outcomes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            &terminal,
            Event::SubAgentResult {
                outcome: SubAgentOutcome::BudgetExhausted { report: Some(report) },
                agent_id,
            } if agent_id == &child_id && report == "paused"
        ));
        caller.process_event(terminal).await.unwrap();
        let parent_messages = manager.db().get_messages(&parent.id).await.unwrap();
        let answer_id = phoenix_core::domain::tool_result_identity::tool_result_message_id(
            "ordinary-spawn-assistant", "ordinary-spawn",
        );
        assert!(parent_messages.iter().any(|message| message.message_id == answer_id
            && matches!(&message.content, crate::db::MessageContent::Tool(result) if result.content().contains("paused"))));
        assert!(manager
            .db()
            .sub_agent_terminal_is_accepted(&child_id)
            .await
            .unwrap());

        assert!(manager.db().is_sub_agent_continuation_parent(&parent.id, &child_id).await.unwrap(), "mode {mode:?}");
        let input = ContinueSubagentInput {
            child_id: child_id.clone(),
            after_run_id: child_id.clone(),
            additional_turns: 4,
            instruction: Some("Continue".into()),
        };
        let followup = ToolCall::new("follow-up", ToolInput::ContinueSubagent(input.clone()));
        let (mut caller, mut followup_rx, mut outcomes) = research_parent_with_executor(
            &manager,
            &parent.id,
            &followup,
            "ordinary-followup-assistant",
            phoenix_agents::AgentConfig::default(),
            journey_parent_executor(&manager, &parent, authority).await,
        )
        .await;
        let mut context = ConvContext::new(
            &parent.id,
            root.path().into(),
            "claude-sonnet-5-5",
            200_000,
            16_384,
            Some("anthropic".into()),
        );
        context.resource_scope = resolved.scope.clone();
        context.resource_authority = authority;
        context.work_scope_worktree = worktree;
        context.mode_context = Some(crate::runtime::conv_mode_to_context(&parent_mode));
        caller.context = context.clone();
        dispatch_selected_native_tool(&manager, &mut caller, &followup).await;
        let request = followup_rx.try_recv().unwrap();
        let continuation_invocation = request.invocation.clone();
        let run_id = request.invocation.batch_id.clone();
        tasks.spawn({
            let manager = Arc::clone(&manager);
            async move { manager.handle_spawn_request(request).await }
        });
        let observed = phoenix_time::timer::timeout(Duration::from_secs(30), caller.observe_native_spawn())
            .await.expect("continuation admission receipt");
        let admitted = caller
            .native_spawn_observed(observed)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(admitted, Event::SpawnAgentsComplete { .. }), "continuation rejected: {admitted:?}");
        caller.process_event(admitted).await.unwrap();
        phoenix_time::timer::timeout(Duration::from_secs(30), tasks.join_next()).await.expect("continuation activation").unwrap().unwrap();
        let terminal = phoenix_time::timer::timeout(Duration::from_secs(30), outcomes.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(&terminal, Event::SubAgentResult { agent_id, outcome: SubAgentOutcome::Success { result } } if agent_id == &run_id && result == "verified")
        );
        caller.process_event(terminal).await.unwrap();
        assert!(manager
            .db()
            .sub_agent_terminal_is_accepted(&run_id)
            .await
            .unwrap());
        let parent_messages = manager.db().get_messages(&parent.id).await.unwrap();
        let answer_id = phoenix_core::domain::tool_result_identity::tool_result_message_id(
            "ordinary-followup-assistant", "follow-up",
        );
        assert_eq!(parent_messages.iter().filter(|message| message.message_id == answer_id
            && matches!(&message.content, crate::db::MessageContent::Tool(result) if result.content().contains("verified"))).count(), 1);
        assert_eq!(manager.db().sub_agent_continuation_dispatch_config(&child_id, &child_id).await.unwrap(), Some((1, 1_200_000)));
        assert_eq!(manager.db().sub_agent_continuation_dispatch_config(&child_id, &run_id).await.unwrap(), Some((4, 1_200_000)));
        replay_ordinary_continuation(&manager, &parent, context, &followup, &continuation_invocation, &capture).await;
        let changed = ContinueSubagentInput { additional_turns: 5, ..input.clone() };
        assert!(manager.db().sub_agent_continuation_replay(&continuation_invocation, &changed).await.is_err());
        let child = manager.db().get_conversation(&child_id).await.unwrap();
        assert_eq!(child.attached_work_scope_id.as_ref(), Some(&scope));
        assert_eq!(std::path::Path::new(&child.cwd), child_dir);
        assert_eq!(crate::resource_authority::resolve_resource_authority(manager.db(), &child).await.unwrap().authority, authority);
        let saved = manager.db().get_messages(&child_id).await.unwrap();
        assert_eq!(saved.iter().filter(|message| message.message_id == format!("sub-agent-continuation:{run_id}")).count(), 1);
        let continued_skill = saved.iter().find_map(|message| match &message.content {
            crate::db::MessageContent::Tool(result) if result.tool_use_id == "continued-skill-call" => Some(result),
            _ => None,
        }).expect("continued skill result persisted");
        assert!(!continued_skill.is_error);
        assert_eq!(continued_skill.content(), format!("Base directory for this skill: {}\n\nchanged child body again", skill.parent().unwrap().display()));
        let patch_result = saved.iter().find_map(|message| match &message.content {
            crate::db::MessageContent::Tool(result) if result.tool_use_id == "patch-call" => Some(result),
            _ => None,
        }).expect("patch result persisted");
        assert_eq!(patch_result.is_error, mode == SubAgentMode::Explore);
        if mode == SubAgentMode::Work {
            assert_eq!(std::fs::read_to_string(child_dir.join("journey-effect.txt")).unwrap(), "work effect");
        } else {
            assert!(patch_result.content().contains("EUNAVAIL"), "{}", patch_result.content());
            assert!(!child_dir.join("journey-effect.txt").exists());
        }
        let requests = capture.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        assert_eq!(
            requests[2].telemetry.as_ref().unwrap().conversation_id,
            child_id
        );
        assert!(requests[2].system[0].text.contains("changed child metadata"));
        assert!(!requests[2].system[0].text.contains("parent metadata"));
        assert!(requests[2].tool_availability.is_callable("skill"));
        assert_eq!(
            requests[2].tool_availability.is_callable("patch"),
            mode == SubAgentMode::Work
        );
        assert!(requests[2].messages.iter().flat_map(|message| &message.content).any(|block|
            matches!(block, ContentBlock::ToolResult { tool_use_id, content, is_error: false, .. }
                if tool_use_id == "skill-call" && content.contains("original child body example"))));
        assert!(requests[3].messages.iter().flat_map(|message| &message.content).any(|block|
            matches!(block, ContentBlock::ToolResult { tool_use_id, content, is_error: false, .. }
                if tool_use_id == "continued-skill-call" && content == continued_skill.content() && !content.contains("trusted_builtin_skill"))));
        drop(requests);
        })).await.expect("ordinary skill journey timed out");
        }).catch_unwind()).await;
        capture.release_grace.notify_one();
        let child_handle = if let Some(child_id) = spawned_child {
            phoenix_time::timer::timeout(Duration::from_secs(30), manager.try_get_handle(&child_id))
                .await
        } else {
            Ok(None)
        };
        manager.begin_process_shutdown();
        let drained =
            phoenix_time::timer::timeout(Duration::from_secs(30), manager.drain_process_shutdown())
                .await;
        let stopped = if let Ok(Some(handle)) = &child_handle {
            phoenix_time::timer::timeout(Duration::from_secs(30), handle.event_tx.closed()).await
        } else {
            Ok(())
        };
        if let Err(panic) = result {
            if child_handle.is_err() || drained.is_err() || stopped.is_err() {
                eprintln!("cleanup did not finish after journey failure");
            }
            std::panic::resume_unwind(panic);
        }
        child_handle.expect("lookup child for cleanup");
        drained.expect("drain runtime on shutdown");
        stopped.expect("child runtime stopped");
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn admitted_named_research_prompt_survives_ember_rotation_and_child_continuation() {
    use phoenix_core::domain::sm_state::ContinueSubagentInput;
    use phoenix_core::llm_language::LlmLanguage;
    use tower::ServiceExt as _;

    const PERSONA: &str = "Check the evidence as a named research specialist.";
    const PASSWORD: &str = "research-rotation-password";
    let capture = Arc::new(ResearchPromptCapture {
        requests: std::sync::Mutex::new(Vec::new()),
    });
    let db = crate::db::Database::open_in_memory().await.unwrap();
    let home = tempfile::tempdir().unwrap();
    db.initialize_coordinator_work_scope(home.path().canonicalize().unwrap().to_str().unwrap())
        .await
        .unwrap();
    let parent = db
        .get_or_create_coordinator(Some("claude-sonnet-5-5"), LlmLanguage::Caveman)
        .await
        .unwrap();
    let mut app = crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db_and_llm(
        db,
        capture.clone(),
    );
    app.password = Some(
        phoenix_core::domain::instance_identity::OwnerPassword::parse(PASSWORD.into()).unwrap(),
    );
    let manager = Arc::clone(&app.runtime);
    let config = phoenix_agents::parse_config(
        "version = 1\n[agents.researcher]\ndescription = 'Research specialist'\ninstructions = 'Check the evidence as a named research specialist.'\n",
    ).unwrap();
    let spawn = ToolCall::new(
        "named-research-spawn",
        ToolInput::SpawnAgents(SpawnAgentsInput {
            tasks: vec![SubAgentTask {
                task: "Research the fixture.".into(),
                cwd: None,
                mode: Some(SubAgentMode::Explore),
                execution: None,
                max_turns: Some(2),
                agent_type: Some("researcher".into()),
            }],
        }),
    );
    let (mut parent_runtime, mut spawn_rx, mut outcomes) = research_inspection_parent(
        &manager,
        &parent.id,
        &spawn,
        "research-spawn-assistant",
        config,
    )
    .await;
    assert!(parent_runtime
        .start_spawn_agents_tool(&spawn)
        .unwrap()
        .is_none());
    let request = spawn_rx.try_recv().unwrap();
    let spec = &spawn_request_specs(&request)[0];
    assert_eq!(spec.agent_name.as_deref(), Some("researcher"));
    assert_eq!(spec.persona.as_deref(), Some(PERSONA));
    assert_eq!(
        spec.environment,
        ConversationExecutionEnvironment::NoFilesystem
    );
    let child_id = spec.agent_id.clone();
    let manager_task = tokio::spawn({
        let manager = Arc::clone(&manager);
        async move { manager.handle_spawn_request(request).await }
    });
    let observation = parent_runtime.observe_native_spawn().await;
    let admitted = parent_runtime
        .native_spawn_observed(observation)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(admitted, Event::SpawnAgentsComplete { .. }),
        "{admitted:?}"
    );
    parent_runtime.process_event(admitted).await.unwrap();
    manager_task.await.unwrap();
    let terminal = phoenix_time::timer::timeout(Duration::from_secs(30), outcomes.recv())
        .await
        .expect("research child finishes")
        .unwrap();
    assert!(
        matches!(&terminal, Event::SubAgentResult { agent_id, outcome: SubAgentOutcome::Success { .. } } if agent_id == &child_id)
    );
    parent_runtime.process_event(terminal).await.unwrap();
    assert!(manager
        .db()
        .sub_agent_terminal_is_accepted(&child_id)
        .await
        .unwrap());
    let first = capture.requests.lock().unwrap()[0].clone();
    assert_eq!(first.telemetry.as_ref().unwrap().conversation_id, child_id);
    assert_eq!(first.system.len(), 1);
    let original_prompt = first.system[0].text.clone();
    assert_eq!(
        original_prompt,
        crate::system_prompt::build_coordinator_research_prompt(
            LlmLanguage::Caveman,
            Some(PERSONA)
        )
    );
    let child = manager.db().get_conversation(&child_id).await.unwrap();
    assert_eq!(
        child.parent_conversation_id.as_deref(),
        Some(parent.id.as_str())
    );
    assert_eq!(child.llm_language, LlmLanguage::Caveman);
    assert!(child.cwd.is_empty());
    assert!(child.attached_work_scope_id.is_none());
    assert_eq!(
        manager
            .db()
            .get_sub_agent_persona(&child_id)
            .await
            .unwrap()
            .as_deref(),
        Some(PERSONA)
    );

    manager
        .db()
        .update_conversation_state(
            &parent.id,
            &ConvState::ContextExhausted {
                summary: "handoff".into(),
            },
        )
        .await
        .unwrap();
    let (crate::db::ContinueOutcome::Created(successor), _) = manager
        .db()
        .continue_conversation_with_intent(
            &parent.id,
            crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                phoenix_workflow::ClientTurnKey::new("named-research-rotation").unwrap(),
                "handoff".into(),
            ),
        )
        .await
        .unwrap()
    else {
        panic!("expected Ember successor")
    };
    assert_ne!(successor.id, parent.id);
    assert_eq!(
        successor.product_conversation_id,
        parent.product_conversation_id
    );
    assert_eq!(
        manager
            .db()
            .coordinator_conversation_id()
            .await
            .unwrap()
            .as_deref(),
        Some(successor.id.as_str())
    );
    let request = axum::http::Request::builder()
        .uri(format!("/api/conversations/{child_id}/system-prompt"))
        .header("authorization", format!("Bearer {PASSWORD}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = crate::api::handlers::create_router(app)
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body["system_prompt"].as_str(),
        Some(original_prompt.as_str())
    );

    let input = ContinueSubagentInput {
        child_id: child_id.clone(),
        after_run_id: child_id.clone(),
        additional_turns: 2,
        instruction: Some("Verify the result.".into()),
    };
    let followup = ToolCall::new(
        "research-followup",
        ToolInput::ContinueSubagent(input.clone()),
    );
    let (mut successor_runtime, mut followup_rx, mut followup_outcomes) =
        research_inspection_parent(
            &manager,
            &successor.id,
            &followup,
            "research-followup-assistant",
            phoenix_agents::AgentConfig::default(),
        )
        .await;
    let context = successor_runtime.context.clone();
    assert!(successor_runtime
        .enqueue_sub_agent_admission(
            &followup,
            &context,
            "research-followup-assistant",
            crate::runtime::SubAgentAdmissionKind::Continue(input),
            vec![],
            false,
        )
        .unwrap()
        .is_none());
    let request = followup_rx.try_recv().unwrap();
    let run_id = request.invocation.batch_id.clone();
    let manager_task = tokio::spawn({
        let manager = Arc::clone(&manager);
        async move { manager.handle_spawn_request(request).await }
    });
    let observation = successor_runtime.observe_native_spawn().await;
    let admitted = successor_runtime
        .native_spawn_observed(observation)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(admitted, Event::SpawnAgentsComplete { .. }),
        "{admitted:?}"
    );
    successor_runtime.process_event(admitted).await.unwrap();
    manager_task.await.unwrap();
    let terminal = phoenix_time::timer::timeout(Duration::from_secs(30), followup_outcomes.recv())
        .await
        .expect("continued research child finishes")
        .unwrap();
    assert!(
        matches!(&terminal, Event::SubAgentResult { agent_id, outcome: SubAgentOutcome::Success { .. } } if agent_id == &run_id)
    );
    successor_runtime.process_event(terminal).await.unwrap();
    assert_ne!(run_id, child_id);
    assert!(manager
        .db()
        .sub_agent_terminal_is_accepted(&run_id)
        .await
        .unwrap());
    assert_eq!(
        manager
            .db()
            .sub_agent_parent_conversation_id(&run_id)
            .await
            .unwrap(),
        successor.id
    );
    let child_after = manager.db().get_conversation(&child_id).await.unwrap();
    assert_eq!(
        child_after.parent_conversation_id.as_deref(),
        Some(parent.id.as_str())
    );
    assert!(child_after.cwd.is_empty());
    assert!(child_after.attached_work_scope_id.is_none());
    {
        let requests = capture.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1].telemetry.as_ref().unwrap().conversation_id,
            child_id
        );
        assert_eq!(requests[1].system.len(), 1);
        assert_eq!(requests[1].system[0].text, original_prompt);
        assert!(format!("{:?}", requests[1].messages).contains("Verify the result."));
    }
    manager.begin_process_shutdown();
    manager.drain_process_shutdown().await;
}
