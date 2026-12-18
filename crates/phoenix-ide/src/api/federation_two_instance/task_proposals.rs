//! Two-instance end-to-end coverage of Coordinator task-proposal review:
//! local and federated, current versus stale occurrence, replay, authority
//! and routing failures, and an older peer without the capability.

use super::*;
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_core::domain::sm_state::ConvState;
use phoenix_core::domain::task_approval::{ProposalOccurrence, ReviewedProposal};
use phoenix_core::task_source::{Priority, TaskSource};
use phoenix_tools::{Tool, ToolContext};
use serde_json::{json, Value};

mod decision_contract;

const BODY: &str = "# Plan\n\nShip the thing.\n";

fn reviewed(message: &str, tool: &str) -> ReviewedProposal {
    ReviewedProposal::capture(
        ProposalOccurrence::capture(message, tool).unwrap(),
        &TaskSource::detect("plan.md").unwrap(),
        BODY,
    )
}

async fn set_pending(instance: &TestInstance, transcript: &str, reviewed: ReviewedProposal) {
    instance
        .state
        .db
        .update_conversation_state(
            transcript,
            &ConvState::AwaitingTaskApproval {
                task_file: "plan.md".into(),
                title: "Plan".into(),
                priority: Priority::P1,
                plan: BODY.into(),
                reviewed_proposal: Some(reviewed),
            },
        )
        .await
        .unwrap();
}

pub(super) async fn conversation(instance: &TestInstance, id: &str) -> ProductConversationId {
    instance
        .state
        .db
        .create_conversation(id, id, "/tmp", true, None, None)
        .await
        .unwrap()
        .product_conversation_id
}

pub(super) fn tool(instance: &TestInstance, name: &str) -> Arc<dyn Tool> {
    let db = instance.state.db.clone();
    let service =
        crate::api::global_read::GlobalReadService::new(db.clone(), Arc::new(db.fts_retriever()));
    let send_chat = Arc::new(crate::send_chat_service::SendChatApplicationService::new(
        db.clone(),
        instance.state.runtime.clone(),
    ));
    let handles = Arc::new(crate::tools::BashHandleRegistry::new());
    let load = crate::api::work_scope_load::WorkScopeLoadService::new(
        &handles,
        crate::api::resource_monitor::ResourceMonitor::new(),
        phoenix_terminal::ActiveTerminals::new(),
    );
    crate::coordinator_tools::tools(
        service,
        send_chat,
        load,
        &db,
        Some(crate::api::federation::gate::test_federation()),
    )
    .into_iter()
    .find(|candidate| candidate.name() == name)
    .unwrap_or_else(|| panic!("Coordinator registry must expose {name}"))
}

pub(super) async fn coordinator_transcript(instance: &TestInstance) -> String {
    instance
        .state
        .db
        .get_or_create_coordinator(None, phoenix_core::llm_language::LlmLanguage::default())
        .await
        .unwrap()
        .id
}

pub(super) fn context(transcript: &str, call: &str) -> ToolContext {
    super::query::test_context_for(transcript)
        .with_svg_assistant_message_id("coordinator-assistant")
        .with_tool_use_id(call)
}

pub(super) fn parsed(output: &phoenix_tools::ToolOutput) -> Value {
    serde_json::from_str(output.output())
        .unwrap_or_else(|_| panic!("tool output is JSON: {}", output.output()))
}

fn guard_json(inspection: &Value) -> Value {
    inspection["guard"].clone()
}

async fn inspect(
    instance: &TestInstance,
    transcript: &str,
    product: &ProductConversationId,
    selector: Option<&str>,
) -> phoenix_tools::ToolOutput {
    let mut input = json!({"product_conversation_id": product});
    if let Some(selector) = selector {
        input["instance"] = json!(selector);
    }
    tool(instance, "inspect_task_proposal")
        .run(input, context(transcript, "inspect-call"))
        .await
}

