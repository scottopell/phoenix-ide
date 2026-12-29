//! The shared domain-model closure: serializable types co-owned by the
//! db, state-machine, llm and tools layers. Lives in the base crate so those
//! layers depend *down* onto a common vocabulary instead of onto each other.

pub mod active_pr_selection;
pub mod bash_progress;
pub mod bash_types;
pub mod close;
pub mod codex_reset_credits;
pub mod conversation_goal;
pub mod coordinator_authority;
pub mod creation_protocol;
pub mod db_schema;
pub mod executing_source;
pub mod federation_subscription;
pub mod instance_identity;
pub mod kill_signal;
pub mod llm_error_kind;
pub mod llm_types;
pub mod mcp_consent;
pub mod mcp_consumer_status;
pub mod mcp_permission_comparison;
pub mod mcp_proven_recovery;
pub mod message_text;
pub mod mode_context;
pub mod observed_branch;
pub mod patch_types;
pub mod pr_display_state;
pub mod pr_feedback_status;
pub mod process_inspection;
pub mod product_conversation;
pub mod product_creation;
pub mod provider_replay;
pub mod quota_details;
pub mod reminder;
pub mod responses_replay;
pub mod retry_policy;
pub mod skill_invocation;
pub mod sm_event;
pub mod sm_state;
pub mod strict_tool_schema;
pub mod sub_agent_result;
pub mod task_approval;
pub mod tool_availability;
pub mod tool_discovery;
pub mod tool_result_identity;
pub mod tool_round;
pub mod tool_wire;
pub mod watch_goal;
pub mod work_scope_inventory;

pub mod request_capacity;
