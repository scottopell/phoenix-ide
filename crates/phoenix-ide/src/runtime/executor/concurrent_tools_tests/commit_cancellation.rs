use super::*;
use crate::runtime::traits::{ActiveDirectTurn, ActiveDirectTurnTerminal, MessageStore};
use crate::runtime::{
    AcknowledgedEventOutcome, AcknowledgedEventRequest, AddressedConversationEventDispatcher,
    ConversationEventDispatcher, ConversationHandle, RuntimeManager,
};
use crate::state_machine::event::CancelCause;

#[derive(Clone, Copy)]
enum Route {
    Acknowledged,
    Addressed,
}

async fn register_actor(
    mut runtime: BatchRuntime,
) -> (
    Arc<RuntimeManager>,
    ConversationHandle,
    tokio::task::JoinHandle<RuntimeExitDisposition>,
    watch::Receiver<ConvState>,
) {
    let manager = Arc::new(crate::runtime::scope_liveness_tests::test_manager().await);
    manager
        .db()
        .create_conversation("ordinary-batch", "ordinary-batch", "/tmp", true, None, None)
        .await
        .unwrap();
    let (acknowledged_event_tx, acknowledged_event_rx) = mpsc::channel(32);
    let (event_tx, acknowledged_event_tx, cancellation_input_rx) =
        crate::runtime::cancellation_inbox::channel(
            runtime.event_tx.clone_for_detached_task(),
            acknowledged_event_tx,
        );
    runtime = runtime.with_cancellation_input_receiver(cancellation_input_rx);
    runtime = runtime
        .with_acknowledged_event_receiver(acknowledged_event_rx)
        .with_fatal_local_authority_fence(manager.fatal_local_authority_fence.clone());
    let (state_tx, state_rx) = watch::channel(runtime.state.clone());
    let (live_tx, live_rx) = watch::channel(runtime.live_conversation_state());
    let handle = ConversationHandle {
        sub_agent_run: None,
        event_tx,
        acknowledged_event_tx,
        handoff_review_tx: None,
        turn_trigger: runtime.turn_trigger_slot(),
        broadcast_tx: runtime.broadcast_tx.clone(),
        identity: Arc::new(()),
        effective_persona: Arc::new(None),
        private_project_request: None,
        private_project_gate: None,
        state_rx: live_rx,
        startup_llm_recovery_ack: Arc::new(tokio::sync::Mutex::new(None)),
    };
    manager
        .runtimes
        .write()
        .await
        .insert("ordinary-batch".into(), handle.clone());
    let actor = tokio::spawn(
        runtime
            .with_state_watcher(state_tx)
            .with_live_state_watcher(live_tx)
            .run(),
    );
    (manager, handle, actor, state_rx)
}

async fn deliver_cancel(manager: Arc<RuntimeManager>, route: Route) -> Result<(), String> {
    match route {
        Route::Acknowledged => manager.send_event("ordinary-batch", user_cancel()).await,
        Route::Addressed => {
            AddressedConversationEventDispatcher::new(manager)
                .dispatch("ordinary-batch", user_cancel())
                .await
        }
    }
}

async fn enqueue_cancel(
    manager: &Arc<RuntimeManager>,
    handle: &ConversationHandle,
    route: Route,
) -> Option<tokio::task::JoinHandle<Result<(), String>>> {
    match route {
        Route::Addressed => {
            deliver_cancel(manager.clone(), route).await.unwrap();
            None
        }
        Route::Acknowledged => {
            let (acknowledgement, accepted) = oneshot::channel();
            let (retirement, retired) = oneshot::channel();
            handle
                .acknowledged_event_tx
                .send(AcknowledgedEventRequest {
                    event: user_cancel(),
                    acknowledgement,
                    retirement: retired,
                })
                .await
                .unwrap();
            Some(tokio::spawn(async move {
                let _retirement = retirement;
                accepted
                    .await
                    .map_err(|error| error.to_string())?
                    .map(|_| ())
            }))
        }
    }
}