#[allow(clippy::too_many_arguments)]
async fn decide(
    instance: &TestInstance,
    transcript: &str,
    call: &str,
    product: &ProductConversationId,
    target_transcript: &str,
    guard: &Value,
    action: &str,
    selector: Option<&str>,
) -> phoenix_tools::ToolOutput {
    let mut input = json!({
        "product_conversation_id": product,
        "transcript_id": target_transcript,
        "guard": guard,
        "decision": {"action": action},
    });
    if let Some(selector) = selector {
        input["instance"] = json!(selector);
    }
    tool(instance, "decide_task_proposal")
        .run(input, context(transcript, call))
        .await
}

async fn is_pending(instance: &TestInstance, transcript: &str) -> bool {
    matches!(
        instance
            .state
            .db
            .get_conversation(transcript)
            .await
            .unwrap()
            .state,
        ConvState::AwaitingTaskApproval { .. }
    )
}

#[tokio::test]
async fn remote_selector_never_runs_the_local_action() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    a.connect_to(&b).await;
    let coordinator = coordinator_transcript(&a).await;
    // Only the caller holds this proposal; falling back would decide it.
    let product = conversation(&a, "shared").await;
    set_pending(&a, "shared", reviewed("assistant-1", "tool-1")).await;
    let guard = json!({
        "occurrence": {"assistant_message_id": "assistant-1", "tool_use_id": "tool-1"},
        "body_sha256": reviewed("assistant-1", "tool-1").body_sha256,
    });
    for selector in ["missing-peer", "isolated receiver"] {
        let output = decide(
            &a,
            &coordinator,
            "call",
            &product,
            "shared",
            &guard,
            "reject",
            Some(selector),
        )
        .await;
        assert!(!output.is_success(), "{selector}: {}", output.output());
        assert!(
            is_pending(&a, "shared").await,
            "{selector} fell back locally"
        );
    }
    let self_id = a.state.db.instance_id().await.unwrap().to_string();
    let output = decide(
        &a,
        &coordinator,
        "call",
        &product,
        "shared",
        &guard,
        "reject",
        Some(&self_id),
    )
    .await;
    assert!(!output.is_success());
    assert!(is_pending(&a, "shared").await);
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn a_peer_without_the_capability_is_reported_and_nothing_runs_locally() {
    let a = TestInstance::start().await;
    let older = TestInstance::start_with_router(true, |_state| axum::Router::new()).await;
    a.connect_to(&older).await;
    let older_id = older.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&a, "local-plan").await;
    set_pending(&a, "local-plan", reviewed("assistant-1", "tool-1")).await;

    let output = inspect(&a, &coordinator, &product, Some(&older_id)).await;
    assert!(!output.is_success());
    assert!(
        output.output().contains("peer_lacks_capability"),
        "{}",
        output.output()
    );
    let guard = json!({
        "occurrence": {"assistant_message_id": "assistant-1", "tool_use_id": "tool-1"},
        "body_sha256": reviewed("assistant-1", "tool-1").body_sha256,
    });
    let output = decide(
        &a,
        &coordinator,
        "call",
        &product,
        "local-plan",
        &guard,
        "approve",
        Some(&older_id),
    )
    .await;
    assert!(!output.is_success());
    assert!(output.output().contains("peer_lacks_capability"));
    assert!(is_pending(&a, "local-plan").await);
    older.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn a_revoked_peer_is_refused_and_changes_nothing() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    a.connect_to(&b).await;
    let b_id = b.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&b, "revoked-plan").await;
    let current = reviewed("assistant-1", "tool-1");
    set_pending(&b, "revoked-plan", current.clone()).await;
    b.state
        .db
        .revoke_federation_enrollment(a.state.db.instance_id().await.unwrap())
        .await
        .unwrap();
    let guard = json!({
        "occurrence": {"assistant_message_id": "assistant-1", "tool_use_id": "tool-1"},
        "body_sha256": current.body_sha256,
    });
    let output = decide(
        &a,
        &coordinator,
        "call",
        &product,
        "revoked-plan",
        &guard,
        "reject",
        Some(&b_id),
    )
    .await;
    assert!(!output.is_success(), "{}", output.output());
    assert!(is_pending(&b, "revoked-plan").await);
    let output = inspect(&a, &coordinator, &product, Some(&b_id)).await;
    assert!(!output.is_success());
    b.stop().await;
    a.stop().await;
}

