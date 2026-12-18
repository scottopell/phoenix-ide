use super::*;
use crate::db::MessageType;
use crate::runtime::{cancellation_inbox, AcknowledgedEventOutcome, AcknowledgedEventRequest};
use phoenix_core::domain::db_schema::InputOrigin;
use phoenix_core::domain::sm_event::SteerEntry;
use std::collections::HashSet;
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolKind {
    FastOk,
    FastFail,
    Slow,
    Stubborn,
    Wait,
}

impl ToolKind {
    fn from_char(c: char) -> Self {
        match c {
            'O' => Self::FastOk,
            'F' => Self::FastFail,
            'S' => Self::Slow,
            'U' => Self::Stubborn,
            'W' => Self::Wait,
            other => panic!("unknown ToolKind char: {other}"),
        }
    }

    fn cmd_name(self) -> &'static str {
        match self {
            Self::FastOk => "fast-ok",
            Self::FastFail => "fast-fail",
            Self::Slow => "slow-command",
            Self::Stubborn => "stubborn-command",
            Self::Wait => "held-wait",
        }
    }

    fn is_fast(self) -> bool {
        matches!(self, Self::FastOk | Self::FastFail)
    }

    fn to_tool_use(self, ordinal: usize) -> ContentBlock {
        let input = match self {
            Self::Wait => serde_json::json!({
                "op": "wait",
                "handle": format!("proc-{ordinal}"),
                "wait_seconds": 0
            }),
            _ => serde_json::json!({
                "op": "run",
                "cmd": self.cmd_name()
            }),
        };
        ContentBlock::tool_use(format!("call-{ordinal}"), "bash", input)
    }
}

#[derive(Debug)]
struct Scenario {
    tools: Vec<ToolKind>,
    tool_yields: usize,
    stop_yields: usize,
    gate_mode: u8,
    gate_hold_ms: u64,
    stop_mode: u8,
    stop_timing: u8,
    release_slow: bool,
    queued_steer: bool,
    early_followup: bool,
}

impl Scenario {
    fn parse(spec: &str) -> Self {
        let parts: Vec<&str> = spec.split(',').collect();
        assert_eq!(
            parts.len(),
            10,
            "expected 10 comma-separated fields in {spec}"
        );
        let tools: Vec<ToolKind> = parts[0].chars().map(ToolKind::from_char).collect();
        assert!((2..=12).contains(&tools.len()), "tool count out of range");
        Self {
            tools,
            tool_yields: parts[1].parse().unwrap(),
            stop_yields: parts[2].parse().unwrap(),
            gate_mode: parts[3].parse().unwrap(),
            gate_hold_ms: parts[4].parse().unwrap(),
            stop_mode: parts[5].parse().unwrap(),
            stop_timing: parts[6].parse().unwrap(),
            release_slow: parts[7] != "0",
            queued_steer: parts[8] != "0",
            early_followup: parts[9] != "0",
        }
    }
}

struct FuzzTools {
    started: mpsc::UnboundedSender<String>,
    fast_gate: Arc<Semaphore>,
    slow_gate: Arc<Semaphore>,
    tool_yields: usize,
    tokens: std::sync::Mutex<Vec<(String, CancellationToken)>>,
    finished: std::sync::Mutex<Vec<String>>,
}

struct FuzzDrop<'a> {
    tools: &'a FuzzTools,
    cmd: String,
}

impl Drop for FuzzDrop<'_> {
    fn drop(&mut self) {
        self.tools.finished.lock().unwrap().push(self.cmd.clone());
    }
}

#[async_trait::async_trait]
impl ToolExecutor for FuzzTools {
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
        let cmd = input["cmd"].as_str().unwrap_or("held-wait").to_string();
        let _drop = FuzzDrop {
            tools: self,
            cmd: cmd.clone(),
        };
        self.tokens
            .lock()
            .unwrap()
            .push((cmd.clone(), context.cancel.clone()));
        let _ = self.started.send(cmd.clone());

