//! Native `close_conversation` (ADR-300, REQ-WL-002f): every call runs one
//! complete Close from current state and returns closed, already closed, or the
//! full blocker inventory. Retrying is calling it again.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::runtime::close_simple::{CloseError, CloseResult};
use crate::send_chat_service::SendChatApplicationService;
use crate::tools::{Tool, ToolContext, ToolOutput};

#[cfg(test)]
pub(crate) mod legacy;

pub(super) struct CloseConversation(pub Arc<SendChatApplicationService>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    product_conversation_id: String,
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "product_conversation_id": {
                "type": "string",
                "minLength": 1,
                "description": "ProductConversation ID, transcript ID, or slug of the conversation to close."
            }
        },
        "required": ["product_conversation_id"],
        "additionalProperties": false
    })
}

fn output(product_conversation_id: &str, result: CloseResult) -> Value {
    match result {
        CloseResult::Closed => json!({
            "status": "closed",
            "product_conversation_id": product_conversation_id,
            "message": "Owned processes were stopped, the worktree was deleted, and the conversation is now in History."
        }),
        CloseResult::AlreadyClosed => json!({
            "status": "already_closed",
            "product_conversation_id": product_conversation_id
        }),
        CloseResult::Blocked {
            blockers,
            running_owned_processes,
        } => json!({
            "status": "blocked",
            "product_conversation_id": product_conversation_id,
            "blockers": blockers,
            "running_owned_processes": running_owned_processes,
            "message": "Nothing was stopped, moved, or deleted. Resolve every blocker (commit, push, or remove the content; stop the running turn), then call close_conversation again. Running owned processes are not blockers: Close stops them itself."
        }),
    }
}

fn error(error: &CloseError) -> ToolOutput {
    let code = match error {
        CloseError::NotFound(_) => "not_found",
        CloseError::LegacyAttemptActive(_) => "legacy_close_attempt_active",
        CloseError::Storage(_) => "storage_failed",
    };
    ToolOutput::error(json!({"code": code, "message": error.to_string()}).to_string())
}

#[async_trait]
impl Tool for CloseConversation {
    fn foreground_execution(&self) -> phoenix_tools::ForegroundExecution {
        phoenix_tools::ForegroundExecution::Serial
    }

    fn name(&self) -> &'static str {
        "close_conversation"
    }

    fn description(&self) -> String {
        "Close a conversation: inspect its worktree, and if nothing would be lost, stop its owned processes, delete the worktree, and move it to History. If anything would be lost (uncommitted, untracked, or ignored content such as build output, commits on no branch, a running turn, an external process writing in the worktree), nothing happens and every blocker is returned at once. Resolve them and call close_conversation again; each call starts from scratch.".into()
    }

    fn input_schema(&self) -> Value {
        schema()
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        let input =
            match serde_json::from_value::<Input>(input) {
                Ok(input) if !input.product_conversation_id.trim().is_empty() => input,
                Ok(_) => return ToolOutput::error(
                    json!({"code":"invalid_input","message":"product_conversation_id is empty"})
                        .to_string(),
                ),
                Err(parse) => {
                    return ToolOutput::error(
                        json!({"code":"invalid_input","message":parse.to_string()}).to_string(),
                    )
                }
            };
        match self
            .0
            .close_product_conversation(&ctx.conversation_id, &input.product_conversation_id)
            .await
        {
            Ok(result) => {
                ToolOutput::success(output(&input.product_conversation_id, result).to_string())
            }
            Err(close_error) => error(&close_error),
        }
    }
}

/// `close_conversation` for an ordinary conversation's own agent: closes the
/// `ProductConversation` it belongs to. Sub-agents use a separate registry and
/// never receive it.
pub(crate) struct SelfCloseConversation {
    runtime: std::sync::Weak<crate::runtime::RuntimeManager>,
    product: phoenix_core::domain::product_conversation::ProductConversationId,
}

pub(crate) fn self_close_tool(
    runtime: &Arc<crate::runtime::RuntimeManager>,
    product: phoenix_core::domain::product_conversation::ProductConversationId,
) -> Arc<dyn Tool> {
    Arc::new(SelfCloseConversation {
        runtime: Arc::downgrade(runtime),
        product,
    })
}

#[async_trait]
impl Tool for SelfCloseConversation {
    fn foreground_execution(&self) -> phoenix_tools::ForegroundExecution {
        phoenix_tools::ForegroundExecution::Serial
    }

    fn name(&self) -> &'static str {
        "close_conversation"
    }

    fn description(&self) -> String {
        "Close this conversation when its work is done: inspect its worktree, and if nothing would be lost, stop its processes, delete the worktree, and move it to History. Success ends your turn. If anything would be lost (uncommitted, untracked, or ignored content such as build output, commits on no branch, a running sub-agent, an external process writing in the worktree), nothing happens and every blocker is returned at once. Resolve them (for example rm -rf target/ after confirming it is only build output) and call close_conversation again; each call starts from scratch.".into()
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        if input.as_object().is_some_and(|fields| !fields.is_empty()) {
            return ToolOutput::error(
                json!({"code":"invalid_input","message":"close_conversation takes no arguments"})
                    .to_string(),
            );
        }
        let Some(runtime) = self.runtime.upgrade() else {
            return error(&CloseError::Storage("runtime is shutting down".into()));
        };
        match runtime
            .close_product_conversation(&ctx.conversation_id, &self.product)
            .await
        {
            Ok(result) => ToolOutput::success(output(self.product.as_str(), result).to_string()),
            Err(close_error) => error(&close_error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::close_simple::{Blocker, BlockerKind, RunningOwnedProcess};

    #[test]
    fn schema_requires_only_the_target() {
        let schema = schema();
        assert_eq!(schema["required"], json!(["product_conversation_id"]));
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"].as_object().unwrap().len(), 1);
    }

    #[test]
    fn blocked_output_lists_every_blocker_and_running_process() {
        let value = output(
            "target",
            CloseResult::Blocked {
                blockers: vec![
                    Blocker {
                        scope: "scope".into(),
                        kind: BlockerKind::Ignored,
                        item: "target/".into(),
                        detail: Some("4 entries, 120 bytes".into()),
                    },
                    Blocker {
                        scope: "scope".into(),
                        kind: BlockerKind::UnstagedChange,
                        item: "src/lib.rs".into(),
                        detail: None,
                    },
                ],
                running_owned_processes: vec![RunningOwnedProcess {
                    scope: "work:scope".into(),
                    kind: "bash".into(),
                    identity: "b-1: cargo build".into(),
                }],
            },
        );
        assert_eq!(value["status"], "blocked");
        assert_eq!(value["blockers"][0]["kind"], "ignored");
        assert_eq!(value["blockers"][0]["item"], "target/");
        assert_eq!(value["blockers"][1]["kind"], "unstaged_change");
        assert_eq!(value["running_owned_processes"][0]["kind"], "bash");
    }

    #[test]
    fn legacy_attempt_has_its_own_code() {
        let rendered = error(&CloseError::LegacyAttemptActive("attempt".into()));
        let value: Value = serde_json::from_str(rendered.output()).unwrap();
        assert_eq!(value["code"], "legacy_close_attempt_active");
    }
}
