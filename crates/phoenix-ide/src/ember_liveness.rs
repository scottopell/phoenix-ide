//! Global Ember's safety input rides ordinary durable direct-turn ownership.
#[cfg(test)]
mod tests;
use std::sync::{Arc, Mutex};

use phoenix_core::domain::reminder::ReminderTimestampUs;
use phoenix_db::{
    ember_liveness::{
        LivenessBlocker, LivenessObservation, LivenessSuppression, Quiescence, QUIESCENCE_TOOL_NAME,
    },
    workflow::LocalAuthorityResult,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    db::DbError,
    runtime::RuntimeManager,
    send_chat_service::SendChatApplicationService,
    tools::{Tool, ToolContext, ToolOutput},
};

pub(crate) const RECONCILIATION_INPUT: &str = "Ember runtime reconciliation: no effective wake source was present when this check was queued. This is a one-time system check, not a user message, a new assignment, or permission to act. Check whether already-authorized follow-through is still owed. Preserve Stop, pauses, approvals, questions, and other gates. If nothing is owed or an external dependency must act first, finish quietly.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Deferred(LivenessBlocker),
    Suppressed(LivenessSuppression),
    NoConfiguredRoute,
    ChangedBeforeAdmission,
    Accepted,
}

#[derive(Default)]
pub(crate) struct Discovery {
    last_decision: Mutex<Option<Decision>>,
}

impl Discovery {
    fn observe(&self, decision: Decision) {
        let mut last = self
            .last_decision
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *last != Some(decision) {
            tracing::debug!(?decision, "Ember liveness decision");
            *last = Some(decision);
        }
    }

    pub(crate) async fn discover(&self, runtime: &Arc<RuntimeManager>) {
        let Ok(now) = ReminderTimestampUs::parse(phoenix_time::utc_now().timestamp_micros()) else {
            return;
        };
        self.discover_at(runtime, now).await;
    }

    async fn discover_at(&self, runtime: &Arc<RuntimeManager>, now: ReminderTimestampUs) {
        let db = runtime.db();
        let candidate = match db
            .observe_ember_liveness(now, runtime.federation().is_some())
            .await
        {
            Ok(LivenessObservation::Eligible(candidate)) => candidate,
            Ok(LivenessObservation::Covered(reason)) => {
                self.observe(Decision::Deferred(reason));
                return;
            }
            Ok(LivenessObservation::Suppressed(reason)) => {
                self.observe(Decision::Suppressed(reason));
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "Ember liveness discovery could not read durable facts");
                return;
            }
        };
        if !matches!(runtime.has_ember_liveness_route(&candidate).await, Ok(true)) {
            self.observe(Decision::NoConfiguredRoute);
            return;
        }
        let service = SendChatApplicationService::new(db.clone(), runtime.clone());
        match service.accept_ember_liveness(candidate, now).await {
            Ok(Ok(())) => self.observe(Decision::Accepted),
            Ok(Err(DbError::EmberLivenessBlocked(reason))) => {
                self.observe(Decision::Deferred(reason));
            }
            Ok(Err(DbError::EmberLivenessStale | DbError::ProductConversationUnavailable(_))) => {
                self.observe(Decision::ChangedBeforeAdmission);
            }
            Ok(Err(error)) => tracing::warn!(%error, "Ember liveness direct admission failed"),
            Err(error) => {
                tracing::warn!(%error, "Ember liveness could not admit system reconciliation");
            }
        }
    }
}

struct QuiescenceTool(Arc<RuntimeManager>);

pub(crate) fn tool(runtime: &Arc<RuntimeManager>) -> Arc<dyn Tool> {
    Arc::new(QuiescenceTool(runtime.clone()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuiescenceInput {
    disposition: Quiescence,
}

#[async_trait::async_trait]
impl Tool for QuiescenceTool {
    fn foreground_execution(&self) -> phoenix_tools::ForegroundExecution {
        phoenix_tools::ForegroundExecution::Serial
    }

    fn name(&self) -> &'static str {
        QUIESCENCE_TOOL_NAME
    }

    fn description(&self) -> String {
        "Suppress Ember's one-time runtime reconciliation for this work: choose done when no follow-through is owed, or wait when a user or external dependency must act first. Does not cancel timers or watches, stop other work, suppress real input, or change authority. Only the current Global Ember execution may declare it.".into()
    }

    fn input_schema(&self) -> Value {
        json!({"type":"object", "properties":{"disposition":{"type":"string", "enum":["done","wait"]}}, "required":["disposition"], "additionalProperties":false})
    }

    async fn run(&self, input: Value, ctx: ToolContext) -> ToolOutput {
        let Ok(input) = serde_json::from_value::<QuiescenceInput>(input) else {
            return ToolOutput::error("Expected disposition: done or wait");
        };
        let Some(call) = ctx.source_tool_call() else {
            return ToolOutput::error("An exact executing Ember tool call is required");
        };
        if ctx.cancel.is_cancelled() {
            return ToolOutput::error("Ember execution was stopped");
        }
        let Ok(admitted) = self.0.acquire_local_authority_pass() else {
            return ToolOutput::error("Runtime admission is closed");
        };
        let runtime = self.0.clone();
        let result = tokio::spawn(async move {
            if ctx.cancel.is_cancelled() {
                return ToolOutput::error("Ember execution was stopped");
            }
            match runtime
                .db()
                .declare_ember_quiescence(&ctx.conversation_id, &call, input.disposition)
                .await
            {
                LocalAuthorityResult::DurableFactEstablished(Ok(true)) => ToolOutput::success(
                    "Intentional quiescence recorded for this work. Real inputs still wake Ember.",
                ),
                LocalAuthorityResult::DurableFactEstablished(Ok(false)) => {
                    ToolOutput::error("The exact Ember execution is no longer current")
                }
                LocalAuthorityResult::DurableFactEstablished(Err(error)) => {
                    ToolOutput::error(error.to_string())
                }
                LocalAuthorityResult::DurableFactUnclassified => {
                    admitted.close("ember_liveness_quiescence_unclassified");
                    ToolOutput::error("Quiescence durability could not be classified")
                }
            }
        })
        .await;
        result.unwrap_or_else(|error| {
            self.0
                .signal_fatal_local_authority("ember_liveness_quiescence_worker");
            ToolOutput::error(error.to_string())
        })
    }
}
