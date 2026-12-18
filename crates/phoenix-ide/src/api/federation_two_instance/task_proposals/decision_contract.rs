use super::*;
use crate::api::federation::task_proposals::MAX_FEEDBACK_BYTES;
use crate::db::ConvMode;
use phoenix_core::domain::db_schema::{InputOrigin, MessageContent};
use phoenix_db::TaskDecisionSourceKey;
use phoenix_tools::ToolOutput;

struct ReviewRoute<'a> {
    caller: &'a TestInstance,
    destination: &'a TestInstance,
    coordinator: String,
    selector: Option<&'a str>,
}

impl ReviewRoute<'_> {
    fn destination_db(&self) -> &crate::db::Database {
        &self.destination.state.db
    }

    async fn inspect(&self, product: &ProductConversationId) -> Value {
        let output = inspect(self.caller, &self.coordinator, product, self.selector).await;
        assert!(output.is_success(), "{}", output.output());
        parsed(&output)
    }

    async fn decide(&self, call: &str, mut input: Value) -> ToolOutput {
        if let Some(selector) = self.selector {
            input
                .as_object_mut()
                .unwrap()
                .entry("instance")
                .or_insert_with(|| json!(selector));
        }
        tool(self.caller, "decide_task_proposal")
            .run(input, context(&self.coordinator, call))
            .await
    }

    async fn outcome(&self, call: &str, input: Value, expected: &str) -> Value {
        let output = self.decide(call, input).await;
        assert!(output.is_success(), "{call}: {}", output.output());
        let outcome = parsed(&output);
        assert_eq!(outcome["outcome"], expected, "{call}: {outcome}");
        outcome
    }

    async fn pending(&self, transcript: &str, proposal: ReviewedProposal) -> ProductConversationId {
        let product = conversation(self.destination, transcript).await;
        set_pending(self.destination, transcript, proposal).await;
        product
    }

    async fn assert_no_receipt(&self, call: &str) {
        let source = context(&self.coordinator, call).source_tool_call().unwrap();
        let key = TaskDecisionSourceKey {
            instance_id: self
                .caller
                .state
                .db
                .instance_id()
                .await
                .unwrap()
                .to_string(),
            transcript_id: self.coordinator.clone(),
            message_id: source.message_id,
            tool_use_id: source.tool_use_id,
        };
        let receipt = self
            .destination_db()
            .task_proposal_decision_receipt(None, &key)
            .await
            .unwrap();
        assert!(receipt.is_none(), "{call} created a receipt: {receipt:?}");
    }

    async fn assert_unchanged(&self, transcript: &str, expected: &ConvState, call: &str) {
        assert_eq!(
            state(self.destination, transcript).await,
            *expected,
            "{call}"
        );
        assert!(
            self.destination_db()
                .get_messages(transcript)
                .await
                .unwrap()
                .is_empty(),
            "{call} wrote a message"
        );
        self.assert_no_receipt(call).await;
    }

    async fn decision_message(&self, transcript: &str, call: &str) -> crate::db::Message {
        let messages = self
            .destination_db()
            .get_messages(transcript)
            .await
            .unwrap();
        let mut decisions = messages
            .into_iter()
            .filter(|message| message.message_id.starts_with("task-decision:"));
        let decision = decisions
            .next()
            .expect("the decision is recorded on the destination");
        assert!(
            decisions.next().is_none(),
            "the decision must be recorded only once"
        );
        let caller_db = &self.caller.state.db;
        let coordinator = caller_db.get_conversation(&self.coordinator).await.unwrap();
        let source_call = context(&self.coordinator, call)
            .source_tool_call()
            .map(Box::new);
        let expected = if self.selector.is_some() {
            InputOrigin::RemoteCoordinator {
                instance_id: caller_db.instance_id().await.unwrap(),
                product_conversation_id: coordinator.product_conversation_id,
                transcript_id: coordinator.id,
                source_call,
            }
        } else {
            InputOrigin::InternalConversation {
                product_conversation_id: coordinator.product_conversation_id,
                transcript_id: coordinator.id,
                source_call,
            }
        };
        assert_eq!(decision.origin, expected);
        decision
    }
}

async fn state(instance: &TestInstance, transcript: &str) -> ConvState {
    instance
        .state
        .db
        .get_conversation(transcript)
        .await
        .unwrap()
        .state
}

fn request(inspection: &Value, mut input: Value) -> Value {
    for name in ["product_conversation_id", "transcript_id", "guard"] {
        input[name] = inspection[name].clone();
    }
    input
}

