use super::db_schema::ToolResult;
use super::sm_state::SubAgentOutcome;

#[must_use]
pub fn continued_child_run_id(assistant_message_id: &str, tool_use_id: &str) -> String {
    format!(
        "continued-run:{}",
        super::tool_result_identity::tool_result_message_id(assistant_message_id, tool_use_id)
    )
}

#[must_use]
pub fn render_continued_child_result(
    child_id: &str,
    run_id: &str,
    outcome: &SubAgentOutcome,
) -> String {
    let result = match outcome {
        SubAgentOutcome::Success { result } => format!("Completed: {result}"),
        SubAgentOutcome::ImplicitCompletion { result } => format!("Completed implicitly: {result}"),
        SubAgentOutcome::BudgetExhausted { report } => match report.as_deref() {
            Some(report) => format!("Turn budget exhausted. {report}"),
            None => "Turn budget exhausted. No progress report was submitted.".into(),
        },
        SubAgentOutcome::Failure { error, .. } => format!("Failed: {error}"),
        SubAgentOutcome::TimedOut => "Timed out.".into(),
    };
    format!("Child: {child_id}\nRun: {run_id}\n{result}")
}

#[must_use]
pub fn continued_child_result(
    tool_use_id: String,
    child_id: &str,
    run_id: &str,
    outcome: &SubAgentOutcome,
) -> ToolResult {
    let text = render_continued_child_result(child_id, run_id, outcome);
    let display = serde_json::json!({
        "type": "subagent_summary",
        "results": [{"agent_id": run_id, "child_id": child_id, "task": "Continue sub-agent", "outcome": outcome}],
    });
    ToolResult::success_with_display(tool_use_id, text, Some(display))
}
