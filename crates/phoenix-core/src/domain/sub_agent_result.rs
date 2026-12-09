use super::db_schema::ToolResult;
use super::sm_state::SubAgentOutcome;

#[must_use]
pub fn continued_child_run_id(assistant_message_id: &str, tool_use_id: &str) -> String {
    format!(
        "continued-run:{}",
        super::tool_result_identity::tool_result_message_id(assistant_message_id, tool_use_id)
    )
}

/// Summary line for a failed sub-agent. Retry-exhaustion text already reads
/// as a failure sentence (`Failed after 3 attempts …`) and is not prefixed a
/// second time.
#[must_use]
pub fn render_sub_agent_failure(error: &str) -> String {
    if error.starts_with("Failed after ") {
        error.to_owned()
    } else {
        format!("Failed: {error}")
    }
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
        SubAgentOutcome::Failure { error, .. } => render_sub_agent_failure(error),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_rendering_does_not_double_prefix() {
        assert_eq!(
            render_sub_agent_failure("Cancelled by parent"),
            "Failed: Cancelled by parent"
        );
        assert_eq!(
            render_sub_agent_failure("Failed to refresh token"),
            "Failed: Failed to refresh token"
        );
        assert_eq!(
            render_sub_agent_failure("Failed after 3 attempts: Server error 500: boom"),
            "Failed after 3 attempts: Server error 500: boom"
        );
    }

    #[test]
    fn continued_child_failure_uses_shared_rendering() {
        let outcome = SubAgentOutcome::Failure {
            error: "Failed after 1 attempt (5m 01s elapsed, 0 provider events): Network".into(),
            error_kind: crate::domain::db_schema::ErrorKind::Network,
        };
        assert_eq!(
            render_continued_child_result("child", "run", &outcome),
            "Child: child\nRun: run\nFailed after 1 attempt (5m 01s elapsed, 0 provider events): Network"
        );
    }
}