#[allow(clippy::too_many_lines)] // Keep the held write and actor shutdown in one fixture.
async fn cancellation_interrupts_held_sibling_commit(route: Route) {
    let mut content = calls(10, "stubborn-command");
    content[1] = ContentBlock::tool_use(
        "call-1",
        "bash",
        serde_json::json!({"op":"run","cmd":"fast-command"}),
    );
    let (runtime, mut starts, _directory) = prepared_batch(content).await;
    let storage = Arc::clone(&runtime.storage);
    let tools = Arc::clone(&runtime.tool_executor);
    let llm = Arc::clone(&runtime.llm_client);
    let release_fast = Arc::new(Semaphore::new(0));
    *tools.fast_release.lock().unwrap() = Some(release_fast.clone());
    let (write_entered, release_write) = storage.gate_state_update();
    let (manager, handle, actor, mut states) = register_actor(runtime).await;
    for _ in 0..8 {
        next_started(&mut starts).await;
    }
    release_fast.add_permits(1);
    phoenix_time::timer::timeout(Duration::from_secs(60), write_entered)
        .await
        .unwrap()
        .unwrap();
    let tokens: Vec<_> = tools
        .tokens
        .lock()
        .unwrap()
        .iter()
        .filter(|(command, _)| command == "stubborn-command")
        .map(|(_, token)| token.clone())
        .collect();
    assert_eq!(tokens.len(), 7);
    let cancellation = enqueue_cancel(&manager, &handle, route).await;
    phoenix_time::timer::pause();
    let interrupted_before_write_receipt = phoenix_time::timer::timeout(
        Duration::from_millis(100),
        futures::future::join_all(tokens.iter().map(CancellationToken::cancelled)),
    )
    .await
    .is_ok();
    let acknowledged_before_receipt = cancellation
        .as_ref()
        .is_some_and(tokio::task::JoinHandle::is_finished);
    let launched_while_held = starts.try_recv().is_ok();
    let requests_while_held = llm.recorded_requests().len();
    phoenix_time::timer::advance(CANCELLATION_DEADLINE + Duration::from_millis(1)).await;
    let retired_before_write_receipt = phoenix_time::timer::timeout(
        Duration::from_millis(100),
        wait_for_finished(&tools, "stubborn-command", 7),
    )
    .await
    .is_ok();
    release_write.send(()).unwrap();
    let settled_without_renewed_grace = phoenix_time::timer::timeout(
        Duration::from_millis(100),
        states.wait_for(|state| matches!(state, ConvState::Idle)),
    )
    .await
    .is_ok();
    if !settled_without_renewed_grace {
        phoenix_time::timer::advance(CANCELLATION_DEADLINE).await;
        phoenix_time::timer::timeout(
            Duration::from_secs(60),
            states.wait_for(|state| matches!(state, ConvState::Idle)),
        )
        .await
        .unwrap()
        .unwrap();
    }
    phoenix_time::timer::resume();
    if let Some(cancellation) = cancellation {
        phoenix_time::timer::timeout(Duration::from_secs(60), cancellation)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    handle.event_tx.send(Event::Shutdown).await.unwrap();
    assert_eq!(
        actor.await.unwrap(),
        RuntimeExitDisposition::CoordinatedShutdown
    );
    manager.runtimes.write().await.remove("ordinary-batch");
    assert!(
        interrupted_before_write_receipt,
        "actual Cancel must signal every running sibling within 100ms while its owning commit remains held"
    );
    assert!(
        !acknowledged_before_receipt,
        "resource interruption cannot acknowledge semantic cancellation before write classification"
    );
    assert!(
        retired_before_write_receipt,
        "uncooperative tasks must retire at the original cutoff while the issued write remains held"
    );
    assert!(!launched_while_held);
    assert_eq!(requests_while_held, 0);
    assert!(
        settled_without_renewed_grace,
        "classifying a slow write cannot renew the original cancellation drain cutoff"
    );
    assert_eq!(storage.get_all_messages("ordinary-batch").iter().filter(|message| {
        matches!(&message.content, MessageContent::System(content) if content.text.starts_with("Cancellation completed."))
    }).count(), 1, "actual resource retirement must retain its one degraded-cancellation notice through deferred settlement");
    assert_eq!(tools.tokens.lock().unwrap().len(), 8);
    assert!(llm.recorded_requests().is_empty());
}

#[tokio::test]
async fn acknowledged_cancel_interrupts_running_siblings_during_held_commit() {
    Box::pin(cancellation_interrupts_held_sibling_commit(
        Route::Acknowledged,
    ))
    .await;
}

#[tokio::test]
async fn addressed_cancel_interrupts_running_siblings_during_held_commit() {
    Box::pin(cancellation_interrupts_held_sibling_commit(
        Route::Addressed,
    ))
    .await;
}

async fn queue_instruction(manager: &Arc<RuntimeManager>, storage: &InMemoryStorage) {
    let entry = phoenix_core::domain::sm_event::SteerEntry {
        origin: phoenix_core::domain::db_schema::InputOrigin::UnknownHistorical,
        text: "keep this instruction".into(),
        llm_text: None,
        images: vec![],
        files: vec![],
        message_id: "queued-instruction".into(),
        user_agent: None,
        skill_invocation: None,
    };
    storage.set_steering_queue("ordinary-batch", vec![entry.clone()]);
    manager
        .send_acknowledged_event(
            "ordinary-batch",
            Event::SteerMessage {
                origin: entry.origin,
                text: entry.text,
                llm_text: entry.llm_text,
                images: entry.images,
                files: entry.files,
                message_id: entry.message_id,
                user_agent: entry.user_agent,
                skill_invocation: entry.skill_invocation,
            },
        )
        .await
        .unwrap();
}

async fn final_checkpoint_cancellation(queued_steer: bool) {
    let directory = tempfile::tempdir().unwrap();
    let (runtime, events, mut starts, _) =
        runtime_with_calls(directory.path(), false, calls(2, "fast-command"));
    let runtime = runtime.with_steering_projection_gate(Arc::new(tokio::sync::Mutex::new(())));
    let fast_release = Arc::new(Semaphore::new(0));
    *runtime.tool_executor.fast_release.lock().unwrap() = Some(fast_release.clone());
    let llm = Arc::clone(&runtime.llm_client);
    let storage = Arc::clone(&runtime.storage);
    let (write_entered, release_write) = storage.gate_tool_round_persist();
    let (manager, handle, actor, mut states) = register_actor(runtime).await;
    send_user(&events).await;
    for _ in 0..2 {
        next_started(&mut starts).await;
    }
    if queued_steer {
        queue_instruction(&manager, &storage).await;
    }
    fast_release.add_permits(2);
    phoenix_time::timer::timeout(Duration::from_secs(60), write_entered)
        .await
        .unwrap()
        .unwrap();
    deliver_cancel(manager.clone(), Route::Addressed)
        .await
        .unwrap();
    assert_eq!(llm.recorded_requests().len(), 1);
    assert_eq!(storage.capacity_plans.lock().unwrap().len(), 1);
    let cancellation_commit = queued_steer.then(|| storage.gate_state_update());
    assert!(storage
        .load_active_direct_turn("ordinary-batch")
        .await
        .unwrap()
        .is_none());
    release_write.send(()).unwrap();
    let before_cancellation_commit = if let Some((entered, release)) = cancellation_commit {
        let entered = phoenix_time::timer::timeout(Duration::from_secs(60), entered).await;
        let plans = storage.capacity_plans.lock().unwrap().len();
        let _ = release.send(());
        Some((matches!(entered, Ok(Ok(()))), plans))
    } else {
        None
    };
    let idle = phoenix_time::timer::timeout(
        Duration::from_secs(60),
        states.wait_for(|state| matches!(state, ConvState::Idle)),
    )
    .await
    .map(|result| result.map(|_| ()));
    let _ = handle.event_tx.send(Event::Shutdown).await;
    let exit = actor.await.unwrap();
    manager.runtimes.write().await.remove("ordinary-batch");
    assert!(
        matches!(idle, Ok(Ok(()))),
        "actor did not settle cancellation: {idle:?}; {exit:?}"
    );
    assert_eq!(exit, RuntimeExitDisposition::CoordinatedShutdown);
    if queued_steer {
        assert!(
            storage
                .get_all_messages("ordinary-batch")
                .iter()
                .any(|message| message.message_id == "queued-instruction"),
            "required steering commit must preserve the instruction in history"
        );
    }
    if let Some((entered, plans)) = before_cancellation_commit {
        assert!(
            entered,
            "the legacy Cancel owning state write must be observed"
        );
        assert_eq!(
            plans, 1,
            "no old-round model tail may be admitted before the pending Cancel commits"
        );
    }
    let expected_requests = if queued_steer { 2 } else { 1 };
    assert_eq!(
        llm.recorded_requests().len(),
        expected_requests,
        "only the legitimate post-Cancel queued instruction may request another response"
    );
    assert_eq!(
        storage.capacity_plans.lock().unwrap().len(),
        expected_requests
    );
}

#[tokio::test]
async fn cancellation_during_final_atomic_checkpoint_prevents_model_tail() {
    Box::pin(final_checkpoint_cancellation(false)).await;
}

#[tokio::test]
async fn cancellation_during_final_checkpoint_with_queued_steer_prevents_model_tail() {
    Box::pin(final_checkpoint_cancellation(true)).await;
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One actor journey across an issued write and normal settlement.
async fn stale_exact_stop_during_successor_commit_leaves_successor_running() {
    let mut content = calls(1, "stubborn-command");
    content.push(ContentBlock::tool_use(
        "fast",
        "bash",
        serde_json::json!({"op":"run","cmd":"fast-command"}),
    ));
    let (mut runtime, mut starts, _directory) = prepared_batch(content).await;
    let successor = ActiveDirectTurn {
        turn_id: phoenix_workflow::TurnAuthorityId(42),
        generation: 4,
    };
    let storage = Arc::clone(&runtime.storage);
    storage.set_active_direct_turn(Some(successor.clone()));
    runtime = runtime.with_active_direct_turn(Some(successor.clone()));
    // The batch is already in ToolExecuting, so only its follow-up response is needed.
    let llm = Arc::new(Arc::new(MockLlmClient::new("test-model")));
    llm.queue_response(LlmResponse {
        provider_replay: None,
        content: vec![ContentBlock::text("successor finished")],
        end_turn: true,
        usage: Usage::default(),
        usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
        stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
    });
    runtime.llm_client = Arc::clone(&llm);
    let tools = Arc::clone(&runtime.tool_executor);
    let release_fast = Arc::new(Semaphore::new(0));
    *tools.fast_release.lock().unwrap() = Some(Arc::clone(&release_fast));
    let (entered, release_write) = storage.gate_state_update();
    let (manager, handle, actor, mut states) = register_actor(runtime).await;
    for _ in 0..2 {
        next_started(&mut starts).await;
    }
    release_fast.add_permits(1);
    phoenix_time::timer::timeout(Duration::from_secs(60), entered)
        .await
        .unwrap()
        .unwrap();
    let stop = Event::UserCancel {
        reason: None,
        cause: CancelCause::OwnerStop {
            turn_id: 41,
            generation: successor.generation,
            authenticated: true,
        },
    };
    // The same one-slot inbox must consume the addressed Stop before acknowledging the next.
    handle.event_tx.try_send(stop.clone()).unwrap();
    let receipt = phoenix_time::timer::timeout(
        Duration::from_secs(60),
        Box::pin(manager.send_acknowledged_event("ordinary-batch", stop)),
    )
    .await
    .expect("a stale Stop must be acknowledged while the successor write is held")
    .unwrap();
    assert_eq!(receipt, AcknowledgedEventOutcome::StopOccurrenceRetired);
    assert!(manager
        .runtimes
        .read()
        .await
        .get("ordinary-batch")
        .is_some_and(|current| Arc::ptr_eq(&current.identity, &handle.identity)));

    phoenix_time::timer::pause();
    phoenix_time::timer::advance(CANCELLATION_DEADLINE + Duration::from_millis(1)).await;
    release_write.send(()).unwrap();
    phoenix_time::timer::timeout(
        Duration::from_secs(60),
        states.wait_for(|state| matches!(state, ConvState::ToolExecuting { completed_results, .. } if completed_results.len() == 1)),
    )
    .await
    .expect("the successor must publish its ordinary sibling result past the Stop cutoff")
    .unwrap();
    phoenix_time::timer::resume();
    assert!(tools
        .tokens
        .lock()
        .unwrap()
        .iter()
        .all(|(_, token)| !token.is_cancelled()));
    assert!(!tools
        .finished
        .lock()
        .unwrap()
        .iter()
        .any(|command| command == "stubborn-command"));
    assert!(storage
        .recorded_settle_active_direct_turn_calls()
        .is_empty());

    tools.release_first.add_permits(1);
    phoenix_time::timer::timeout(
        Duration::from_secs(60),
        states.wait_for(|state| matches!(state, ConvState::Idle)),
    )
    .await
    .unwrap()
    .unwrap();
    handle.event_tx.send(Event::Shutdown).await.unwrap();
    assert_eq!(
        actor.await.unwrap(),
        RuntimeExitDisposition::CoordinatedShutdown
    );
    manager.runtimes.write().await.remove("ordinary-batch");

    let settlements = storage.recorded_settle_active_direct_turn_calls();
    assert_eq!(settlements.len(), 1);
    assert_eq!(settlements[0].turn, successor);
    assert_eq!(settlements[0].terminal, ActiveDirectTurnTerminal::Completed);
    assert_eq!(llm.recorded_requests().len(), 1);
    let tool_results: Vec<_> = storage
        .get_all_messages("ordinary-batch")
        .into_iter()
        .filter_map(|message| match message.content {
            MessageContent::Tool(result) => Some(result),
            _ => None,
        })
        .collect();
    assert_eq!(
        tool_results
            .iter()
            .map(|result| (
                result.tool_use_id.as_str(),
                result.content(),
                result.is_error
            ))
            .collect::<Vec<_>>(),
        [
            ("call-0", "completed stubborn-command", false),
            ("fast", "completed fast-command", false),
        ]
    );
}

async fn wait_for_finished(tools: &ControlledOrdinaryTools, command: &str, count: usize) {
    loop {
        let finished = tools.execution_finished.notified();
        if tools
            .finished
            .lock()
            .unwrap()
            .iter()
            .filter(|name| name.as_str() == command)
            .count()
            >= count
        {
            return;
        }
        finished.await;
    }
}

#[tokio::test]
async fn expired_wait_retires_only_its_task_while_a_sibling_commit_is_held() {
    let content = vec![
        ContentBlock::tool_use(
            "slow",
            "bash",
            serde_json::json!({"op":"run","cmd":"slow-command"}),
        ),
        ContentBlock::tool_use(
            "fast",
            "bash",
            serde_json::json!({"op":"run","cmd":"fast-command"}),
        ),
        ContentBlock::tool_use(
            "wait",
            "bash",
            serde_json::json!({"op":"wait","handle":"independent-process","wait_seconds":0}),
        ),
    ];
    let (runtime, mut starts, _directory) = prepared_batch(content).await;
    let storage = runtime.storage.clone();
    let tools = runtime.tool_executor.clone();
    let release_fast = Arc::new(Semaphore::new(0));
    *tools.fast_release.lock().unwrap() = Some(release_fast.clone());
    let (entered, release_write) = storage.gate_state_update();
    let (manager, handle, actor, mut states) = register_actor(runtime).await;
    for _ in 0..3 {
        next_started(&mut starts).await;
    }
    release_fast.add_permits(1);
    phoenix_time::timer::timeout(Duration::from_secs(60), entered)
        .await
        .unwrap()
        .unwrap();
    phoenix_time::timer::pause();
    phoenix_time::timer::advance(BASH_WAIT_EXECUTION_GRACE + Duration::from_millis(1)).await;
    let wait_retired = phoenix_time::timer::timeout(
        Duration::from_millis(100),
        wait_for_finished(&tools, "held-wait", 1),
    )
    .await
    .is_ok();
    let no_tokens_cancelled = tools
        .tokens
        .lock()
        .unwrap()
        .iter()
        .all(|(_, token)| !token.is_cancelled());
    let no_premature_result = matches!(&*states.borrow(), ConvState::ToolExecuting { completed_results, .. } if completed_results.is_empty());
    release_write.send(()).unwrap();
    deliver_cancel(manager.clone(), Route::Addressed)
        .await
        .unwrap();
    phoenix_time::timer::timeout(
        Duration::from_secs(60),
        states.wait_for(|state| matches!(state, ConvState::Idle)),
    )
    .await
    .unwrap()
    .unwrap();
    phoenix_time::timer::resume();
    handle.event_tx.send(Event::Shutdown).await.unwrap();
    actor.await.unwrap();
    manager.runtimes.write().await.remove("ordinary-batch");
    assert!(
        wait_retired,
        "expired Wait task must retire while the other invocation's exact write remains pinned"
    );
    assert!(
        no_tokens_cancelled,
        "wait fallback cannot cancel its process token or an independent call"
    );
    assert!(
        no_premature_result,
        "resource-only retirement cannot publish an uncommitted result"
    );
}

#[tokio::test]
async fn rejected_cancel_retains_original_resource_cutoff_without_retry() {
    let (runtime, mut starts, _directory) = prepared_batch(calls(10, "stubborn-command")).await;
    let storage = Arc::clone(&runtime.storage);
    let tools = Arc::clone(&runtime.tool_executor);
    let llm = Arc::clone(&runtime.llm_client);
    let (entered, release) = storage.gate_state_update();
    storage.fail_gated_state_update_once();
    let (manager, handle, actor, mut states) = register_actor(runtime).await;
    for _ in 0..8 {
        next_started(&mut starts).await;
    }
    let tokens: Vec<_> = tools
        .tokens
        .lock()
        .unwrap()
        .iter()
        .map(|(_, token)| token.clone())
        .collect();
    phoenix_time::timer::pause();
    let rejected = enqueue_cancel(&manager, &handle, Route::Acknowledged)
        .await
        .unwrap();
    let signalled = phoenix_time::timer::timeout(
        Duration::from_millis(100),
        futures::future::join_all(tokens.iter().map(CancellationToken::cancelled)),
    )
    .await
    .is_ok();
    phoenix_time::timer::timeout(Duration::from_secs(60), entered)
        .await
        .unwrap()
        .unwrap();
    release.send(()).unwrap();
    let diagnostic = rejected.await.unwrap().unwrap_err();
    phoenix_time::timer::advance(CANCELLATION_DEADLINE + Duration::from_millis(1)).await;
    let retired_without_retry = phoenix_time::timer::timeout(
        Duration::from_millis(100),
        wait_for_finished(&tools, "stubborn-command", 8),
    )
    .await
    .is_ok();
    let no_semantic_success = matches!(*states.borrow(), ConvState::ToolExecuting { .. })
        && storage.get_all_messages("ordinary-batch").is_empty();
    let fence_remained_open = !manager
        .fatal_local_authority_fence
        .fatal_authority_loss_is_latched();
    let no_refill = starts.try_recv().is_err() && tools.tokens.lock().unwrap().len() == 8;
    let retry = enqueue_cancel(&manager, &handle, Route::Acknowledged)
        .await
        .unwrap();
    let retry_kept_cutoff = phoenix_time::timer::timeout(
        Duration::from_millis(100),
        states.wait_for(|state| matches!(state, ConvState::Idle)),
    )
    .await
    .is_ok();
    if !retry_kept_cutoff {
        phoenix_time::timer::advance(CANCELLATION_DEADLINE).await;
        phoenix_time::timer::timeout(
            Duration::from_secs(60),
            states.wait_for(|state| matches!(state, ConvState::Idle)),
        )
        .await
        .unwrap()
        .unwrap();
    }
    phoenix_time::timer::resume();
    retry.await.unwrap().unwrap();
    handle.event_tx.send(Event::Shutdown).await.unwrap();
    assert_eq!(
        actor.await.unwrap(),
        RuntimeExitDisposition::CoordinatedShutdown
    );
    manager.runtimes.write().await.remove("ordinary-batch");
    assert!(
        diagnostic.contains("injected gated state update failure"),
        "{diagnostic}"
    );
    assert!(
        signalled,
        "a rejected cancel still interrupts every admitted resource immediately"
    );
    assert!(
        retired_without_retry,
        "the original resource cutoff must survive a known cancellation rejection without requiring another request"
    );
    assert!(
        no_semantic_success,
        "resource retirement cannot fabricate a successful rejected cancellation"
    );
    assert!(
        fence_remained_open,
        "the observed rejection must not be reclassified as unknown local authority"
    );
    assert!(no_refill && llm.recorded_requests().is_empty());
    assert!(
        retry_kept_cutoff,
        "an explicit retry must join the same close and original cutoff"
    );
}

#[tokio::test]
async fn repeated_cancel_in_cancelling_tool_absorbs_without_renewing_cutoff() {
    let (runtime, mut starts, _directory) = prepared_batch(calls(2, "stubborn-command")).await;
    let tools = Arc::clone(&runtime.tool_executor);
    let (manager, handle, actor, mut states) = register_actor(runtime).await;
    for _ in 0..2 {
        next_started(&mut starts).await;
    }

    phoenix_time::timer::pause();
    let first = enqueue_cancel(&manager, &handle, Route::Acknowledged)
        .await
        .unwrap();
    phoenix_time::timer::timeout(
        Duration::from_secs(60),
        states.wait_for(|state| matches!(state, ConvState::CancellingTool { .. })),
    )
    .await
    .unwrap()
    .unwrap();
    first.await.unwrap().unwrap();

    // Advance halfway through the cancellation deadline, then issue a second Stop.
    let half = CANCELLATION_DEADLINE / 2;
    phoenix_time::timer::advance(half).await;
    let second = enqueue_cancel(&manager, &handle, Route::Acknowledged)
        .await
        .unwrap();
    let second_result = phoenix_time::timer::timeout(Duration::from_millis(100), second)
        .await
        .expect("repeated cancel must settle promptly")
        .unwrap();
    assert!(
        second_result.is_ok(),
        "repeated cancel during CancellingTool must be absorbed: {second_result:?}"
    );
    assert!(matches!(*states.borrow(), ConvState::CancellingTool { .. }));

    // Advancing only the remaining half of the original deadline must still fire the backstop.
    phoenix_time::timer::advance(
        CANCELLATION_DEADLINE.saturating_sub(half) + Duration::from_millis(10),
    )
    .await;
    let settled_on_original_cutoff = phoenix_time::timer::timeout(
        Duration::from_millis(100),
        states.wait_for(|state| matches!(state, ConvState::Idle)),
    )
    .await
    .is_ok();
    phoenix_time::timer::resume();

    handle.event_tx.send(Event::Shutdown).await.unwrap();
    assert_eq!(
        actor.await.unwrap(),
        RuntimeExitDisposition::CoordinatedShutdown
    );
    manager.runtimes.write().await.remove("ordinary-batch");

    assert!(
        settled_on_original_cutoff,
        "repeated cancel in CancellingTool must not renew the original cancellation cutoff"
    );
    assert_eq!(tools.tokens.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn fatal_authority_loss_during_held_sibling_commit_refuses_retained_cancel() {
    let mut content = calls(2, "stubborn-command");
    content[1] = ContentBlock::tool_use(
        "call-1",
        "bash",
        serde_json::json!({"op":"run","cmd":"fast-command"}),
    );
    let (runtime, mut starts, _directory) = prepared_batch(content).await;
    let storage = Arc::clone(&runtime.storage);
    let tools = Arc::clone(&runtime.tool_executor);
    let release_fast = Arc::new(Semaphore::new(0));
    *tools.fast_release.lock().unwrap() = Some(release_fast.clone());
    let (write_entered, release_write) = storage.gate_state_update();
    storage.fail_gated_state_update_once();

    let (manager, handle, actor, _states) = register_actor(runtime).await;
    for _ in 0..2 {
        next_started(&mut starts).await;
    }

    release_fast.add_permits(1);
    phoenix_time::timer::timeout(Duration::from_secs(60), write_entered)
        .await
        .unwrap()
        .unwrap();

    let tokens: Vec<_> = tools
        .tokens
        .lock()
        .unwrap()
        .iter()
        .filter(|(command, _)| command == "stubborn-command")
        .map(|(_, token)| token.clone())
        .collect();
    assert_eq!(tokens.len(), 1);

    let (acknowledgement, accepted) = oneshot::channel();
    let (_keep, retirement) = oneshot::channel();
    handle
        .acknowledged_event_tx
        .send(AcknowledgedEventRequest {
            event: user_cancel(),
            acknowledgement,
            retirement,
        })
        .await
        .unwrap();

    // Wait until the actor has observed and retained the cancel while the sibling commit is held.
    phoenix_time::timer::timeout(Duration::from_secs(60), tokens[0].cancelled())
        .await
        .expect("retained cancel must signal running sibling while commit is held");

    // Release the failing sibling commit, triggering fatal local authority loss.
    release_write.send(()).unwrap();

    let cancel_outcome = phoenix_time::timer::timeout(Duration::from_secs(60), accepted)
        .await
        .expect("retained cancel ack must not hang")
        .expect("fatal shutdown must reply to retained cancel instead of dropping oneshot");
    let err = cancel_outcome.expect_err("fatal shutdown must refuse retained cancel");
    assert!(
        err.contains("fatal local authority loss"),
        "expected fatal authority loss diagnostic, got: {err}"
    );
    assert_eq!(
        actor.await.unwrap(),
        RuntimeExitDisposition::FatalLocalAuthorityLoss
    );
    manager.runtimes.write().await.remove("ordinary-batch");
}
