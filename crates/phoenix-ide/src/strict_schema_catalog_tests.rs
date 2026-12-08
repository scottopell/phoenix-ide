//! Strict-schema regression coverage for ordinary-conversation and
//! sub-agent tool catalogs.
//!
//! `coordinator_tools.rs` already checks the Coordinator catalog. This
//! module covers the catalogs `runtime.rs`'s ordinary (non-coordinator,
//! non-sub-agent) conversation branch assembles -- the branch that adds
//! `slack_gateway_reply` when a product conversation has an explicit
//! Slack-gateway binding -- plus the sub-agent catalogs, using the same
//! [`phoenix_core::domain::strict_tool_schema::assert_strict_schema_compatible`]
//! check the Coordinator test uses.
#![cfg(test)]

use crate::api::global_read::GlobalReadService;
use crate::db::Database;
use crate::runtime::RuntimeManager;
use crate::send_chat_service::SendChatApplicationService;
use phoenix_core::domain::llm_types::ToolDefinition;
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_core::domain::strict_tool_schema::assert_strict_schema_compatible;
use phoenix_core::platform::PlatformCapability;
use phoenix_tools::{ExploreToolPolicy, ToolRegistry};
use std::sync::Arc;

fn assert_catalog_strict_schema_compatible(definitions: &[ToolDefinition]) {
    assert!(!definitions.is_empty(), "catalog must not be empty");
    for definition in definitions {
        assert_strict_schema_compatible(&definition.name, &definition.input_schema);
    }
}

async fn test_runtime() -> (Database, Arc<RuntimeManager>) {
    let db = Database::open_in_memory().await.unwrap();
    let runtime = Arc::new(RuntimeManager::new(
        db.clone(),
        Arc::new(phoenix_llm::ModelRegistry::new_empty()),
        PlatformCapability::None {
            details: "test".to_string(),
        },
        Arc::new(crate::tools::mcp::McpClientManager::new()),
        None,
    ));
    (db, runtime)
}

/// Builds the same tool set `runtime.rs`'s ordinary (non-coordinator,
/// non-sub-agent) `ToolRegistry` branch assembles for a Direct-mode
/// conversation: `ToolRegistry::writing_parent` plus the predecessor,
/// reminder, and self-close host-bound tools, with `slack_gateway_reply`
/// added only when an explicit Slack-gateway binding is present -- the
/// exact condition that gated the production `uniqueItems` failure.
async fn ordinary_conversation_definitions(with_slack_gateway_reply: bool) -> Vec<ToolDefinition> {
    let (db, runtime) = test_runtime().await;
    let product = ProductConversationId::parse("test-product").unwrap();
    let retriever = Arc::new(db.fts_retriever());
    let global_read = GlobalReadService::new(db.clone(), retriever);
    let send_chat = Arc::new(SendChatApplicationService::new(db.clone(), runtime.clone()));
    let writing_tools = crate::coordinator_tools::writing_tools(global_read.clone(), send_chat);
    let predecessor_tool = crate::coordinator_tools::previous_transcripts_tool(
        global_read,
        product.clone(),
        "test-transcript".into(),
    );
    let reminder_tool = crate::reminder_service::tool(&runtime, "test-transcript".into());
    let close_tool =
        crate::coordinator_tools::close_conversation::self_close_tool(&runtime, product.clone());
    let registry = ToolRegistry::writing_parent(vec![], writing_tools)
        .unwrap()
        .try_with_host_bound_tool(predecessor_tool)
        .unwrap()
        .try_with_host_bound_tool(reminder_tool)
        .unwrap()
        .try_with_host_bound_tool(close_tool)
        .unwrap();
    let registry = if with_slack_gateway_reply {
        registry
            .try_with_host_bound_tool(crate::slack_gateway::reply::tool(db, product.to_string()))
            .unwrap()
    } else {
        registry
    };
    registry.definitions()
}

#[tokio::test]
async fn ordinary_conversation_catalog_uses_supported_schema_composition() {
    assert_catalog_strict_schema_compatible(&ordinary_conversation_definitions(false).await);
}

/// Reproduces the exact production failure: an explicit Slack-gateway
/// conversation's catalog includes `slack_gateway_reply`, whose schema must
/// stay free of `OpenAI` Responses strict-mode unimplemented keywords (it
/// previously declared `uniqueItems`, rejected on turn 1 for Codex/Responses
/// models).
#[tokio::test]
async fn ordinary_conversation_catalog_with_slack_gateway_reply_uses_supported_schema_composition()
{
    let definitions = ordinary_conversation_definitions(true).await;
    assert!(
        definitions.iter().any(|d| d.name == "slack_gateway_reply"),
        "fixture must include slack_gateway_reply to exercise the regression"
    );
    assert_catalog_strict_schema_compatible(&definitions);
}

#[tokio::test]
async fn explore_catalog_uses_supported_schema_composition() {
    let sandboxed_policy = ExploreToolPolicy::from_platform(&PlatformCapability::Nono {
        platform: "test".to_string(),
        details: "test".to_string(),
    });
    assert!(sandboxed_policy.has_sandboxed_bash());
    for registry in [
        ToolRegistry::explore_no_sandbox("tasks", vec![]),
        ToolRegistry::explore_with_sandbox("tasks", vec![], sandboxed_policy),
    ] {
        assert_catalog_strict_schema_compatible(&registry.definitions());
    }
}

/// `runtime.rs`'s ordinary branch attaches `slack_gateway_reply` to whichever
/// base registry `ordinary_parent_registry` produced, regardless of
/// `ConvMode` -- an Explore-mode conversation on a Slack-bound product is a
/// structurally reachable combination distinct from the Direct-mode fixture
/// above, since `try_with_host_bound_tool` only checks name collisions and
/// appends without transforming the base registry's schemas.
#[tokio::test]
async fn explore_catalog_with_slack_gateway_reply_uses_supported_schema_composition() {
    let db = Database::open_in_memory().await.unwrap();
    let product = ProductConversationId::parse("test-product").unwrap();
    let registry = ToolRegistry::explore_no_sandbox("tasks", vec![])
        .try_with_host_bound_tool(crate::slack_gateway::reply::tool(db, product.to_string()))
        .unwrap();
    let definitions = registry.definitions();
    assert!(
        definitions.iter().any(|d| d.name == "slack_gateway_reply"),
        "fixture must include slack_gateway_reply to exercise the regression"
    );
    assert_catalog_strict_schema_compatible(&definitions);
}

#[tokio::test]
async fn subagent_catalogs_use_supported_schema_composition() {
    for registry in [
        ToolRegistry::for_subagent_work(),
        ToolRegistry::for_subagent_explore_with_sandbox(),
        ToolRegistry::for_subagent_explore_no_sandbox(),
    ] {
        assert_catalog_strict_schema_compatible(&registry.definitions());
    }
}