        for _ in 0..self.tool_yields {
            tokio::task::yield_now().await;
        }

        match cmd.as_str() {
            "fast-ok" => {
                self.fast_gate.acquire().await.unwrap().forget();
                for _ in 0..self.tool_yields {
                    tokio::task::yield_now().await;
                }
                Some(ToolOutput::success("completed fast-ok"))
            }
            "fast-fail" => {
                self.fast_gate.acquire().await.unwrap().forget();
                for _ in 0..self.tool_yields {
                    tokio::task::yield_now().await;
                }
                Some(ToolOutput::error("independent fast failure"))
            }
            "stubborn-command" => {
                // Ignores cancellation token until released or aborted by backstop
                self.slow_gate.acquire().await.unwrap().forget();
                Some(ToolOutput::success("completed stubborn-command"))
            }
            "slow-command" | "held-wait" => {
                tokio::select! {
                    () = context.cancel.cancelled() => {
                        for _ in 0..self.tool_yields {
                            tokio::task::yield_now().await;
                        }
                        Some(ToolOutput::error("cancelled"))
                    }
                    permit = self.slow_gate.acquire() => {
                        permit.unwrap().forget();
                        Some(ToolOutput::success(format!("completed {cmd}")))
                    }
                }
            }
            other => panic!("unexpected fuzz cmd: {other}"),
        }
    }

    async fn definitions(&self) -> Vec<ToolDefinition> {
        vec![ToolDefinition {
            name: "bash".into(),
            description: "Fuzz ordinary call".into(),
            input_schema: serde_json::json!({"type": "object"}),
            defer_loading: false,
        }]
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn joint_stop() {
    let spec = std::env::args()
        .find_map(|a| a.strip_prefix("--skip=s:").map(ToOwned::to_owned))
        .expect("missing --skip=s:<spec>");
    let scenario = Scenario::parse(&spec);
    eprintln!("SCENARIO {spec}");
    phoenix_time::timer::timeout(Duration::from_secs(30), Box::pin(exercise(&scenario)))
        .await
        .unwrap_or_else(|_| panic!("TIMEOUT/DEADLOCK on scenario {spec}"));
}

async fn send_ack(
    sender: &crate::runtime::cancellation_inbox::AcknowledgedEventSender,
    event: Event,
) -> (
    oneshot::Sender<()>,
    oneshot::Receiver<Result<AcknowledgedEventOutcome, String>>,
) {
    let (ack, rx) = oneshot::channel();
    let (keep, retirement) = oneshot::channel();
    sender
        .send(AcknowledgedEventRequest {
            event,
            acknowledgement: ack,
            retirement,
        })
        .await
        .unwrap();
    (keep, rx)
}

async fn exercise(sc: &Scenario) {
    let n = sc.tools.len();
    let content: Vec<ContentBlock> = sc
        .tools
        .iter()
        .enumerate()
        .map(|(i, k)| k.to_tool_use(i))
        .collect();

    let dir = tempfile::tempdir().unwrap();
    let (events, receiver) = mpsc::channel(32);
    let (started_tx, mut starts) = mpsc::unbounded_channel();
    let fast_gate = Arc::new(Semaphore::new(0));
    let slow_gate = Arc::new(Semaphore::new(0));
    let tools = Arc::new(FuzzTools {
        started: started_tx,
        fast_gate: Arc::clone(&fast_gate),
        slow_gate: Arc::clone(&slow_gate),
        tool_yields: sc.tool_yields,
        tokens: std::sync::Mutex::default(),
        finished: std::sync::Mutex::default(),
    });
    let llm = Arc::new(MockLlmClient::new("test-model"));
    llm.queue_response(LlmResponse {
        provider_replay: None,
        content,
        end_turn: false,
        usage: Usage::default(),
        usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
        stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
    });
    for i in 1..=6 {
        llm.queue_response(LlmResponse {
            provider_replay: None,
            content: vec![ContentBlock::text(format!("reply-{i}"))],
            end_turn: true,
            usage: Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        });
    }

    let storage = Arc::new(InMemoryStorage::new());
    let fence = Arc::new(crate::runtime::FatalLocalAuthorityFence::new());
    let (ack_tx, ack_rx) = mpsc::channel(32);
    let (conv_sender, ack_sender, cancel_rx) = cancellation_inbox::channel(events.clone(), ack_tx);

    let runtime = ConversationRuntime::new(
        ConvContext::new(
            "ordinary-batch",
            dir.path().to_path_buf(),
            "test-model",
            200_000,
            16_384,
            Some("anthropic".into()),
        ),
        ConvState::Idle,
        Arc::clone(&storage),
        Arc::clone(&llm),
        Arc::clone(&tools),
        Arc::new(BrowserSessionManager::default()),
        Arc::new(crate::tools::BashHandleRegistry::new()),
        Arc::new(crate::tools::TmuxRegistry::new()),
        Arc::new(ModelRegistry::new_empty()),
        crate::terminal::ActiveTerminals::new(),
        receiver,
        events.clone(),
        SseBroadcaster::new(128, 0),
    )
    .with_cancellation_input_receiver(cancel_rx)
    .with_acknowledged_event_receiver(ack_rx)
    .with_fatal_local_authority_fence(Arc::clone(&fence))
    .with_steering_projection_gate(Arc::new(tokio::sync::Mutex::new(())));

    let (state_tx, mut state) = watch::channel(runtime.state.clone());
    let actor = tokio::spawn(runtime.with_state_watcher(state_tx).run());

    send_user(&events).await;
    let initial_cap = n.min(8);
    for _ in 0..initial_cap {
        next_started(&mut starts).await;
    }

    // Optionally queue a steering instruction before Stop
    let mut steer_keep = None;
    if sc.queued_steer {
        let entry = SteerEntry {
            origin: InputOrigin::UnknownHistorical,
            text: "keep this instruction".into(),
            llm_text: None,
            images: vec![],
            files: vec![],
            message_id: "queued-instruction".into(),
            user_agent: None,
            skill_invocation: None,
        };
        storage.set_steering_queue("ordinary-batch", vec![entry.clone()]);
        let (keep, steer_rx) = send_ack(
            &ack_sender,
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
        .await;
        steer_keep = Some(keep);
        let _ = steer_rx.await;
    }

    // Arm storage commit gate AFTER initial tools are running
    // Note: gate_mode == 3 (FailGatedStateUpdateOnce) is armed right before Stop below
    // so it targets the cancellation commit (which must keep fatal authority fence open)
    // rather than fatally closing local authority on a sibling tool-outcome settlement.
    let gate_entered_notify = Arc::new(tokio::sync::Notify::new());
    let mut gate_task = match sc.gate_mode {
        0 | 3 => None,
        1 => {
            let (entered, release) = storage.gate_state_update();
            let notify = Arc::clone(&gate_entered_notify);
            let hold_ms = sc.gate_hold_ms;
            Some(tokio::spawn(async move {
                if entered.await.is_ok() {
                    notify.notify_waiters();
                    if hold_ms > 0 {
                        phoenix_time::timer::sleep(Duration::from_millis(hold_ms)).await;
                    }
                    let _ = release.send(());
                }
            }))
        }
        2 => {
            let (entered, release) = storage.gate_tool_round_persist();
            let notify = Arc::clone(&gate_entered_notify);
            let hold_ms = sc.gate_hold_ms;
            Some(tokio::spawn(async move {
                if entered.await.is_ok() {
                    notify.notify_waiters();
                    if hold_ms > 0 {
                        phoenix_time::timer::sleep(Duration::from_millis(hold_ms)).await;
                    }
                    let _ = release.send(());
                }
            }))
        }
        other => panic!("unknown gate_mode {other}"),
    };

    // Release fast tools according to stop_timing
    let fast_count = sc.tools.iter().filter(|k| k.is_fast()).count();
    match sc.stop_timing {
        0 => {} // Stop before releasing any fast tool
        1 => {
            if fast_count > 0 {
                fast_gate.add_permits(1);
                if matches!(sc.gate_mode, 1 | 3) {
                    let _ = phoenix_time::timer::timeout(
                        Duration::from_millis(150),
                        gate_entered_notify.notified(),
                    )
                    .await;
                }
            }
        }
        2 => {
            fast_gate.add_permits(n);
            if sc.release_slow {
                slow_gate.add_permits(n);
            }
            if sc.gate_mode != 0 {
                let _ = phoenix_time::timer::timeout(
                    Duration::from_millis(150),
                    gate_entered_notify.notified(),
                )
                .await;
            }
        }
        other => panic!("unknown stop_timing {other}"),
    }

    for _ in 0..sc.stop_yields {
        tokio::task::yield_now().await;
    }

    let armed_cancel_failure = sc.gate_mode == 3 && sc.stop_timing == 0;
    if armed_cancel_failure {
        let (entered, release) = storage.gate_state_update();
        storage.fail_gated_state_update_once();
        let hold_ms = sc.gate_hold_ms;
        gate_task = Some(tokio::spawn(async move {
            if entered.await.is_ok() {
                if hold_ms > 0 {
                    phoenix_time::timer::sleep(Duration::from_millis(hold_ms)).await;
                }
                let _ = release.send(());
            }
        }));
    }

    // Dispatch Stop(s)
    let mut stop_guards = Vec::new();
    let mut stop_rxs = Vec::new();
    match sc.stop_mode {
        0 => {
            let (g, rx) = send_ack(&ack_sender, user_cancel()).await;
            stop_guards.push(g);
            stop_rxs.push(rx);
        }
        1 => {
            conv_sender.send(user_cancel()).await.unwrap();
        }
        2 => {
            let (g1, rx1) = send_ack(&ack_sender, user_cancel()).await;
            let (g2, rx2) = send_ack(&ack_sender, user_cancel()).await;
            stop_guards.push(g1);
            stop_guards.push(g2);
            stop_rxs.push(rx1);
            stop_rxs.push(rx2);
        }
        3 => {
            let (g, rx) = send_ack(&ack_sender, user_cancel()).await;
            stop_guards.push(g);
            stop_rxs.push(rx);
            conv_sender.send(user_cancel()).await.unwrap();
        }
        other => panic!("unknown stop_mode {other}"),
    }

    let make_followup = || Event::UserMessage {
        text: "next".into(),
        llm_text: None,
        images: vec![],
        files: vec![],
        message_id: "next-input".into(),
        user_agent: None,
        skill_invocation: None,
    };

    // Optionally race a follow-up UserMessage concurrently with Stop
    let early_req = if sc.early_followup {
        Some(send_ack(&ack_sender, make_followup()).await)
    } else {
        None
    };

    // Release remaining fast tools (and optionally slow tools) so everything can settle
    fast_gate.add_permits(n);
    if sc.release_slow {
        slow_gate.add_permits(n);
    }

    // Collect stop acknowledgements; if gate_mode == 3 rejected Stop with diagnostic, retry once!
    let mut saw_injected_rejection = false;
    let mut saw_stop_settled = false;
    for rx in stop_rxs {
        let outcome = match rx.await {
            Ok(res) => res,
            Err(e) => {
                let fn_reason = *fence.tx.borrow();
                if armed_cancel_failure && fn_reason == Some("ordinary_tool_outcome_settlement") {
                    // Sibling tool outcome raced ahead of Stop and hit the injected state-update
                    // failure, which intentionally latches FatalLocalAuthorityLoss.
                    assert_eq!(
                        actor.await.unwrap(),
                        RuntimeExitDisposition::FatalLocalAuthorityLoss
                    );
                    return;
                }
                let st = state.borrow().clone();
                let actor_done = actor.is_finished();
                eprintln!(
                    "STOP_RECV_ERR={e:?} state={st:?} fence={fn_reason:?} actor_done={actor_done}"
                );
                if actor_done {
                    eprintln!("ACTOR_RESULT={:?}", actor.await);
                }
                panic!("Stop acknowledgement channel dropped: {e:?}");
            }
        };
        match outcome {
            Ok(AcknowledgedEventOutcome::Settled) => {
                saw_stop_settled = true;
            }
            Err(e) if armed_cancel_failure && e.contains("injected gated state update failure") => {
                saw_injected_rejection = true;
            }
            Err(e)
                if armed_cancel_failure
                    && *fence.tx.borrow() == Some("ordinary_tool_outcome_settlement")
                    && e.contains("fatal local authority loss") =>
            {
                assert_eq!(
                    actor.await.unwrap(),
                    RuntimeExitDisposition::FatalLocalAuthorityLoss
                );
                return;
            }
            // Known TOCTOU behavior: parent state machine rejects UserCancel in Idle or CancellingTool
            Err(e)
                if e.contains(
                    "Invalid transition: no arm for state=CancellingTool event=UserCancel",
                ) || e
                    .contains("Invalid transition: no arm for state=Idle event=UserCancel") => {}
            other => panic!("unexpected Stop outcome: {other:?}"),
        }
    }

    if armed_cancel_failure && *fence.tx.borrow() == Some("ordinary_tool_outcome_settlement") {
        assert_eq!(
            actor.await.unwrap(),
            RuntimeExitDisposition::FatalLocalAuthorityLoss
        );
        return;
    }

    if let Some(t) = gate_task {
        // Ensure gate task doesn't leak if never entered; abort after Stop settles if needed
        let _ = phoenix_time::timer::timeout(Duration::from_millis(sc.gate_hold_ms + 500), t).await;
    }

    let next_already_persisted = storage
        .get_all_messages("ordinary-batch")
        .iter()
        .any(|m| m.message_id == "next-input");
    let any_stop_settled = saw_stop_settled;
    if armed_cancel_failure
        && !any_stop_settled
        && !next_already_persisted
        && !matches!(*state.borrow(), ConvState::Idle)
        && (saw_injected_rejection || sc.stop_mode == 1)
    {
        // If gated failure rejected the first Stop (addressed or acknowledged), issue an explicit retry Stop
        let (_g, retry_stop) = send_ack(&ack_sender, user_cancel()).await;
        match retry_stop.await.unwrap() {
            Ok(AcknowledgedEventOutcome::Settled) => {}
            Err(e)
                if e.contains(
                    "Invalid transition: no arm for state=CancellingTool event=UserCancel",
                ) || e
                    .contains("Invalid transition: no arm for state=Idle event=UserCancel") => {}
            other => panic!("explicit retry Stop failed unexpectedly: {other:?}"),
        }
    }

    // Wait for Idle after Stop (note: if early_followup was already accepted, we might already be in Turn 2!)
    let mut followup_accepted = false;
    if let Some((_guard, rx)) = early_req {
        match rx.await.unwrap() {
            Ok(AcknowledgedEventOutcome::Settled) => {
                followup_accepted = true;
            }
            Err(e)
                if e.to_lowercase().contains("busy") || e.contains("Cancellation in progress") => {}
            other => panic!("unexpected early follow-up outcome: {other:?}"),
        }
    }

    if !followup_accepted {
        // Wait for Turn 1 (and any automatic steer drain) to reach Idle
        state
            .wait_for(|s| matches!(s, ConvState::Idle))
            .await
            .unwrap();

        // Check Invariant B at the Idle boundary BEFORE Turn 2: no truly leaked tool tasks
        // (Tokio's JoinHandle::abort unwinds asynchronously on another worker; allow brief unwind)
        let wait_retired = || async {
            let deadline = phoenix_time::timer::Instant::now() + Duration::from_millis(500);
            loop {
                let started_count = tools.tokens.lock().unwrap().len();
                let finished_count = tools.finished.lock().unwrap().len();
                if finished_count == started_count {
                    return;
                }
                assert!(
                    phoenix_time::timer::Instant::now() < deadline,
                    "leaked running tool task(s) even 500ms after Idle: started={started_count} finished={finished_count}"
                );
                phoenix_time::timer::sleep(Duration::from_millis(10)).await;
            }
        };
        wait_retired().await;

        // Send follow-up UserMessage; only allow busy-retry if queued_steer legitimately launched a turn
        let mut attempts = 0;
        loop {
            attempts += 1;
            let (_g, rx) = send_ack(&ack_sender, make_followup()).await;
            match rx.await.unwrap() {
                Ok(AcknowledgedEventOutcome::Settled) => break,
                Err(e)
                    if sc.queued_steer
                        && attempts < 4
                        && (e.to_lowercase().contains("busy")
                            || e.contains("Cancellation in progress")) =>
                {
                    state
                        .wait_for(|s| matches!(s, ConvState::Idle))
                        .await
                        .unwrap();
                }
                other => panic!("follow-up rejected after Idle (attempt {attempts}): {other:?}"),
            }
        }
    }

    // Wait until "next-input" has an Agent reply after it AND runtime is Idle
    loop {
        let msgs = storage.get_all_messages("ordinary-batch");
        let done = msgs
            .iter()
            .position(|m| m.message_id == "next-input")
            .is_some_and(|pos| {
                msgs[pos + 1..]
                    .iter()
                    .any(|m| m.message_type == MessageType::Agent)
            })
            && matches!(*state.borrow(), ConvState::Idle);
        if done {
            break;
        }
        tokio::select! {
            res = state.changed() => { res.unwrap(); }
            () = phoenix_time::timer::sleep(Duration::from_millis(20)) => {}
        }
    }

    // Check no leaked tool tasks at final Idle too (bounded unwind wait)
    {
        let deadline = phoenix_time::timer::Instant::now() + Duration::from_millis(500);
        loop {
            let started_count = tools.tokens.lock().unwrap().len();
            let finished_count = tools.finished.lock().unwrap().len();
            if finished_count == started_count {
                break;
            }
            assert!(
                phoenix_time::timer::Instant::now() < deadline,
                "leaked running tool task(s) even 500ms after final Idle: started={started_count} finished={finished_count}"
            );
            phoenix_time::timer::sleep(Duration::from_millis(10)).await;
        }
    }

    drop(stop_guards);
    drop(steer_keep);

    events.send(Event::Shutdown).await.unwrap();
    assert_eq!(
        actor.await.unwrap(),
        RuntimeExitDisposition::CoordinatedShutdown
    );
    assert!(
        !fence.fatal_authority_loss_is_latched(),
        "fatal authority fence unexpectedly latched"
    );

    // === INVARIANT CHECKS ON PERSISTED TRANSCRIPT & LLM REQUESTS ===
    let messages = storage.get_all_messages("ordinary-batch");
    let next_pos = messages
        .iter()
        .position(|m| m.message_id == "next-input")
        .expect("accepted next-input missing from persisted history");

    // Invariant D: next-input appears exactly once
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.message_id == "next-input")
            .count(),
        1,
        "duplicate next-input in history"
    );

    // Invariant E: no stale Tool or Error messages after next-input
    for msg in &messages[next_pos + 1..] {
        assert_ne!(
            msg.message_type,
            MessageType::Tool,
            "stale Tool message leaked after next-input: {msg:?}"
        );
        assert_ne!(
            msg.message_type,
            MessageType::Error,
            "unexpected Error message after next-input: {msg:?}"
        );
    }
    assert!(
        !messages
            .iter()
            .any(|m| m.message_type == MessageType::Error),
        "unexpected Error message in transcript: {messages:?}"
    );

    // Invariant A: exact n Tool results in exact source order call-0..call-(n-1)
    let results: Vec<_> = messages
        .iter()
        .filter_map(|m| match &m.content {
            MessageContent::Tool(t) => Some(t),
            _ => None,
        })
        .collect();
    assert_eq!(
        results.len(),
        n,
        "expected {n} tool results, got {}: {results:?}",
        results.len()
    );
    let mut saw_cancelled_or_skipped = false;
    for (i, r) in results.iter().enumerate() {
        assert_eq!(
            r.tool_use_id,
            format!("call-{i}"),
            "tool results out of source order: {results:?}"
        );
        let text = r.content();
        let is_cancel_sentinel =
            text == "Cancelled by user" || text == "Skipped due to cancellation";
        if is_cancel_sentinel {
            saw_cancelled_or_skipped = true;
            assert!(
                !r.is_error,
                "cancellation sentinel must retain is_error=false: {r:?}"
            );
            continue;
        }
        match sc.tools[i] {
            ToolKind::FastOk => {
                assert_eq!(text, "completed fast-ok");
                assert!(!r.is_error);
            }
            ToolKind::FastFail => {
                assert_eq!(text, "independent fast failure");
                assert!(r.is_error);
            }
            ToolKind::Slow => {
                assert!(
                    (text == "completed slow-command" && !r.is_error)
                        || (text == "cancelled" && r.is_error),
                    "unexpected Slow result: {r:?}"
                );
            }
            ToolKind::Stubborn => {
                assert_eq!(text, "completed stubborn-command");
                assert!(!r.is_error);
            }
            ToolKind::Wait => {
                assert!(
                    (text == "completed held-wait" && !r.is_error)
                        || (text == "cancelled" && r.is_error)
                        || text.to_lowercase().contains("wait")
                        || text.to_lowercase().contains("running")
                        || text.to_lowercase().contains("handle"),
                    "unexpected Wait result: {r:?}"
                );
            }
        }
    }

    // Invariant C: at most one degraded-cancellation notice
    let degraded_notices = messages
        .iter()
        .filter(|m| {
            matches!(&m.content, MessageContent::System(s) if s.text.starts_with("Cancellation completed."))
        })
        .count();
    assert!(
        degraded_notices <= 1,
        "duplicate degraded-cancellation notices: {degraded_notices}"
    );

    // Invariant F: queued steering never lost and never duplicated
    let steer_in_history = messages
        .iter()
        .filter(|m| m.message_id == "queued-instruction")
        .count();
    let steer_in_queue = storage.get_steering_queue("ordinary-batch").len();
    if sc.queued_steer {
        assert_eq!(
            steer_in_history + steer_in_queue,
            1,
            "queued steer lost or duplicated: history={steer_in_history} queue={steer_in_queue}"
        );
    }

    // Invariant H: no phantom model tail after a cancelled tool round, and valid tool_result sets in LLM requests
    let requests = llm.recorded_requests();
    if saw_cancelled_or_skipped {
        let max_legal = 2 + steer_in_history;
        assert!(
            requests.len() <= max_legal,
            "cancelled round leaked an extra LLM request: got {} > {max_legal}",
            requests.len()
        );
    }
    for req in &requests {
        let mut seen_ids = HashSet::new();
        for msg in &req.messages {
            for block in &msg.content {
                if let ContentBlock::ToolResult { tool_use_id, .. } = block {
                    assert!(
                        seen_ids.insert(tool_use_id.clone()),
                        "duplicate tool_use_id {tool_use_id} sent to LLM"
                    );
                }
            }
        }
    }
}