#[tokio::test]
async fn decision_contract_on_this_instance() {
    let instance = TestInstance::start().await;
    verify_contract(&ReviewRoute {
        caller: &instance,
        destination: &instance,
        coordinator: coordinator_transcript(&instance).await,
        selector: None,
    })
    .await;
    instance.stop().await;
}

#[tokio::test]
async fn decision_contract_on_a_saved_peer() {
    let caller = TestInstance::start().await;
    let destination = TestInstance::start().await;
    caller.connect_to(&destination).await;
    let peer_id = destination
        .state
        .db
        .instance_id()
        .await
        .unwrap()
        .to_string();
    verify_contract(&ReviewRoute {
        caller: &caller,
        destination: &destination,
        coordinator: coordinator_transcript(&caller).await,
        selector: Some(&peer_id),
    })
    .await;
    destination.stop().await;
    caller.stop().await;
}

async fn verify_contract(route: &ReviewRoute<'_>) {
    rejects_invalid_and_stale_then_applies_reject(route).await;
    request_changes_round_trips(route).await;
    approval_keeps_its_existing_gates(route).await;
}

async fn assert_invalid_decisions(route: &ReviewRoute<'_>, inspection: &Value, before: &ConvState) {
    const PRIVATE_TEXT: &str = "feedback-that-must-not-appear-in-an-error";
    let over_limit = format!("{PRIVATE_TEXT}{}", "é".repeat(MAX_FEEDBACK_BYTES / 2));
    let invalid = [
        (
            "missing",
            json!({"decision": {"action": "request_changes"}}),
        ),
        (
            "null",
            json!({"decision": {"action": "request_changes", "feedback": null}}),
        ),
        (
            "blank",
            json!({"decision": {"action": "request_changes", "feedback": " \n\t\u{2003}"}}),
        ),
        (
            "over-byte-limit",
            json!({"decision": {"action": "request_changes", "feedback": over_limit}}),
        ),
        (
            "approve-feedback",
            json!({"decision": {"action": "approve", "feedback": PRIVATE_TEXT}}),
        ),
        (
            "reject-null-feedback",
            json!({"decision": {"action": "reject", "feedback": null}}),
        ),
        (
            "approve-null-feedback",
            json!({"decision": {"action": "approve", "feedback": null}}),
        ),
        (
            "reject-feedback",
            json!({"decision": {"action": "reject", "feedback": PRIVATE_TEXT}}),
        ),
        (
            "extra-decision-field",
            json!({"decision": {"action": "reject", "reason": PRIVATE_TEXT}}),
        ),
        ("unknown-action", json!({"decision": {"action": "force"}})),
        (
            "missing-action",
            json!({"decision": {"feedback": PRIVATE_TEXT}}),
        ),
        ("legacy-missing", json!({"decision": "request_changes"})),
        (
            "legacy-null",
            json!({"decision": "request_changes", "feedback": null}),
        ),
        (
            "legacy-blank",
            json!({"decision": "request_changes", "feedback": " \n"}),
        ),
        (
            "legacy-over-byte-limit",
            json!({"decision": "request_changes", "feedback": over_limit}),
        ),
        (
            "legacy-reject-feedback",
            json!({"decision": "reject", "feedback": PRIVATE_TEXT}),
        ),
        (
            "mixed-feedback",
            json!({"decision": {"action": "request_changes", "feedback": "nested"}, "feedback": PRIVATE_TEXT}),
        ),
        (
            "mixed-null-feedback",
            json!({"decision": {"action": "reject"}, "feedback": null}),
        ),
        (
            "mixed-root-action",
            json!({"decision": "reject", "action": "approve"}),
        ),
        (
            "extra-root-field",
            json!({"decision": {"action": "reject"}, "reason": PRIVATE_TEXT}),
        ),
        (
            "nested-instance",
            json!({"decision": {"action": "reject", "instance": "local"}}),
        ),
        (
            "null-instance",
            json!({"decision": {"action": "reject"}, "instance": null}),
        ),
    ];
    let transcript = inspection["transcript_id"].as_str().unwrap();
    for (call, fields) in invalid {
        let output = route.decide(call, request(inspection, fields)).await;
        assert!(!output.is_success(), "{call}: {}", output.output());
        assert!(
            !output.output().contains(PRIVATE_TEXT),
            "{call} echoed rejected feedback"
        );
        route.assert_unchanged(transcript, before, call).await;
    }
}