#[tokio::test]
async fn local_tools_refuse_non_coordinator_callers() {
    let a = TestInstance::start().await;
    let coordinator = coordinator_transcript(&a).await;
    let product = conversation(&a, "local-review").await;
    let current = reviewed("assistant-1", "tool-1");
    set_pending(&a, "local-review", current).await;

    let inspection = parsed(&inspect(&a, &coordinator, &product, None).await);
    assert_eq!(inspection["state"], "pending");
    let guard = guard_json(&inspection);

    // A transcript that is not the current Coordinator cannot decide.
    conversation(&a, "ordinary-caller").await;
    let output = decide(
        &a,
        "ordinary-caller",
        "call",
        &product,
        "local-review",
        &guard,
        "reject",
        None,
    )
    .await;
    assert!(!output.is_success(), "{}", output.output());
    assert!(output.output().contains("only the current Coordinator"));
    assert!(is_pending(&a, "local-review").await);

    a.stop().await;
}

#[tokio::test]
async fn remote_inspection_withholds_credentials_and_refuses_oversize_plans() {
    let a = TestInstance::start().await;
    let b = TestInstance::start().await;
    a.connect_to(&b).await;
    let b_id = b.state.db.instance_id().await.unwrap().to_string();
    let coordinator = coordinator_transcript(&a).await;

    let credential = format!("phx_peer_{}", "a".repeat(43));
    let leaky_plan = format!("# Plan\n\nUse {credential}\n");
    let leaky = conversation(&b, "leaky-plan").await;
    let large = conversation(&b, "large-plan").await;
    for (transcript, plan) in [
        ("leaky-plan", leaky_plan.clone()),
        // Every quote doubles in JSON, so the serialized form passes the cap.
        ("large-plan", "\"".repeat(60 * 1024)),
    ] {
        b.state
            .db
            .update_conversation_state(
                transcript,
                &ConvState::AwaitingTaskApproval {
                    task_file: "plan.md".into(),
                    title: "Plan".into(),
                    priority: Priority::P1,
                    plan: plan.clone(),
                    reviewed_proposal: Some(ReviewedProposal::capture(
                        ProposalOccurrence::capture("assistant-1", "tool-1").unwrap(),
                        &TaskSource::detect("plan.md").unwrap(),
                        &plan,
                    )),
                },
            )
            .await
            .unwrap();
    }

    let withheld = inspect(&a, &coordinator, &leaky, Some(&b_id)).await;
    assert!(withheld.is_success(), "{}", withheld.output());
    assert_eq!(parsed(&withheld)["state"], "withheld");
    assert!(!withheld.output().contains(&credential));
    assert!(parsed(&withheld).get("body").is_none());

    let refused = inspect(&a, &coordinator, &large, Some(&b_id)).await;
    assert_eq!(
        parsed(&refused)["state"],
        "withheld",
        "{}",
        refused.output()
    );
    assert!(
        refused.output().contains("too large"),
        "{}",
        refused.output()
    );
    assert!(refused.output().len() < crate::runtime::executor::MAX_TOOL_OUTPUT_BYTES);
    let local = inspect(&b, &coordinator_transcript(&b).await, &large, None).await;
    assert_eq!(
        parsed(&local)["state"],
        "withheld",
        "a local Coordinator is bounded the same way"
    );

    b.stop().await;
    a.stop().await;
}
