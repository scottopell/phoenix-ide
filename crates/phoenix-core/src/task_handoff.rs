//! Task-approval handoff payload.
//!
//! The pure-data parcel carried from an approved task to its successor
//! conversation: the exact reviewed artifact and seed plan/title used to
//! render its opening message. Lives in the base
//! crate so both the persistence layer and the runtime can reference it
//! without a cycle.

use crate::task_source::Priority;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovedTaskSnapshot {
    pub task_id: String,
    pub task_title: String,
    pub title: String,
    pub priority: Priority,
    pub plan: String,
    pub task_file: String,
    pub artifact_body: String,
}

impl ApprovedTaskSnapshot {
    #[must_use]
    pub fn seed_message(&self) -> String {
        format!(
            "Task approved. The proposed goal and direction in the agent-drafted plan below are approved — simplify implementation details or drop unnecessary safeguards if a cleaner path emerges rather than treating plan prose as immutable law.\n\n# {}\n\nPriority: {}\n\n{}",
            self.title, self.priority, self.plan
        )
    }
}

#[derive(Debug, Clone)]
pub struct TaskApprovalHandoffData {
    pub task_id: String,
    pub task_title: String,
    pub title: String,
    pub priority: Priority,
    pub plan: String,
    pub task_file: String,
    pub artifact_body: String,
}

impl From<&TaskApprovalHandoffData> for ApprovedTaskSnapshot {
    fn from(value: &TaskApprovalHandoffData) -> Self {
        Self {
            task_id: value.task_id.clone(),
            task_title: value.task_title.clone(),
            title: value.title.clone(),
            priority: value.priority,
            plan: value.plan.clone(),
            task_file: value.task_file.clone(),
            artifact_body: value.artifact_body.clone(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_message_frames_approved_plan_as_agent_drafted_direction_not_immutable_law() {
        let snapshot = ApprovedTaskSnapshot {
            task_id: "12345".into(),
            task_title: "Fix provenance".into(),
            title: "Fix provenance".into(),
            priority: Priority::P1,
            plan: "# Fix provenance\n\nSteps.".into(),
            task_file: "tasks/12345-p1-in-progress--fix-provenance.md".into(),
            artifact_body: "# Fix provenance\n\nSteps.".into(),
        };

        let seed = snapshot.seed_message();
        assert!(seed.contains("goal and direction"));
        assert!(seed.contains("agent-drafted plan"));
        assert!(seed.contains("simplify implementation details or drop unnecessary safeguards"));
        assert!(seed.contains("rather than treating plan prose as immutable law"));
        assert!(seed.contains("# Fix provenance\n\nSteps."));
    }
}