async fn rejects_invalid_and_stale_then_applies_reject(route: &ReviewRoute<'_>) {
    let transcript = "reject-plan";
    let first = reviewed("assistant-1", "tool-1");
    let product = route.pending(transcript, first.clone()).await;
    let inspection = route.inspect(&product).await;
    assert_eq!(inspection["state"], "pending");
    assert_eq!(inspection["body"], BODY);
    assert_eq!(inspection["transcript_id"], transcript);
    assert_eq!(inspection["product_conversation_id"], json!(product));
    assert_eq!(
        inspection["guard"],
        json!({"occurrence": first.occurrence, "body_sha256": first.body_sha256})
    );
    assert_invalid_decisions(
        route,
        &inspection,
        &state(route.destination, transcript).await,
    )
    .await;

    let replacement = reviewed("assistant-1", "tool-2");
    assert_eq!(first.body_sha256, replacement.body_sha256);
    set_pending(route.destination, transcript, replacement).await;
    let current = route.inspect(&product).await;
    let before = state(route.destination, transcript).await;
    let reject = json!({"decision": {"action": "reject"}});
    let stale_occurrence = request(&inspection, reject.clone());
    let mut wrong_assistant = request(&current, reject.clone());
    wrong_assistant["guard"]["occurrence"]["assistant_message_id"] = json!("other-assistant");
    let mut stale_digest = request(&current, reject.clone());
    stale_digest["guard"]["body_sha256"] = json!("0".repeat(64));
    let mut stale_transcript = request(&current, reject.clone());
    stale_transcript["transcript_id"] = json!("previous-transcript");
    for (call, input) in [
        ("old-occurrence", stale_occurrence),
        ("wrong-assistant", wrong_assistant),
        ("wrong-digest", stale_digest),
    ] {
        let outcome = route.outcome(call, input, "stale").await;
        assert_eq!(outcome["reason"], "proposal_changed");
        assert_eq!(outcome["current"], current["guard"]);
        route.assert_unchanged(transcript, &before, call).await;
    }
    let outcome = route
        .outcome("wrong-transcript", stale_transcript, "stale")
        .await;
    assert_eq!(outcome["reason"], "transcript_changed");
    assert_eq!(outcome["current_transcript_id"], transcript);
    route
        .assert_unchanged(transcript, &before, "wrong-transcript")
        .await;

    // Reuse a stale attempt's call identity; nothing claimed it permanently.
    let call = "old-occurrence";
    let outcome = route
        .outcome(call, request(&current, reject), "applied")
        .await;
    assert_eq!(outcome["decision"], "reject");
    assert_eq!(outcome["occurrence"], current["guard"]["occurrence"]);
    assert_eq!(state(route.destination, transcript).await, ConvState::Idle);
    assert_eq!(route.inspect(&product).await["state"], "not_pending");
    assert_legacy_no_feedback_replays(route, &current, call, "reject").await;
    let message = route.decision_message(transcript, call).await;
    assert!(
        matches!(message.content, MessageContent::System(system) if system.text.contains("rejected by a Coordinator"))
    );
}

async fn assert_legacy_no_feedback_replays(
    route: &ReviewRoute<'_>,
    inspection: &Value,
    call: &str,
    action: &str,
) {
    for fields in [
        json!({"decision": action}),
        json!({"decision": action, "feedback": null}),
    ] {
        let outcome = route
            .outcome(call, request(inspection, fields), "replayed")
            .await;
        assert_eq!(outcome["decision"], action);
        assert_eq!(outcome["occurrence"], inspection["guard"]["occurrence"]);
    }
}

