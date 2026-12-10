//! Canonical identity for a blocking task proposal.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::task_source::TaskSource;

/// An occurrence is the assistant message AND its tool-use, not a task path or
/// a generated proposal handle. Re-proposing identical Markdown has new identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalOccurrence {
    pub assistant_message_id: String,
    pub tool_use_id: String,
}

impl ProposalOccurrence {
    /// Only the canonical transition should construct this; persisted legacy
    /// pending states have `None`, never reconstructed from transcript text.
    #[must_use]
    pub fn capture(assistant_message_id: &str, tool_use_id: &str) -> Option<Self> {
        if assistant_message_id.trim().is_empty() || tool_use_id.trim().is_empty() {
            return None;
        }
        Some(Self {
            assistant_message_id: assistant_message_id.to_owned(),
            tool_use_id: tool_use_id.to_owned(),
        })
    }
}

/// Single whole-read authority carried by a pending approval. The existing
/// state fields hold the exact reviewed body and path; no second body is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedProposal {
    pub occurrence: ProposalOccurrence,
    pub kind: ReviewedTaskKind,
    pub body_sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewedTaskKind {
    Taskmd,
    PlainMarkdown,
}

impl ReviewedProposal {
    #[must_use]
    pub fn capture(occurrence: ProposalOccurrence, source: &TaskSource, body: &str) -> Self {
        let kind = match source {
            TaskSource::Taskmd { .. } => ReviewedTaskKind::Taskmd,
            TaskSource::PlainMarkdown { .. } => ReviewedTaskKind::PlainMarkdown,
        };
        let mut body_sha256 = String::with_capacity(64);
        for byte in Sha256::digest(body.as_bytes()) {
            use std::fmt::Write as _;
            write!(body_sha256, "{byte:02x}").expect("writing to String cannot fail");
        }
        Self {
            occurrence,
            kind,
            body_sha256,
        }
    }
}

/// The occurrence and exact body a Coordinator inspected before deciding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalGuard {
    pub occurrence: ProposalOccurrence,
    pub body_sha256: String,
}

impl ProposalGuard {
    /// Pending state without a captured proposal never matches: a legacy row
    /// stays inspect-only and is never decided by inference.
    #[must_use]
    pub fn matches(&self, pending: Option<&ReviewedProposal>) -> bool {
        pending.is_some_and(|pending| {
            pending.occurrence == self.occurrence && pending.body_sha256 == self.body_sha256
        })
    }
}

/// Server-assigned identity and attribution of a decision made by a
/// Coordinator, never by the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDecisionSource {
    message_id: String,
    origin: crate::domain::db_schema::InputOrigin,
}

impl TaskDecisionSource {
    /// Only a conversation-originated input can carry a delegated decision.
    #[must_use]
    pub fn new(message_id: String, origin: crate::domain::db_schema::InputOrigin) -> Option<Self> {
        use crate::domain::db_schema::InputOrigin;
        let delegated = matches!(
            origin,
            InputOrigin::InternalConversation { .. } | InputOrigin::RemoteCoordinator { .. }
        );
        (delegated && !message_id.trim().is_empty()).then_some(Self { message_id, origin })
    }

    #[must_use]
    pub fn message_id(&self) -> &str {
        &self.message_id
    }

    #[must_use]
    pub fn origin(&self) -> &crate::domain::db_schema::InputOrigin {
        &self.origin
    }
}

/// The closed set of decisions a Coordinator may make on a pending proposal.
/// Placement is always the current conversation; compaction handoff stays a
/// human choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum DelegatedChoice {
    Approve,
    Reject,
    RequestChanges { feedback: String },
}

impl DelegatedChoice {
    #[must_use]
    pub fn kind(&self) -> DecisionKind {
        match self {
            Self::Approve => DecisionKind::Approve,
            Self::Reject => DecisionKind::Reject,
            Self::RequestChanges { .. } => DecisionKind::RequestChanges,
        }
    }
}

/// The decision without its payload, as persisted in the receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Approve,
    Reject,
    RequestChanges,
}

impl DecisionKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Reject => "reject",
            Self::RequestChanges => "request_changes",
        }
    }

    #[must_use]
    pub fn parse(label: &str) -> Option<Self> {
        match label {
            "approve" => Some(Self::Approve),
            "reject" => Some(Self::Reject),
            "request_changes" => Some(Self::RequestChanges),
            _ => None,
        }
    }
}

/// A Coordinator decision bound to the exact proposal it inspected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegatedTaskDecision {
    pub guard: ProposalGuard,
    pub source: TaskDecisionSource,
    pub choice: DelegatedChoice,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_body_sha256_preserves_fixed_width_lowercase_encoding() {
        let occurrence = ProposalOccurrence::capture("assistant", "tool").unwrap();
        let source = TaskSource::detect("plan.md").unwrap();
        let reviewed = ReviewedProposal::capture(occurrence, &source, "abc");
        assert_eq!(
            reviewed.body_sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn occurrence_changes_on_same_body_reproposal() {
        let first = ProposalOccurrence::capture("assistant-1", "tool-1").unwrap();
        let second = ProposalOccurrence::capture("assistant-2", "tool-1").unwrap();
        let source = TaskSource::detect("plan.md").unwrap();
        let a = ReviewedProposal::capture(first, &source, "# Identical\n");
        let b = ReviewedProposal::capture(second, &source, "# Identical\n");
        assert_eq!(a.body_sha256, b.body_sha256);
        assert_ne!(a.occurrence, b.occurrence);
        assert!(ProposalOccurrence::capture("", "tool").is_none());
        assert!(ProposalOccurrence::capture("assistant", " ").is_none());
    }

    #[test]
    fn reviewed_bytes_and_kind_are_distinguished() {
        let occurrence = ProposalOccurrence::capture("assistant", "tool").unwrap();
        let plain = TaskSource::detect("plan.md").unwrap();
        let taskmd = TaskSource::detect("53019-p1-ready--plan.md").unwrap();
        let a = ReviewedProposal::capture(occurrence.clone(), &plain, "# Plan\n");
        let b = ReviewedProposal::capture(occurrence.clone(), &plain, "# Plan");
        let c = ReviewedProposal::capture(occurrence, &taskmd, "# Plan\n");
        assert_ne!(a.body_sha256, b.body_sha256);
        assert_eq!(a.body_sha256, c.body_sha256);
        assert_ne!(a.kind, c.kind);
    }
}
