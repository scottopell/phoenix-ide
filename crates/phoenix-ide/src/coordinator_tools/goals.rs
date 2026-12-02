use std::sync::Arc;

use async_trait::async_trait;
use phoenix_core::domain::conversation_goal::GoalVersion;
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_db::conversation_goals::prepared::GoalPreparationIntent;
use phoenix_db::conversation_goals::user_commands::GoalUserResult;
use phoenix_db::conversation_goals::CoordinatorGoalWaitRequest;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::instance::RoutedTool as _;
use crate::api::GoalCommandService;
use crate::runtime::RuntimeManager;
use crate::tools::{Tool, ToolContext, ToolOutput};

#[derive(Clone, Copy)]
enum Operation {
    Prepare,
    Apply,
}

struct GoalTool {
    service: GoalCommandService,
    runtime: Arc<RuntimeManager>,
    operation: Operation,
}

struct ReadGoalTool {
    service: GoalCommandService,
    runtime: Arc<RuntimeManager>,
}

pub(super) fn tools(runtime: &Arc<RuntimeManager>) -> Vec<Arc<dyn Tool>> {
    let service = GoalCommandService::new(Arc::clone(runtime));
    let mut tools = vec![super::instance::RouteTool::boxed(ReadGoalTool {
        service: service.clone(),
        runtime: Arc::clone(runtime),
    })];
    tools.extend(
        [Operation::Prepare, Operation::Apply]
            .into_iter()
            .map(|operation| {
                super::instance::RouteTool::boxed(GoalTool {
                    service: service.clone(),
                    runtime: Arc::clone(runtime),
                    operation,
                })
            }),
    );
    tools
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadInput {
    target: String,
    #[serde(default)]
    after_version: Option<i64>,
    #[serde(default)]
    wait: Option<GoalWaitInput>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct GoalWaitInput {
    minimum_version: i64,
    timeout_seconds: u64,
}

impl GoalWaitInput {
    fn into_request(self) -> Result<CoordinatorGoalWaitRequest, String> {
        let minimum_version =
            GoalVersion::parse(self.minimum_version).map_err(|error| error.to_string())?;
        CoordinatorGoalWaitRequest::new(
            minimum_version,
            std::time::Duration::from_secs(self.timeout_seconds),
        )
        .map_err(|error| error.to_string())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareInput {
    target: String,
    action: GoalPreparationIntent,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyInput {
    action_reference: Uuid,
}

enum ApplyRecord {
    Receipt(Value),
    Outcome(Value),
}

fn classify_remote_apply_response(
    response: &crate::api::federation::RemoteApplyGoalResponse,
) -> (bool, ApplyRecord, &'static str) {
    let result = response.result;
    let (accepted, unretained, next_action) = match &result {
        crate::api::federation::RemoteGoalApplyClassification::Accepted {} => (
            true,
            false,
            "No dispatch performed. Use read_goal to inspect history.",
        ),
        crate::api::federation::RemoteGoalApplyClassification::Rejected {
            reason: crate::api::federation::RemoteGoalApplyRefusal::Unknown,
        } => (
            false,
            true,
            "Unknown action reference: no Goal or receipt changed. Prepare a new explicit action before applying.",
        ),
        crate::api::federation::RemoteGoalApplyClassification::Rejected {
            reason:
                crate::api::federation::RemoteGoalApplyRefusal::Version
                | crate::api::federation::RemoteGoalApplyRefusal::Busy
                | crate::api::federation::RemoteGoalApplyRefusal::Transition,
        } => (
            false,
            false,
            "Retained refusal: same reference will return the same refusal. Read current Goal/history and explicitly reconsider; do not automatically reprepare.",
        ),
        crate::api::federation::RemoteGoalApplyClassification::Expired {} => (
            false,
            true,
            "Preparation expired without changing the Goal or creating a receipt. Prepare a new explicit action before applying.",
        ),
    };
    let value = json!({
        "action_reference": response.action_reference,
        "result": result,
    });
    let record = if unretained {
        ApplyRecord::Outcome(value)
    } else {
        ApplyRecord::Receipt(value)
    };
    (accepted, record, next_action)
}

#[cfg(test)]
mod classify_remote_apply_response_tests {
    use super::*;
    use crate::api::federation::{
        RemoteApplyGoalResponse, RemoteGoalApplyClassification, RemoteGoalApplyRefusal,
    };
    use phoenix_core::domain::instance_identity::InstanceId;

    #[test]
    fn distinguishes_receipts_from_unretained_outcomes() {
        let make_response = |result| RemoteApplyGoalResponse {
            caller_instance_id: InstanceId::new(),
            destination_instance_id: InstanceId::new(),
            action_reference: Uuid::new_v4(),
            result,
        };

        let response = make_response(RemoteGoalApplyClassification::Accepted {});
        let (accepted, record, _) = classify_remote_apply_response(&response);
        assert!(accepted);
        assert!(matches!(record, ApplyRecord::Receipt(_)));

        let response = make_response(RemoteGoalApplyClassification::Rejected {
            reason: RemoteGoalApplyRefusal::Transition,
        });
        let (accepted, record, _) = classify_remote_apply_response(&response);
        assert!(!accepted);
        assert!(matches!(record, ApplyRecord::Receipt(_)));

        for result in [
            RemoteGoalApplyClassification::Expired {},
            RemoteGoalApplyClassification::Rejected {
                reason: RemoteGoalApplyRefusal::Unknown,
            },
        ] {
            let response = make_response(result);
            let (accepted, record, _) = classify_remote_apply_response(&response);
            assert!(!accepted);
            assert!(matches!(record, ApplyRecord::Outcome(_)));
        }
    }
}

fn target(value: &str) -> Result<ProductConversationId, String> {
    let id = value.strip_prefix("@conv:").filter(|id| !id.is_empty() && !id.chars().any(char::is_whitespace) && !id.contains('#'))
        .ok_or_else(|| "Use a stable @conv:<product-conversation-id> target returned by conversation discovery; transcript IDs and bare IDs are refused".to_string())?;
    ProductConversationId::parse(id.to_string())
        .map_err(|error| format!("Invalid stable Goal target: {error}"))
}

fn target_schema() -> Value {
    json!({"type":"string","pattern":"^@conv:[^\\s#]+$","description":"Stable ordinary conversation target returned by discovery. Not @transcript or a runtime UUID."})
}
fn text_schema() -> Value {
    json!({"type":"string","minLength":1,"pattern":"\\S"})
}

#[async_trait]
impl super::instance::RoutedTool for GoalTool {
    fn foreground_execution(&self) -> phoenix_tools::ForegroundExecution {
        phoenix_tools::ForegroundExecution::Serial
    }

    fn name(&self) -> &'static str {
        match self.operation {
            Operation::Prepare => "prepare_goal",
            Operation::Apply => "apply_goal",
        }
    }
    fn clearable(&self) -> bool {
        true
    }
    fn resolution_db(&self) -> &crate::db::Database {
        self.runtime.db()
    }
    fn federation(&self) -> Option<crate::api::federation::FederationEnabled> {
        self.runtime.federation()
    }
    fn self_peer_policy(&self) -> super::instance::SelfPeerPolicy {
        super::instance::SelfPeerPolicy::Reject
    }
    async fn authorize(&self, ctx: &ToolContext) -> Result<(), String> {
        self.service
            .authorize_coordinator(&ctx.conversation_id)
            .await
            .map_err(|error| self.refusal(error))
    }
    fn validate_before_peer_lookup(&self, input: &Value) -> Result<(), String> {
        match self.operation {
            Operation::Prepare => {
                let args: PrepareInput = serde_json::from_value(input.clone())
                    .map_err(|error| self.bad_input(&error))?;
                target(&args.target)?;
            }
            Operation::Apply => {
                let _: ApplyInput = serde_json::from_value(input.clone())
                    .map_err(|error| self.bad_input(&error))?;
            }
        }
        Ok(())
    }
    fn description(&self) -> String {
        match self.operation {
            Operation::Prepare => "Prepare an immutable Goal action against the observed saved Goal. Coordinator only. create refuses an existing Goal; replace is an explicit new Goal identity retaining old history; state updates disposition. Applying create/replace requires the target's persisted autoContinue preference to be explicitly enabled; preparation does not enable it. Returns a server-created action_reference. Remote preparation also returns an expiry and identifies the selected peer without exposing its observation; local preparation returns the frozen expected version/Goal identity. Review the returned information, then pass only action_reference to apply_goal using the same instance selector. Never invent UUIDs or versions. A conflict requires deliberate reconsideration, NOT reread-and-overwrite/reprepare. No automatic scheduling, Start/Stop, Suspended disposition, or Suspended reactivation.",
            Operation::Apply => "Apply or reconcile a previously prepared Goal action by its server-issued action_reference. Coordinator only. Never accepts target, version, authority, or replacement content. Exact retries replay the immutable accepted or refused receipt, including across restart/Coordinator continuation. New create/replace requires the target's persisted autoContinue preference to be explicitly enabled; refusal does not enable it or dispatch work. On conflict or busy refusal do NOT blindly prepare another action; read Goal/history and reconsider explicitly. Does not dispatch or schedule work, Start/Stop, or reactivate Suspended Goals.",
        }.to_owned()
    }
    fn schema_without_instance(&self) -> Value {
        match self.operation {
            Operation::Apply => {
                json!({"type":"object","properties":{"action_reference":{"type":"string","format":"uuid","description":"Copy the opaque reference returned by prepare_goal; do not generate one."}},"required":["action_reference"],"additionalProperties":false})
            }
            Operation::Prepare => {
                let objective = |operation: &str| json!({"type":"object","properties":{"operation":{"const":operation},"objective":text_schema()},"required":["operation","objective"],"additionalProperties":false});
                let reason = |state: &str| json!({"type":"object","properties":{"state":{"const":state},"reason":text_schema()},"required":["state","reason"],"additionalProperties":false});
                json!({"type":"object","properties":{"target":target_schema(),"action":{"oneOf":[objective("create"),objective("replace"),{"type":"object","properties":{"operation":{"const":"state"},"disposition":{"oneOf":[{"type":"object","properties":{"state":{"const":"underway"}},"required":["state"],"additionalProperties":false},reason("blocked"),reason("complete"),reason("exhausted")]}},"required":["operation","disposition"],"additionalProperties":false}]}},"required":["target","action"],"additionalProperties":false})
            }
        }
    }
    async fn run_routed(
        &self,
        input: Value,
        route: super::instance::Route<crate::api::federation::ResolvedPeer>,
        ctx: ToolContext,
    ) -> ToolOutput {
        match self.execute(input, &ctx, route).await {
            Ok(output) => output,
            Err(error) => ToolOutput::error(error),
        }
    }
}

#[async_trait]
impl super::instance::RoutedTool for ReadGoalTool {
    fn foreground_execution(&self) -> phoenix_tools::ForegroundExecution {
        phoenix_tools::ForegroundExecution::Serial
    }

    fn name(&self) -> &'static str {
        "read_goal"
    }
    fn nullable_instance(&self) -> bool {
        true
    }
    fn description(&self) -> String {
        "Read an ordinary conversation's saved Goal and up to 100 ordered history entries. Coordinator only. Uses stable @conv targets and follows the current transcript. after_version is only a history cursor. Omit instance or set it to exact \"local\" for this instance; otherwise a saved-peer ID or unique display name reads exactly that peer and never falls back locally. Optional wait blocks for minimum_version for 1-25 seconds and returns an authoritative satisfied or timed_out snapshot. Goal disposition is not active-execution state; this never dispatches work.".into()
    }
    fn clearable(&self) -> bool {
        true
    }
    fn schema_without_instance(&self) -> Value {
        json!({"type":"object","properties":{"target":target_schema(),"after_version":{"type":"integer","minimum":0,"description":"History cursor only; entries at or before this Goal version are omitted."},"wait":{"type":"object","properties":{"minimum_version":{"type":"integer","minimum":0},"timeout_seconds":{"type":"integer","minimum":1,"maximum":25}},"required":["minimum_version","timeout_seconds"],"additionalProperties":false}},"required":["target"],"additionalProperties":false})
    }
    fn resolution_db(&self) -> &crate::db::Database {
        self.runtime.db()
    }
    fn federation(&self) -> Option<crate::api::federation::FederationEnabled> {
        self.runtime.federation()
    }
    fn self_peer_policy(&self) -> super::instance::SelfPeerPolicy {
        super::instance::SelfPeerPolicy::Allow
    }
    async fn authorize(&self, ctx: &ToolContext) -> Result<(), String> {
        self.service
            .authorize_coordinator(&ctx.conversation_id)
            .await
            .map_err(ReadGoalTool::refusal)
    }
    async fn run_routed(
        &self,
        input: Value,
        route: super::instance::Route<crate::api::federation::ResolvedPeer>,
        ctx: ToolContext,
    ) -> ToolOutput {
        match self.read(input, &ctx, route).await {
            Ok(value) => ToolOutput::success(value.to_string()),
            Err(error) => ToolOutput::error(error),
        }
    }
}

impl ReadGoalTool {
    fn bad_input(error: &serde_json::Error) -> String {
        format!(
            "Invalid read_goal input: {error}. Read the tool schema; authority and versions are server-derived."
        )
    }

    fn refusal(error: crate::api::handlers::AppError) -> String {
        use crate::api::handlers::AppError;
        let message = match error {
            AppError::Conflict(response) => response.error,
            other @ (AppError::BadRequest(_)
            | AppError::TypedBadRequest { .. }
            | AppError::NotFound(_)
            | AppError::Forbidden(_)
            | AppError::Internal(_)
            | AppError::Unavailable(_)
            | AppError::TranscriptSnapshotChanged
            | AppError::TypedInternal { .. }
            | AppError::UnprocessableEntity(_)) => super::app_error_message(other),
        };
        format!(
            "read_goal refused: {message}. Verify current Coordinator authority and an ordinary open @conv target."
        )
    }

    async fn read(
        &self,
        input: Value,
        ctx: &ToolContext,
        route: super::instance::Route<crate::api::federation::ResolvedPeer>,
    ) -> Result<Value, String> {
        let args: ReadInput =
            serde_json::from_value(input).map_err(|error| ReadGoalTool::bad_input(&error))?;
        self.service
            .authorize_coordinator(&ctx.conversation_id)
            .await
            .map_err(ReadGoalTool::refusal)?;
        let owner = target(&args.target)?;
        let after = GoalVersion::parse(args.after_version.unwrap_or(0))
            .map_err(|error| error.to_string())?;
        match (route, args.wait) {
            (super::instance::Route::Local, None) => {
                let (current, history) = self
                    .service
                    .read_coordinator(&ctx.conversation_id, &owner, after)
                    .await
                    .map_err(ReadGoalTool::refusal)?;
                Ok(
                    json!({"target":args.target,"current":current,"history":history,"history_page_size":100,"execution_state_included":false}),
                )
            }
            (super::instance::Route::Local, Some(wait)) => {
                let wait = wait.into_request()?;
                let result = self
                    .service
                    .wait_coordinator(&ctx.conversation_id, &owner, after, wait)
                    .await
                    .map_err(ReadGoalTool::refusal)?;
                Ok(
                    json!({"target":args.target,"exact_transcript_id":result.destination_transcript_id(),"current":result.current(),"history":result.history(),"history_page_size":100,"execution_state_included":false,"wait_status":result.status()}),
                )
            }
            (super::instance::Route::Remote(peer), wait) => {
                let wait = wait.map(GoalWaitInput::into_request).transpose()?;
                let response = crate::api::federation::read_remote_goal(
                    self.runtime.db(),
                    &peer,
                    &owner,
                    after,
                    wait,
                )
                .await
                .map_err(|error| format!("read_goal remote read failed: {error}"))?;
                serde_json::to_value(response).map_err(|error| error.to_string())
            }
        }
    }
}

impl GoalTool {
    fn bad_input(&self, error: &serde_json::Error) -> String {
        format!(
            "Invalid {} input: {error}. Read the tool schema; authority and versions are server-derived.",
            self.name()
        )
    }

    fn refusal(&self, error: crate::api::handlers::AppError) -> String {
        Self::refusal_message_with_name(error, self.name())
    }

    fn refusal_message(error: crate::api::handlers::AppError) -> String {
        Self::refusal_message_with_name(error, "Goal operation")
    }

    fn refusal_message_with_name(error: crate::api::handlers::AppError, name: &str) -> String {
        use crate::api::handlers::AppError;
        let message = match error {
            AppError::Conflict(response) => response.error,
            other @ (AppError::BadRequest(_)
            | AppError::TypedBadRequest { .. }
            | AppError::NotFound(_)
            | AppError::Forbidden(_)
            | AppError::Internal(_)
            | AppError::Unavailable(_)
            | AppError::TranscriptSnapshotChanged
            | AppError::TypedInternal { .. }
            | AppError::UnprocessableEntity(_)) => super::app_error_message(other),
        };
        format!(
            "{name} refused: {message}. Verify current Coordinator authority and an ordinary open @conv target. Read Goal/history before explicitly reconsidering; do not blind-retry with a fresh preparation."
        )
    }

    async fn execute(
        &self,
        input: Value,
        ctx: &ToolContext,
        route: super::instance::Route<crate::api::federation::ResolvedPeer>,
    ) -> Result<ToolOutput, String> {
        self.service
            .authorize_coordinator(&ctx.conversation_id)
            .await
            .map_err(|error| self.refusal(error))?;

        match self.operation {
            Operation::Prepare => {
                let output = self.prepare(input, ctx, route).await?;
                Ok(ToolOutput::success(
                    serde_json::to_string(&output).map_err(|error| error.to_string())?,
                ))
            }
            Operation::Apply => self.apply(input, ctx, route).await,
        }
    }

    async fn prepare(
        &self,
        input: Value,
        ctx: &ToolContext,
        route: super::instance::Route<crate::api::federation::ResolvedPeer>,
    ) -> Result<Value, String> {
        let args: PrepareInput =
            serde_json::from_value(input).map_err(|error| self.bad_input(&error))?;
        let owner = target(&args.target)?;
        let source = ctx.source_tool_call().ok_or(
            "Missing server-bound assistant/tool invocation; cannot prepare a Goal action",
        )?;
        let turn_id = ctx.direct_turn_id().ok_or("Goal preparation requires server-bound durable turn provenance; caller-supplied execution IDs are refused")?;
        let selected_intent = args.action.clone();
        let (reference, observation, intent, expires_at_us, remote_instance_id) = match route {
            super::instance::Route::Local => {
                let action = self
                    .service
                    .prepare_coordinator(
                        &ctx.conversation_id,
                        &source,
                        &owner,
                        args.action,
                        turn_id,
                    )
                    .await
                    .map_err(|error| self.refusal(error))?;
                (
                    action.reference,
                    Some((action.observed_goal_id, action.expected_version)),
                    action.intent,
                    None,
                    None,
                )
            }
            super::instance::Route::Remote(peer) => {
                let remote_instance_id = peer.instance_id();
                let remote_intent = selected_intent;
                let runtime = Arc::clone(&self.runtime);
                let service = self.service.clone();
                let coordinator = ctx.conversation_id.clone();
                tokio::spawn(async move {
                    let _authority = runtime
                        .acquire_local_authority_pass()
                        .map_err(|()| "local authority is closed".to_owned())?;
                    let (_product_admission, source) = service
                        .admit_remote_source(&coordinator, &source, turn_id, "prepare_goal")
                        .await
                        .map_err(GoalTool::refusal_message)?;
                    service
                        .authorize_coordinator(&coordinator)
                        .await
                        .map_err(GoalTool::refusal_message)?;
                    let action = crate::api::federation::prepare_remote_goal(
                        runtime.db(),
                        &peer,
                        owner,
                        remote_intent.clone(),
                        source,
                    )
                    .await
                    .map_err(|error| format!("prepare_goal remote preparation failed: {error}"))?;
                    service
                        .authorize_coordinator(&coordinator)
                        .await
                        .map_err(GoalTool::refusal_message)?;
                    Ok::<_, String>((
                        action.action_reference,
                        None,
                        remote_intent,
                        Some(action.expires_at_us),
                        Some(remote_instance_id),
                    ))
                })
                .await
                .map_err(|error| {
                    format!("prepare_goal remote operation did not settle: {error}")
                })??
            }
        };
        let note = if remote_instance_id.is_some() {
            "Destination persisted a frozen preparation; its observation is intentionally opaque. Apply only with this reference and selected peer."
        } else {
            "Frozen observation only; Goal unchanged. Review before applying. Replacement creates a new Goal ID and preserves history."
        };
        let mut output = json!({"action_reference":reference,"target":args.target,"action":intent,"next_tool":"apply_goal","note":note});
        if let Some((observed, version)) = observation {
            output["observed_goal_id"] = json!(observed);
            output["expected_version"] = json!(version);
        }
        if let Some(expires_at_us) = expires_at_us {
            output["expires_at_us"] = json!(expires_at_us);
        }
        if let Some(instance_id) = remote_instance_id {
            output["instance_id"] = json!(instance_id);
        }
        Ok(output)
    }

    async fn apply(
        &self,
        input: Value,
        ctx: &ToolContext,
        route: super::instance::Route<crate::api::federation::ResolvedPeer>,
    ) -> Result<ToolOutput, String> {
        let args: ApplyInput =
            serde_json::from_value(input).map_err(|error| self.bad_input(&error))?;
        let (accepted, record, next_action) = match route {
            super::instance::Route::Local => {
                let receipt = self
                    .service
                    .apply_prepared(&ctx.conversation_id, args.action_reference)
                    .await
                    .map_err(|error| self.refusal(error))?;
                let accepted = matches!(receipt.result, GoalUserResult::Accepted { .. });
                let next_action = if accepted {
                    "No dispatch performed. Use read_goal to inspect history."
                } else {
                    "Retained refusal: same reference will return the same refusal. Read current Goal/history and explicitly reconsider; do not automatically reprepare."
                };
                (accepted, ApplyRecord::Receipt(json!(receipt)), next_action)
            }
            super::instance::Route::Remote(peer) => {
                let source_call = ctx.source_tool_call().ok_or(
                    "Missing server-bound assistant/tool invocation; cannot apply a Goal action",
                )?;
                let turn = ctx
                    .direct_turn_id()
                    .ok_or("Goal application requires server-bound durable turn provenance")?;
                let runtime = Arc::clone(&self.runtime);
                let service = self.service.clone();
                let coordinator = ctx.conversation_id.clone();
                let action_reference = args.action_reference;
                tokio::spawn(async move {
                    let _authority = runtime
                        .acquire_local_authority_pass()
                        .map_err(|()| "local authority is closed".to_owned())?;
                    let (_product_admission, _source) = service
                        .admit_remote_source(&coordinator, &source_call, turn, "apply_goal")
                        .await
                        .map_err(GoalTool::refusal_message)?;
                    service
                        .authorize_coordinator(&coordinator)
                        .await
                        .map_err(GoalTool::refusal_message)?;
                    let response = crate::api::federation::apply_remote_goal(
                        runtime.db(),
                        &peer,
                        action_reference,
                    )
                    .await
                    .map_err(|error| format!("apply_goal remote application failed: {error}"))?;
                    service
                        .authorize_coordinator(&coordinator)
                        .await
                        .map_err(GoalTool::refusal_message)?;
                    Ok::<_, String>(classify_remote_apply_response(&response))
                })
                .await
                .map_err(|error| format!("apply_goal remote operation did not settle: {error}"))??
            }
        };
        let mut value = json!({
            "action_reference": args.action_reference,
            "next_action": next_action
        });
        match record {
            ApplyRecord::Receipt(receipt) => value["receipt"] = receipt,
            ApplyRecord::Outcome(outcome) => value["outcome"] = outcome,
        }
        let output = serde_json::to_string(&value).map_err(|error| error.to_string())?;
        Ok(if accepted {
            ToolOutput::success(output)
        } else {
            ToolOutput::error(output)
        })
    }
}

#[cfg(test)]
mod tests;