async fn request_changes_round_trips(route: &ReviewRoute<'_>) {
    let feedback = format!("  {}\n ", "é".repeat((MAX_FEEDBACK_BYTES - 4) / 2));
    assert_eq!(feedback.len(), MAX_FEEDBACK_BYTES);
    let nested = json!({"decision": {"action": "request_changes", "feedback": feedback}});
    let legacy = json!({"decision": "request_changes", "feedback": feedback});
    for (transcript, first, retry) in [
        ("nested-feedback", nested.clone(), legacy.clone()),
        ("legacy-feedback", legacy.clone(), nested.clone()),
    ] {
        let product = route
            .pending(transcript, reviewed("assistant-2", "tool-1"))
            .await;
        let inspection = route.inspect(&product).await;
        let input = request(&inspection, first);
        let outcome = route.outcome(transcript, input.clone(), "applied").await;
        assert_eq!(outcome["decision"], "request_changes");
        assert_eq!(outcome["occurrence"], inspection["guard"]["occurrence"]);
        let message = route.decision_message(transcript, transcript).await;
        assert!(matches!(&message.content, MessageContent::User(user) if user.text == feedback));
        assert!(!is_pending(route.destination, transcript).await);

        route.outcome(transcript, input, "replayed").await;
        let mut other_shape = request(&inspection, retry);
        // An explicit local selector and a saved peer name still route as before.
        other_shape["instance"] = json!(if route.selector.is_some() {
            "isolated receiver"
        } else {
            "local"
        });
        let replay = route.outcome(transcript, other_shape, "replayed").await;
        assert_eq!(replay["decision"], "request_changes");
        assert_eq!(replay["occurrence"], inspection["guard"]["occurrence"]);

        let different_feedback =
            json!({"decision": "request_changes", "feedback": "Use a different plan"});
        let conflict = route
            .outcome(
                transcript,
                request(&inspection, different_feedback),
                "conflict",
            )
            .await;
        assert_eq!(conflict["reason"], "source_call_reused");
        assert_eq!(conflict["prior_decision"], "request_changes");
        let other_call = format!("{transcript}-other-call");
        let conflict = route
            .outcome(
                &other_call,
                request(&inspection, nested.clone()),
                "conflict",
            )
            .await;
        assert_eq!(conflict["reason"], "occurrence_decided_by_another_call");
        route.assert_no_receipt(&other_call).await;
        let after = route.decision_message(transcript, transcript).await;
        assert_eq!(after.message_id, message.message_id);
    }
}

async fn approval_keeps_its_existing_gates(route: &ReviewRoute<'_>) {
    let transcript = "approve-plan";
    let db = route.destination_db();
    let root = route.destination.tempdir.path();
    let task = root.join("plan.md");
    let product = route
        .pending(transcript, reviewed("assistant-3", "tool-1"))
        .await;
    db.update_conversation_mode_and_cwd(transcript, &ConvMode::Direct, "")
        .await
        .unwrap();
    let inspection = route.inspect(&product).await;
    assert_eq!(
        inspection["decisions"]["approve"]["availability"],
        "blocked"
    );
    assert_eq!(inspection["task_file"], "plan.md");
    let before = state(route.destination, transcript).await;
    let input = request(&inspection, json!({"decision": {"action": "approve"}}));
    let call = "approve-action";
    let refused = route.outcome(call, input.clone(), "refused").await;
    assert!(
        refused["reason"]
            .as_str()
            .unwrap()
            .contains("active WorkScope"),
        "{refused}"
    );
    route.assert_unchanged(transcript, &before, call).await;

    db.update_conversation_mode_and_cwd(transcript, &ConvMode::Direct, root.to_str().unwrap())
        .await
        .unwrap();
    std::fs::write(&task, BODY).unwrap();
    let ready = route.inspect(&product).await;
    assert_eq!(ready["decisions"]["approve"]["availability"], "ready");
    assert_eq!(ready["guard"], inspection["guard"]);
    std::fs::write(&task, format!("{BODY}\nNot reviewed.\n")).unwrap();
    let refused = route.outcome(call, input.clone(), "refused").await;
    assert!(
        refused["reason"]
            .as_str()
            .unwrap()
            .contains("no longer matches the approved plan"),
        "{refused}"
    );
    route.assert_unchanged(transcript, &before, call).await;
    assert!(db
        .get_approved_task_objective(transcript)
        .await
        .unwrap()
        .is_none());

    std::fs::write(task, BODY).unwrap();
    let outcome = route.outcome(call, input, "applied").await;
    assert_eq!(outcome["decision"], "approve");
    assert_eq!(outcome["occurrence"], inspection["guard"]["occurrence"]);
    let approved = db
        .get_approved_task_objective(transcript)
        .await
        .unwrap()
        .expect("approval published task authority on the current transcript");
    assert_eq!(approved.plan, BODY);
    assert_eq!(approved.task_file, "plan.md");
    let after = route.inspect(&product).await;
    assert_eq!(after["state"], "not_pending");
    assert_eq!(after["transcript_id"], transcript);
    assert_legacy_no_feedback_replays(route, &inspection, call, "approve").await;
    let message = route.decision_message(transcript, call).await;
    assert!(
        matches!(&message.content, MessageContent::User(user) if user.text.contains("by a Coordinator, not the user"))
    );
}
