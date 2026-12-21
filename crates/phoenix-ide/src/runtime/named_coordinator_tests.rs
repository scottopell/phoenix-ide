use super::*;
use crate::coordinator_extensions::ExtensionRuntime;
use crate::named_coordinators::NamedCoordinators;
use crate::tools::ToolContext;
use phoenix_core::domain::product_conversation::ProductConversationId;

impl RuntimeManager {
    pub(crate) fn named_executor_for_test(
        &self,
        product: ProductConversationId,
        transcript: &str,
        name: &str,
    ) -> ToolRegistryExecutor {
        ToolRegistryExecutor::named_coordinator(
            self.db().clone(),
            Arc::clone(&self.coordinator_extensions),
            product,
            transcript.into(),
            name.into(),
        )
    }
}

pub(super) async fn provision(db: &Database, name: &str) -> (ProductConversationId, String) {
    let product = db
        .provision_named_coordinator(
            name,
            "claude-sonnet-5-5",
            crate::llm_language::LlmLanguage::default(),
            "mock",
        )
        .await
        .unwrap();
    let head = db
        .read_coordinator_product_snapshot_by_id(&product, None, 1)
        .await
        .unwrap()
        .aggregate
        .latest_transcript_row_id;
    (product, head)
}

fn activated() -> Arc<ExtensionRuntime> {
    let named = NamedCoordinators::parse(
        r#"
        version = 1
        [coordinators.helper]
        enabled = true
        instructions = "Only save a synthetic proposal."
        [coordinators.solo]
        enabled = true
        instructions = "Return a synthetic availability summary."
        "#,
    )
    .unwrap();
    ExtensionRuntime::with_named_instructions_for_test(named)
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One runtime before and after continuation.
async fn named_prompt_and_tool_dispatch_follow_the_exact_head_without_a_work_scope() {
    let mut manager = super::scope_liveness_tests::test_manager().await;
    let db = manager.db().clone();
    manager.coordinator_extensions = activated();
    let (helper, predecessor) = provision(&db, "helper").await;
    let (solo, other) = provision(&db, "solo").await;
    let original = db.get_conversation(&predecessor).await.unwrap();
    let prompt = manager
        .named_coordinator_system_prompt(&original)
        .await
        .unwrap()
        .unwrap();
    assert!(prompt.contains("Only save a synthetic proposal."));
    assert!(!prompt.contains("Return a synthetic availability summary."));
    assert_eq!(
        conversation_resource_scope(&db, &original).await.unwrap(),
        None
    );
    assert!(
        crate::resource_authority::resolve_resource_authority(&db, &original)
            .await
            .is_err()
    );
    assert!(db.coordinator_conversation_id().await.unwrap().is_none());
    assert!(manager
        .conversation_broadcaster(&predecessor)
        .await
        .scanner_kick
        .is_none());

    let executor = ToolRegistryExecutor::named_coordinator(
        db.clone(),
        Arc::clone(&manager.coordinator_extensions),
        helper.clone(),
        predecessor.clone(),
        "helper".into(),
    );
    executor.require_current_named_coordinator().await.unwrap();
    assert!(executor.definitions().await.is_empty());
    executor.upgrade_to_work_mode();
    assert!(
        executor.definitions().await.is_empty(),
        "named executor must never gain a Work registry"
    );
    let ctx = ToolContext::new_without_filesystem(
        tokio_util::sync::CancellationToken::new(),
        predecessor.clone(),
        manager.browser_sessions.clone(),
        manager.bash_handles.clone(),
        manager.llm_registry.clone(),
        manager.terminals.clone(),
        manager.tmux_registry.clone(),
        ResourceScopeKey::Unattached(predecessor.clone()),
        crate::work_scope::ResourceAuthority::Restricted,
    );
    for name in [
        "bash",
        "create_goal",
        "spawn_agents",
        "read_authority",
        "other__save_proposal",
    ] {
        let call = deny_gate::CheckedToolCall::cleared_for_test(name, serde_json::json!({}));
        let result = executor.execute(call, ctx.clone()).await.unwrap();
        assert!(
            !result.is_success(),
            "named executor resolved {name} without an extension grant"
        );
    }

    db.update_conversation_state(
        &predecessor,
        &ConvState::ContextExhausted {
            summary: "Keep the same instructions".into(),
        },
    )
    .await
    .unwrap();
    let (crate::db::ContinueOutcome::Created(successor), _) = db
        .continue_conversation_with_intent(
            &predecessor,
            crate::db::NewContinuationDispatchIntent::generated_predecessor_context(
                phoenix_workflow::ClientTurnKey::new(uuid::Uuid::new_v4().to_string()).unwrap(),
                "Keep the same instructions".into(),
            ),
        )
        .await
        .unwrap()
    else {
        panic!("expected a named successor");
    };
    assert_eq!(successor.product_conversation_id, helper);
    assert!(executor
        .require_current_named_coordinator()
        .await
        .unwrap_err()
        .contains("no longer current"));
    assert!(executor.definitions().await.is_empty());
    assert!(manager
        .named_coordinator_system_prompt(&original)
        .await
        .is_err());
    assert_eq!(
        manager
            .named_coordinator_system_prompt(&successor)
            .await
            .unwrap()
            .as_deref(),
        Some(prompt.as_str())
    );
    assert!(db
        .is_current_named_coordinator_transcript(&solo, &other)
        .await
        .unwrap());
}
