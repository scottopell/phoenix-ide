//! Database schema and types

use crate::domain::instance_identity::InstanceId;
use crate::domain::llm_types::ContentBlock;
use crate::domain::product_conversation::ProductConversationId;
use crate::domain::retry_policy::{
    AutoRetryPolicy, LlmAttemptTiming, LlmFailureObservation, UserResumePolicy,
    GENERIC_MAX_ATTEMPTS, OVERLOAD_MAX_ATTEMPTS,
};
pub use crate::domain::sm_state::ConvState;
use crate::work_scope::{RuntimeRole, WorkScopeId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NotificationToggle {
    Enabled,
    Disabled,
}

impl NotificationToggle {
    #[must_use]
    pub fn as_bool(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

impl From<bool> for NotificationToggle {
    fn from(value: bool) -> Self {
        if value {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

impl Serialize for NotificationToggle {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_bool(self.as_bool())
    }
}

impl<'de> Deserialize<'de> for NotificationToggle {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        bool::deserialize(deserializer).map(Self::from)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NotificationEventSettings {
    #[serde(rename = "notify_task_approval")]
    pub task_approval: NotificationToggle,
    #[serde(rename = "notify_question")]
    pub question: NotificationToggle,
    #[serde(rename = "notify_error")]
    pub error: NotificationToggle,
    #[serde(rename = "notify_idle")]
    pub idle: NotificationToggle,
    #[serde(rename = "notify_reminder")]
    pub reminder: NotificationToggle,
}

impl Default for NotificationEventSettings {
    fn default() -> Self {
        Self {
            task_approval: NotificationToggle::Enabled,
            question: NotificationToggle::Enabled,
            error: NotificationToggle::Enabled,
            idle: NotificationToggle::Enabled,
            reminder: NotificationToggle::Enabled,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NotificationSettings {
    pub enabled: NotificationToggle,
    #[serde(flatten)]
    pub events: NotificationEventSettings,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: NotificationToggle::Enabled,
            events: NotificationEventSettings::default(),
        }
    }
}

/// A string guaranteed to be non-empty at construction time.
/// Serde deserialization rejects empty strings.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct NonEmptyString(String);

impl NonEmptyString {
    /// # Errors
    /// Returns `Err` if the input string is empty.
    pub fn new(s: impl Into<String>) -> Result<Self, &'static str> {
        let s = s.into();
        if s.is_empty() {
            Err("string must not be empty")
        } else {
            Ok(Self(s))
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NonEmptyString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl AsRef<str> for NonEmptyString {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for NonEmptyString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        if s.is_empty() {
            Err(serde::de::Error::custom("string must not be empty"))
        } else {
            Ok(Self(s))
        }
    }
}

/// Validated worktree configuration fields shared by Work and Branch modes.
///
/// Not embedded via `#[serde(flatten)]` because serde's internally-tagged enums
/// don't support flatten. Exists as a logical grouping for accessor methods and
/// future extraction.
#[allow(dead_code)] // Introduced for A2/C1 phases; `worktree_config()` exercises it now
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorktreeConfig {
    pub branch_name: NonEmptyString,
    pub worktree_path: NonEmptyString,
    pub base_branch: NonEmptyString,
}

/// Conversation mode — determines tool availability and write access.
///
/// Stored as JSON in the `conv_mode` TEXT column on conversations.
/// REQ-BED-027: Conversation-level field, NOT embedded in `ConvState`.
///
/// All string fields in Work and Branch use `NonEmptyString` to make empty
/// strings structurally unrepresentable. The migration system backfills
/// legacy rows; deserialization of missing fields is now a hard error.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "mode")]
pub enum ConvMode {
    /// Read-only mode. No file writes, no bash (unless sandboxed).
    /// Opt-in "Managed" workflow: `propose_task` available, gateway to Work.
    ///
    /// `worktree_path` is `Some` for top-level managed Explore conversations
    /// (the conv runs in a dedicated worktree pre-approval) and `None` for
    /// sub-agent Explore conversations (which share the parent's working
    /// directory and have no worktree of their own). Migration 007 backfills
    /// the field for legacy top-level Explore rows.
    Explore {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree_path: Option<NonEmptyString>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_taskmd_id_hint: Option<NonEmptyString>,
    },
    /// Direct mode: full tool access, no lifecycle ceremony.
    /// Default for all new conversations (git and non-git).
    Direct,
    /// Write mode on a task branch (Managed workflow). Full tool suite with file write access.
    Work {
        /// The git branch name for this work conversation (e.g., `task-0042-fix-bug`)
        branch_name: NonEmptyString,
        /// Absolute path to the git worktree for this conversation.
        worktree_path: NonEmptyString,
        /// The branch that was checked out when the task was approved (e.g., `main`).
        /// Used as the diff comparator (View diff, abandon snapshot) and the
        /// PR base the agent is told to target.
        base_branch: NonEmptyString,
        /// The task ID assigned at approval time (e.g., "YF042").
        /// Used to locate and update the task file in `tasks/`.
        task_id: NonEmptyString,
        /// Human-readable task title (e.g., "Fix auth middleware token storage").
        task_title: NonEmptyString,
    },
    /// Branch mode: work directly on an existing branch (e.g., fix a PR).
    /// No task file, no Explore phase. Full tool access.
    /// REQ-PROJ-024
    Branch {
        /// The existing branch name (e.g., "q-branch-observer")
        branch_name: NonEmptyString,
        /// Absolute path to the git worktree
        worktree_path: NonEmptyString,
        /// The branch this worktree was created from (same as `branch_name` for Branch mode)
        base_branch: NonEmptyString,
    },
    /// Trusted write-capable child borrowing the parent's worktree without owning it.
    AttachedWorkChild,
    /// `ProductCreation` checkout detached at an immutable starting pin, with no owned branch.
    DetachedProductCreation {
        /// Absolute path to the detached worktree.
        worktree_path: NonEmptyString,
        /// Logical branch that supplied the immutable starting pin.
        base_branch: NonEmptyString,
    },
    /// Start-fresh successor for an approved task: detached at an approved
    /// commit with a dedicated worktree and task identity, but no mutable branch.
    DetachedApprovedTask {
        /// Absolute path to the git worktree for this conversation.
        worktree_path: NonEmptyString,
        /// The default branch that anchored the approved detached commit.
        base_branch: NonEmptyString,
        /// The approved task ID (e.g., "YF042").
        task_id: NonEmptyString,
        /// Human-readable task title carried from approval.
        task_title: NonEmptyString,
    },
}

impl Default for ConvMode {
    fn default() -> Self {
        Self::Explore {
            worktree_path: None,
            next_taskmd_id_hint: None,
        }
    }
}

impl ConvMode {
    /// Human-readable label for UI display
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Explore { .. } => "Explore",
            Self::Direct => "Direct",
            Self::Work { .. } => "Work",
            Self::Branch { .. } => "Branch",
            Self::AttachedWorkChild => "Work Child",
            Self::DetachedProductCreation { .. } => "Product",
            Self::DetachedApprovedTask { .. } => "Approved Task",
        }
    }

    /// The branch name if in Work or Branch mode, None otherwise.
    #[must_use]
    pub fn branch_name(&self) -> Option<&str> {
        match self {
            Self::Work { branch_name, .. } | Self::Branch { branch_name, .. } => {
                Some(branch_name.as_str())
            }
            Self::Explore { .. }
            | Self::Direct
            | Self::AttachedWorkChild
            | Self::DetachedProductCreation { .. }
            | Self::DetachedApprovedTask { .. } => None,
        }
    }

    /// The worktree path for this mode, if any.
    ///
    /// - Work/Branch always have one (typed `NonEmptyString`).
    /// - Top-level managed Explore has one (typed `Option<NonEmptyString>`,
    ///   `Some` for managed-flow rows, `None` for sub-agent Explore).
    /// - Direct never has one.
    pub fn worktree_path(&self) -> Option<&str> {
        match self {
            Self::Work { worktree_path, .. }
            | Self::Branch { worktree_path, .. }
            | Self::DetachedProductCreation { worktree_path, .. }
            | Self::DetachedApprovedTask { worktree_path, .. } => Some(worktree_path.as_str()),
            Self::Explore { worktree_path, .. } => {
                worktree_path.as_ref().map(NonEmptyString::as_str)
            }
            Self::Direct | Self::AttachedWorkChild => None,
        }
    }

    /// The base branch if in Work or Branch mode, None otherwise.
    #[must_use]
    pub fn base_branch(&self) -> Option<&str> {
        match self {
            Self::Work { base_branch, .. }
            | Self::Branch { base_branch, .. }
            | Self::DetachedProductCreation { base_branch, .. }
            | Self::DetachedApprovedTask { base_branch, .. } => Some(base_branch.as_str()),
            Self::Explore { .. } | Self::Direct | Self::AttachedWorkChild => None,
        }
    }

    /// The task ID if in Work mode, None otherwise. Branch mode has no task.
    #[must_use]
    pub fn task_id(&self) -> Option<&str> {
        match self {
            Self::Work { task_id, .. } | Self::DetachedApprovedTask { task_id, .. } => {
                Some(task_id.as_str())
            }
            Self::Explore { .. }
            | Self::Direct
            | Self::Branch { .. }
            | Self::AttachedWorkChild
            | Self::DetachedProductCreation { .. } => None,
        }
    }

    /// The task title if in Work mode, None otherwise. Branch mode has no task.
    #[must_use]
    pub fn task_title(&self) -> Option<&str> {
        match self {
            Self::Work { task_title, .. } | Self::DetachedApprovedTask { task_title, .. } => {
                Some(task_title.as_str())
            }
            Self::Explore { .. }
            | Self::Direct
            | Self::Branch { .. }
            | Self::AttachedWorkChild
            | Self::DetachedProductCreation { .. } => None,
        }
    }

    /// Extract `WorktreeConfig` from Work or Branch mode. Returns None for
    /// Explore and Direct.
    #[allow(dead_code)] // Introduced for A2/C1 phases; tested in conv_mode_tests
    #[must_use]
    pub fn worktree_config(&self) -> Option<WorktreeConfig> {
        match self {
            Self::Work {
                branch_name,
                worktree_path,
                base_branch,
                ..
            }
            | Self::Branch {
                branch_name,
                worktree_path,
                base_branch,
            } => Some(WorktreeConfig {
                branch_name: branch_name.clone(),
                worktree_path: worktree_path.clone(),
                base_branch: base_branch.clone(),
            }),
            Self::DetachedProductCreation { .. }
            | Self::DetachedApprovedTask { .. }
            | Self::AttachedWorkChild
            | Self::Explore { .. }
            | Self::Direct => None,
        }
    }
}

/// Project record — a git repository tracked by Phoenix.
///
/// REQ-PROJ-001: Keyed by resolved git repo root path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub canonical_path: String,
    pub main_ref: String,
    pub created_at: DateTime<Utc>,
    /// Derived: count of non-archived conversations in this project
    #[serde(default)]
    pub conversation_count: i64,
}

fn default_transcript_generation() -> i64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConversationCreationPhase {
    Accepted,
    Provisioning,
    Ready,
    Failed,
}

impl ConversationCreationPhase {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Provisioning => "provisioning",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub fn from_db_str(value: &str) -> Option<Self> {
        Some(match value {
            "accepted" => Self::Accepted,
            "provisioning" => Self::Provisioning,
            "ready" => Self::Ready,
            "failed" => Self::Failed,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConversationCreationIntent {
    pub cwd: String,
    #[serde(default)]
    pub model: Option<String>,
    // owned: pre-feature creation jobs had no effort; None correctly follows the model default.
    #[serde(default)]
    pub effort: Option<crate::domain::llm_types::ModelEffort>,
    // owned: pre-feature rows had no access plan; None is correct, no migration owed
    #[serde(default)]
    pub access_plan: Option<String>,
    pub text: String,
    // owned: pre-feature rows had no accepted expansion status; false correctly re-expands.
    #[serde(default)]
    pub expansion_preflighted: bool,
    // owned: pre-feature rows had no accepted expansion snapshot; None correctly re-expands.
    #[serde(default)]
    pub llm_text: Option<String>,
    // owned: pre-feature rows had no accepted skill invocation snapshot; None correctly re-expands.
    #[serde(default)]
    pub skill_invocation: Option<crate::domain::skill_invocation::SkillInvocation>,
    #[serde(skip)]
    pub message_id: String,
    #[serde(skip)]
    pub images: Vec<ImageData>,
    #[serde(skip)]
    pub files: Vec<FileAttachment>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub checkout_ref: Option<String>,
    #[serde(default)]
    pub seed_parent_id: Option<String>,
    #[serde(default)]
    pub seed_label: Option<String>,
    // owned: pre-approved-task rows had no reviewed snapshot; None is correct.
    #[serde(default)]
    pub approved_task: Option<crate::task_handoff::ApprovedTaskSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationCreationPin {
    pub exact_checkout_oid: String,
    pub logical_base: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConversationCreationJob {
    pub id: String,
    pub conversation_id: String,
    #[serde(default)]
    pub starting_pin: Option<ConversationCreationPin>,
    #[serde(default)]
    pub message_id: Option<String>,
    pub protocol: crate::domain::creation_protocol::CreationProtocolState,
    pub intent: ConversationCreationIntent,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub accepted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub provisioning_started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub failed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub error: Option<String>,
}

/// A conversation's state as a list reads it.
#[derive(Debug, Clone, PartialEq)]
pub enum ListedConvState {
    Read(Box<ConvState>),
    /// Context-exhausted and already continued: its summary was not read.
    ContinuedContextExhausted,
}

impl Serialize for ListedConvState {
    fn serialize<Ser: serde::Serializer>(&self, serializer: Ser) -> Result<Ser::Ok, Ser::Error> {
        match self {
            Self::Read(state) => state.serialize(serializer),
            Self::ContinuedContextExhausted => {
                serde_json::json!({"type": "context_exhausted"}).serialize(serializer)
            }
        }
    }
}

pub type ListedConversation = Conversation<ListedConvState>;

/// Conversation record
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation<S = ConvState> {
    pub id: String,
    pub product_conversation_id: ProductConversationId,
    pub slug: Option<String>,
    /// Human-readable title for UI display (e.g., "Fix Login Page CSS").
    /// Derived from the slug by title-casing when not set explicitly.
    #[serde(default)]
    pub title: Option<String>,
    pub cwd: String,
    pub parent_conversation_id: Option<String>,
    pub user_initiated: bool,
    pub state: S,
    pub state_updated_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub archived: bool,
    pub model: Option<String>,
    /// Explicit per-conversation effort override. `None` follows the selected
    /// model route's native default.
    #[serde(default)]
    pub effort: Option<crate::domain::llm_types::ModelEffort>,
    /// Explicit per-conversation service-tier selection. Existing rows and
    /// sub-agents default to Standard.
    #[serde(default = "crate::domain::db_schema::default_service_tier")]
    pub service_tier: crate::domain::llm_types::ServiceTier,
    /// Project this conversation belongs to (None for legacy pre-project conversations)
    #[serde(default)]
    pub project_id: Option<String>,
    /// Conversation mode — determines tool availability. Default: Explore.
    #[serde(default)]
    pub conv_mode: ConvMode,
    #[serde(default)]
    pub runtime_role: RuntimeRole,
    #[serde(
        default,
        rename = "work_scope_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub attached_work_scope_id: Option<WorkScopeId>,
    /// Desired base branch for Managed mode (set at creation, consumed at task approval).
    /// `#[serde(default)]` handles old DB rows that predate this column.
    #[serde(default)]
    pub desired_base_branch: Option<String>,
    #[serde(default)]
    pub message_count: i64,
    /// Conversation-level transcript/replica generation. Bumped when the
    /// server invalidates previously cached incremental transcript state so
    /// clients can discard stale ranges/patches and rebuild from a fresh
    /// snapshot.
    #[serde(default = "default_transcript_generation")]
    pub transcript_generation: i64,
    /// Seed parent for decorative UI breadcrumb (REQ-SEED-003). Distinct from
    /// `parent_conversation_id` above (which is sub-agent parentage); this one
    /// is set when a user-initiated conversation was spawned from another via
    /// a "seed" action. Never traversed by runtime logic.
    #[serde(default)]
    pub seed_parent_id: Option<String>,
    /// Seed label for decorative UI display (REQ-SEED-004).
    #[serde(default)]
    pub seed_label: Option<String>,
    /// Continuation pointer — if this conversation has been continued into a
    /// new conversation (REQ-BED-030), this is the continuation's id. Nullable
    /// for all conversations that have not been continued. When set, this
    /// conversation no longer owns its worktree; the continuation does.
    /// `#[serde(default)]` handles old DB rows that predate this column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continued_in_conv_id: Option<String>,
    /// LLM-facing prose language fixed at creation (e.g. `phoenix-native`,
    /// `caveman`). Chain continuations and sub-agents inherit it.
    /// `#[serde(default)]` handles old DB rows that predate this column.
    #[serde(default)]
    pub llm_language: crate::llm_language::LlmLanguage,
    /// Provenance breadcrumb for a decoupled task fork (REQ-PROJ-035): the
    /// originating conversation that proposed the fork. A raw, non-FK id that
    /// may dangle — distinct from `parent_conversation_id` (sub-agent parentage)
    /// and `continued_in_conv_id` (chain continuation), and never traversed by
    /// runtime logic. `#[serde(default)]` handles old DB rows that predate this
    /// column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_from_conversation_id: Option<String>,
}

fn default_service_tier() -> crate::domain::llm_types::ServiceTier {
    crate::domain::llm_types::ServiceTier::Standard
}

/// Derive a human-readable title from a kebab-case slug.
/// E.g., "my-test-conversation" -> "My Test Conversation"
#[must_use]
pub fn title_from_slug(slug: &str) -> String {
    slug.split('-')
        .filter(|s| !s.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(c) => {
                    let upper: String = c.to_uppercase().collect();
                    format!("{upper}{}", chars.as_str())
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Derive a kebab-case slug from a human-readable title — the inverse of
/// [`title_from_slug`]. E.g., "Fix Login Bug!" -> "fix-login-bug".
/// Any run of non-alphanumeric characters becomes a single hyphen. Returns
/// an empty string when the title has no slug-able characters; callers
/// supply their own fallback.
#[must_use]
pub fn slug_from_title(title: &str) -> String {
    title
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

#[cfg(test)]
mod slug_title_tests {
    use super::{slug_from_title, title_from_slug};

    #[test]
    fn slug_from_title_kebabs_and_lowercases() {
        assert_eq!(slug_from_title("Fix Login Bug!"), "fix-login-bug");
        assert_eq!(slug_from_title("Approve Fresh"), "approve-fresh");
        assert_eq!(
            slug_from_title("  Refactor   Auth Layer  "),
            "refactor-auth-layer"
        );
    }

    #[test]
    fn slug_from_title_empty_when_no_slugable_chars() {
        assert_eq!(slug_from_title("!!! ---"), "");
        assert_eq!(slug_from_title(""), "");
    }

    #[test]
    fn slug_and_title_round_trip_for_simple_titles() {
        // A clean lowercase prose title survives the slug -> title round trip
        // (title-casing is the only transformation).
        assert_eq!(
            title_from_slug(&slug_from_title("fix login bug")),
            "Fix Login Bug"
        );
    }
}

impl Conversation {
    /// Check if the agent is currently working (derived from `display_state`)
    #[must_use]
    pub fn is_agent_working(&self) -> bool {
        self.state.display_state() == crate::domain::sm_state::DisplayState::Working
    }

    #[must_use]
    pub fn file_root(&self) -> &str {
        self.conv_mode.worktree_path().unwrap_or(&self.cwd)
    }
}

/// Error classification for UI display.
///
/// No `Unknown` variant. Every error gets an explicit, intentional classification.
/// Adding a new error class requires handling it in every consumer — the compiler
/// forces it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum ErrorKind {
    /// Authentication failed (401, 403) - not retryable
    Auth,
    /// Transient rate-limit throttle (429) - retryable with backoff
    RateLimit,
    /// Quota window exhausted (plan-level cap, depleted credits, etc.) - not retryable
    UsageLimitReached,
    /// Network issues, connection failures - retryable
    Network,
    /// Bad request (400) - not retryable
    InvalidRequest,
    /// Provider rejected the assembled prompt under its prompt policy. The
    /// same request is not auto-retried, but the conversation accepts a fresh
    /// user turn so the user can revise or explicitly continue.
    PromptRejected,
    /// Provider returned bytes we could not parse or understand (malformed SSE
    /// event, unparseable body, unexpected content-block shape) - retryable
    InvalidResponse,
    /// Server error (5xx) - retryable
    ServerError,
    /// Selected model is at capacity (`server_is_overloaded` / `slow_down`) - capacity-policy retry
    ServerOverloaded,
    /// Request timed out - retryable
    TimedOut,
    /// Operation was cancelled - not retryable
    Cancelled,
    /// Sub-agent failed - not retryable
    SubAgentError,
    /// Context window exhausted - not retryable
    ContextExhausted,
    /// Required input and full output reservation cannot fit; input/model revision required.
    ContextCapacityConflict,
    /// Conservative local planning found reducible pressure before provider dispatch.
    PlannedContextPressure,
    /// The model stopped at the request's output-token budget (Chat
    /// `finish_reason=length`, Responses `incomplete/max_output_tokens`,
    /// Anthropic `stop_reason=max_tokens`). Not auto-retried — an unchanged
    /// request would exhaust again — but user-resumable: a revised message or
    /// settings can free output room. Distinct from `ContextExhausted`, which
    /// is not resumable.
    OutputTokensExhausted,
    /// Sub-agent exhausted its grace turn without a terminal outcome - not retryable
    TurnLimitExhausted,
    /// Content filter or safety block - not retryable
    ContentFilter,
    /// Network failure on a plan whose connectivity probe reports it
    /// unreachable. Not auto-retried; user-resumable once connectivity returns.
    ConnectivityUnavailable,
}

impl ErrorKind {
    /// Policy for runtime-initiated retry while the same turn is still in flight.
    #[must_use]
    pub fn auto_retry_policy(&self) -> AutoRetryPolicy {
        match self {
            Self::Network
            | Self::RateLimit
            | Self::ServerError
            | Self::InvalidResponse
            | Self::TimedOut => AutoRetryPolicy::Generic {
                max_attempts: GENERIC_MAX_ATTEMPTS,
            },
            Self::ServerOverloaded => AutoRetryPolicy::ServerOverloaded {
                max_attempts: OVERLOAD_MAX_ATTEMPTS,
            },
            Self::Auth
            | Self::UsageLimitReached
            | Self::InvalidRequest
            | Self::PromptRejected
            | Self::Cancelled
            | Self::SubAgentError
            | Self::ContextExhausted
            | Self::ContextCapacityConflict
            | Self::PlannedContextPressure
            | Self::OutputTokensExhausted
            | Self::TurnLimitExhausted
            | Self::ContentFilter
            | Self::ConnectivityUnavailable => AutoRetryPolicy::NoAutoRetry,
        }
    }

    #[must_use]
    pub fn is_auto_retryable(&self) -> bool {
        self.auto_retry_policy().allows_auto_retry()
    }

    /// A failed attempt of this kind that matches
    /// [`LlmAttemptTiming::is_silent_stall`] is never automatically retried.
    /// Rate limits, invalid responses and overload keep their own policies.
    #[must_use]
    pub fn is_silent_stall_failure(&self, attempt: &LlmAttemptTiming) -> bool {
        matches!(self, Self::ServerError | Self::Network | Self::TimedOut)
            && attempt.is_silent_stall()
    }

    /// [`Self::auto_retry_policy`] for one failed attempt, given its observed
    /// timing when known.
    #[must_use]
    pub fn auto_retry_policy_after(
        &self,
        observation: Option<&LlmFailureObservation>,
    ) -> AutoRetryPolicy {
        if observation.is_some_and(|observation| self.is_silent_stall_failure(&observation.attempt))
        {
            AutoRetryPolicy::NoAutoRetry
        } else {
            self.auto_retry_policy()
        }
    }

    /// Whether this error participates in the generic short retry loop exposed
    /// by the wire-level `can_auto_retry` capability. Capacity overload has its
    /// own bounded policy and is intentionally excluded.
    #[must_use]
    pub fn is_generic_auto_retryable(&self) -> bool {
        matches!(self.auto_retry_policy(), AutoRetryPolicy::Generic { .. })
    }

    /// Policy for a persisted error state accepting a user-triggered `continue`.
    #[must_use]
    pub fn user_resume_policy(&self) -> UserResumePolicy {
        match self {
            // A usage-limit window resets on a clock boundary ("try again at
            // 1:01 AM"). It remains user-resumable even though it is never
            // auto-retried; overload is also resumable after its bounded
            // automatic policy is exhausted.
            Self::Auth
            | Self::RateLimit
            | Self::Network
            | Self::ServerError
            | Self::InvalidResponse
            | Self::ServerOverloaded
            | Self::UsageLimitReached
            | Self::TimedOut
            | Self::InvalidRequest
            // An output-token-budget stop is terminal for auto-retry but the
            // user can free output room with a revised message or settings.
            | Self::OutputTokensExhausted
            | Self::ConnectivityUnavailable
            | Self::PromptRejected => UserResumePolicy::Resumable,
            Self::Cancelled
            | Self::SubAgentError
            | Self::ContextExhausted
            | Self::ContextCapacityConflict
            | Self::PlannedContextPressure
            | Self::TurnLimitExhausted
            | Self::ContentFilter => UserResumePolicy::NotResumable,
        }
    }

    #[must_use]
    pub fn is_user_resumable(&self) -> bool {
        self.user_resume_policy().allows_user_resume()
    }
}

/// Image data in a tool result message (for LLM consumption).
/// Stored as JSON in `messages.content` alongside the text output.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolContentImage {
    pub media_type: String,
    pub data: String,
}

/// Outcome of a tool execution. Replaces the contradictory `success: bool` +
/// `is_error: bool` pair — this enum makes the three meaningful states explicit
/// and the fourth (`success=false`, `is_error=false` but not cancelled) unrepresentable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolOutcome {
    Success {
        output: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        display_data: Option<serde_json::Value>,
        // serde(default): owned backward-compat decision, not a pending-migration
        // shim (task 13023). Tool-result rows in `messages.content` written
        // before the `images` feature existed genuinely carried no images, so an
        // absent key correctly deserialises to an empty vec — there is no data to
        // backfill and no migration is owed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ToolContentImage>,
        // owned: results produced before clearable previews existed had none,
        // so None is correct, no migration owed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clearable_preview: Option<Box<ClearablePreview>>,
    },
    /// Authenticated instructions from an audience-bound immutable built-in skill.
    TrustedInstructions {
        output: String,
    },
    Error {
        output: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        display_data: Option<serde_json::Value>,
        // serde(default): see `ToolOutcome::Success::images` — owned
        // backward-compat decision for pre-images rows (task 13023).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ToolContentImage>,
    },
    Cancelled {
        message: String,
    },
}

/// Tool execution result
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolResult {
    pub tool_use_id: String,
    pub outcome: ToolOutcome,
    /// Wall-clock duration of the tool execution in milliseconds.
    /// `None` for tool results that were not produced by `dispatch_tool_execution`
    /// (e.g. sub-agent summaries, `spawn_agents` placeholders).
    /// Stored here so the executor can inject it into the persisted message's
    /// `display_data` without a separate wire event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

impl ToolResult {
    #[must_use]
    pub fn success(tool_use_id: String, output: String) -> Self {
        Self {
            tool_use_id,
            outcome: ToolOutcome::Success {
                output,
                display_data: None,
                images: vec![],
                clearable_preview: None,
            },
            duration_ms: None,
        }
    }

    #[must_use]
    pub fn error(tool_use_id: String, error: String) -> Self {
        Self {
            tool_use_id,
            outcome: ToolOutcome::Error {
                output: error,
                display_data: None,
                images: vec![],
            },
            duration_ms: None,
        }
    }

    #[must_use]
    pub fn cancelled(tool_use_id: String, message: &str) -> Self {
        Self {
            tool_use_id,
            outcome: ToolOutcome::Cancelled {
                message: message.to_string(),
            },
            duration_ms: None,
        }
    }

    /// Create a successful result with display data for UI rendering
    #[allow(dead_code)]
    #[must_use]
    pub fn success_with_display(
        tool_use_id: String,
        output: String,
        display_data: Option<serde_json::Value>,
    ) -> Self {
        Self {
            tool_use_id,
            outcome: ToolOutcome::Success {
                output,
                display_data,
                images: vec![],
                clearable_preview: None,
            },
            duration_ms: None,
        }
    }

    #[must_use]
    pub fn is_error(&self) -> bool {
        matches!(self.outcome, ToolOutcome::Error { .. })
    }

    #[allow(dead_code)] // Used in tests; main code uses is_error()
    #[must_use]
    pub fn is_success(&self) -> bool {
        matches!(
            self.outcome,
            ToolOutcome::Success { .. } | ToolOutcome::TrustedInstructions { .. }
        )
    }

    #[must_use]
    pub fn output(&self) -> &str {
        match &self.outcome {
            ToolOutcome::Success { output, .. }
            | ToolOutcome::TrustedInstructions { output }
            | ToolOutcome::Error { output, .. } => output,
            ToolOutcome::Cancelled { message } => message,
        }
    }

    #[must_use]
    pub fn display_data(&self) -> Option<&serde_json::Value> {
        match &self.outcome {
            ToolOutcome::Success { display_data, .. } | ToolOutcome::Error { display_data, .. } => {
                display_data.as_ref()
            }
            ToolOutcome::TrustedInstructions { .. } | ToolOutcome::Cancelled { .. } => None,
        }
    }

    #[must_use]
    pub fn images(&self) -> &[ToolContentImage] {
        match &self.outcome {
            ToolOutcome::Success { images, .. } | ToolOutcome::Error { images, .. } => images,
            ToolOutcome::TrustedInstructions { .. } | ToolOutcome::Cancelled { .. } => &[],
        }
    }
}

#[must_use]
pub fn merge_duration_into_display_data(
    existing: Option<&serde_json::Value>,
    duration_ms: Option<u64>,
) -> Option<serde_json::Value> {
    match (existing, duration_ms) {
        (None, None) => None,
        (Some(v), None) => Some(v.clone()),
        (None, Some(ms)) => Some(serde_json::json!({ "duration_ms": ms })),
        (Some(v), Some(ms)) => {
            let mut merged = v.clone();
            if let Some(obj) = merged.as_object_mut() {
                obj.insert(
                    "duration_ms".to_string(),
                    serde_json::Value::Number(ms.into()),
                );
            }
            Some(merged)
        }
    }
}
#[must_use]
pub fn tool_result_message_content(result: &ToolResult) -> MessageContent {
    MessageContent::Tool(tool_result_transcript_content(result))
}

/// Project a result for transcript consumers, replacing trusted instructions with a receipt.
#[must_use]
pub fn tool_result_transcript_content(result: &ToolResult) -> ToolContent {
    let persisted_output = match &result.outcome {
        ToolOutcome::TrustedInstructions { .. } => {
            "Authenticated built-in skill instructions were delivered for this live request."
        }
        ToolOutcome::Success { .. } | ToolOutcome::Error { .. } | ToolOutcome::Cancelled { .. } => {
            result.output()
        }
    };
    let clearable_preview = match &result.outcome {
        ToolOutcome::Success {
            clearable_preview: Some(preview),
            output,
            ..
        } if preview.is_valid_for(output) => Some(preview.clone()),
        ToolOutcome::Success {
            clearable_preview: Some(preview),
            ..
        } => {
            tracing::warn!(
                ?preview,
                "dropping clearable preview that does not fit the result"
            );
            None
        }
        ToolOutcome::Success { .. }
        | ToolOutcome::TrustedInstructions { .. }
        | ToolOutcome::Error { .. }
        | ToolOutcome::Cancelled { .. } => None,
    };
    ToolContent {
        tool_use_id: result.tool_use_id.clone(),
        content: persisted_output.to_owned(),
        is_error: result.is_error(),
        images: result.images().to_vec(),
        clearable_preview,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalizedToolDisposition {
    Success,
    TrustedInstructions,
    Error,
    Cancelled,
}

#[derive(Clone, Debug)]
pub struct FinalizedToolResult {
    row: Message,
    disposition: FinalizedToolDisposition,
}

impl FinalizedToolResult {
    #[must_use]
    pub fn new(
        assistant_message_id: &str,
        conversation_id: &str,
        sequence_id: i64,
        created_at: DateTime<Utc>,
        result: &ToolResult,
    ) -> Self {
        let disposition = match &result.outcome {
            ToolOutcome::Success { .. } => FinalizedToolDisposition::Success,
            ToolOutcome::TrustedInstructions { .. } => {
                FinalizedToolDisposition::TrustedInstructions
            }
            ToolOutcome::Error { .. } => FinalizedToolDisposition::Error,
            ToolOutcome::Cancelled { .. } => FinalizedToolDisposition::Cancelled,
        };
        let row = super::tool_round::tool_result_message(
            assistant_message_id,
            conversation_id,
            sequence_id,
            created_at,
            tool_result_transcript_content(result),
            merge_duration_into_display_data(result.display_data(), result.duration_ms),
        );
        Self { row, disposition }
    }

    #[must_use]
    pub fn row(&self) -> &Message {
        &self.row
    }

    #[must_use]
    pub fn into_message(self) -> Message {
        self.row
    }

    #[must_use]
    pub fn disposition(&self) -> FinalizedToolDisposition {
        self.disposition
    }
}

// SubAgentResult is now in state_machine::state

// ============================================================
// Message Content Types
// ============================================================

/// User message content
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UserContent {
    /// Display text — stored in DB and shown in conversation history.
    /// For messages with `@` expansion this is the original shorthand (REQ-IR-006).
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageData>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileAttachment>,
    /// Expanded text delivered to the LLM (REQ-IR-006).
    /// `None` means no expansion occurred and `text` is used verbatim for the LLM.
    /// `Some` holds the fully resolved form (e.g. `<file path="…">…</file>` blocks).
    /// `#[serde(default)]` handles old DB rows that predate this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_text: Option<String>,
    /// System-generated user message (e.g., task approval). Delivered to the LLM
    /// as user role but rendered distinctly in the UI (no "You" label).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_meta: bool,
}

impl UserContent {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
            files: Vec::new(),
            llm_text: None,
            is_meta: false,
        }
    }

    pub fn with_images(text: impl Into<String>, images: Vec<ImageData>) -> Self {
        Self::with_attachments(text, images, Vec::new())
    }

    pub fn with_attachments(
        text: impl Into<String>,
        images: Vec<ImageData>,
        files: Vec<FileAttachment>,
    ) -> Self {
        Self {
            text: text.into(),
            images,
            files,
            llm_text: None,
            is_meta: false,
        }
    }

    /// Create a user message where `display_text` is stored/shown and `llm_text`
    /// is the expanded form delivered to the LLM (REQ-IR-006).
    pub fn with_expansion(
        display_text: impl Into<String>,
        llm_text: impl Into<String>,
        images: Vec<ImageData>,
        files: Vec<FileAttachment>,
    ) -> Self {
        Self {
            text: display_text.into(),
            images,
            files,
            llm_text: Some(llm_text.into()),
            is_meta: false,
        }
    }

    /// Create a system-generated user message (task approval, mode transitions).
    /// Delivered to the LLM as user role but rendered distinctly in the UI.
    pub fn meta(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
            files: Vec::new(),
            llm_text: None,
            is_meta: true,
        }
    }

    /// The text to deliver to the LLM: expanded form if present, display text otherwise.
    #[must_use]
    pub fn llm_text(&self) -> &str {
        self.llm_text.as_deref().unwrap_or(&self.text)
    }
}

/// Non-image file attachment in a user message. The bytes live on disk and the
/// LLM sees the path as text context; provider-native image payloads remain in
/// [`ImageData`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileAttachment {
    pub original_name: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub stored_path: String,
}

impl FileAttachment {
    #[must_use]
    pub fn llm_context_tag(&self) -> String {
        format!(
            "<attached_file name=\"{}\" media_type=\"{}\" size_bytes=\"{}\" path=\"{}\" />",
            xml_attr_escape(&self.original_name),
            xml_attr_escape(&self.media_type),
            self.size_bytes,
            xml_attr_escape(&self.stored_path)
        )
    }
}

fn xml_attr_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Image attachment in a message
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImageData {
    pub data: String,
    pub media_type: String,
}

impl ImageData {
    /// Convert to LLM `ImageSource` format
    #[must_use]
    pub fn to_image_source(&self) -> crate::domain::llm_types::ImageSource {
        crate::domain::llm_types::ImageSource::Base64 {
            media_type: self.media_type.clone(),
            data: self.data.clone(),
        }
    }
}

/// Tool result message content.
///
/// The text is private so a [`ClearablePreview`] can only ever describe the
/// text it was built with (REQ-STR-013): construct with [`ToolContent::new`],
/// [`ToolContent::with_images`] or [`ToolContent::with_preview`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "ToolContentWire", into = "ToolContentWire")]
pub struct ToolContent {
    pub tool_use_id: String,
    content: String,
    pub is_error: bool,
    /// Images to send to the LLM as image content blocks (not tokenized as text).
    pub images: Vec<ToolContentImage>,
    clearable_preview: Option<Box<ClearablePreview>>,
}

/// Persisted shape of [`ToolContent`].
#[derive(Serialize, Deserialize)]
struct ToolContentWire {
    tool_use_id: String,
    content: String,
    is_error: bool,
    /// serde(default): owned backward-compat decision, not a pending-migration
    /// shim (task 13023). Old `messages.content` rows written before the
    /// `images` feature existed genuinely carried no images, so an absent key
    /// correctly deserialises to an empty vec — there is no data to backfill
    /// and no migration is owed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    images: Vec<ToolContentImage>,
    /// owned: rows written before clearable previews existed had none, so None
    /// is correct, no migration owed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clearable_preview: Option<ClearablePreview>,
}

impl From<ToolContentWire> for ToolContent {
    fn from(wire: ToolContentWire) -> Self {
        // the stored span is untrusted input: one that does not describe this
        // row's text is dropped, keeping the whole result
        let clearable_preview = wire.clearable_preview.and_then(|preview| {
            if !wire.is_error && preview.is_valid_for(&wire.content) {
                Some(Box::new(preview))
            } else {
                tracing::warn!(?preview, "dropping invalid stored clearable preview");
                None
            }
        });
        Self {
            tool_use_id: wire.tool_use_id,
            content: wire.content,
            is_error: wire.is_error,
            images: wire.images,
            clearable_preview,
        }
    }
}

impl From<ToolContent> for ToolContentWire {
    fn from(content: ToolContent) -> Self {
        Self {
            tool_use_id: content.tool_use_id,
            content: content.content,
            is_error: content.is_error,
            images: content.images,
            clearable_preview: content.clearable_preview.map(|preview| *preview),
        }
    }
}

impl ToolContent {
    pub fn new(tool_use_id: impl Into<String>, content: impl Into<String>, is_error: bool) -> Self {
        Self::with_images(tool_use_id, content, is_error, Vec::new())
    }

    pub fn with_images(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
        images: Vec<ToolContentImage>,
    ) -> Self {
        Self {
            tool_use_id: tool_use_id.into(),
            content: content.into(),
            is_error,
            images,
            clearable_preview: None,
        }
    }

    /// A successful result whose text carries a clearable preview.
    pub fn with_preview(
        tool_use_id: impl Into<String>,
        text: PreviewedText,
        images: Vec<ToolContentImage>,
    ) -> Self {
        Self {
            tool_use_id: tool_use_id.into(),
            content: text.text,
            is_error: false,
            images,
            clearable_preview: Some(Box::new(text.preview)),
        }
    }

    /// The result text sent to the model when the result is retained.
    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    #[must_use]
    pub fn into_content(self) -> String {
        self.content
    }

    /// Replace the text. Any preview described the old text, so it is dropped.
    pub fn replace_content(&mut self, content: String) {
        self.content = content;
        self.clearable_preview = None;
    }

    /// The clearable preview, which by construction describes this text.
    #[must_use]
    pub fn clearable_preview(&self) -> Option<&ClearablePreview> {
        self.clearable_preview.as_deref()
    }

    /// The text kept when the preview is cleared: everything outside the
    /// preview, with the preview replaced by its kind's summary followed by
    /// `marker`. `None` when there is no preview.
    #[must_use]
    pub fn cleared_text(&self, marker: &str) -> Option<String> {
        let preview = self.clearable_preview()?;
        let summary = preview.cleared_summary(&self.content);
        let replacement = if summary.is_empty() {
            marker.to_owned()
        } else {
            format!("{summary}\n{marker}")
        };
        Some(preview.replace_in(&self.content, &replacement))
    }
}

/// What kind of text a [`ClearablePreview`] span holds. The kind decides what
/// summary survives when the span is cleared.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClearablePreviewKind {
    /// A unified diff; its hunk headers survive clearing.
    UnifiedDiff,
}

/// The byte range of a tool result's text that is a re-obtainable preview
/// rather than part of the durable record. Only built by [`PreviewedText`],
/// together with the text it describes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClearablePreview {
    start: usize,
    end: usize,
    kind: ClearablePreviewKind,
}

/// Tool result text assembled from its record and preview parts, so the
/// preview span is correct by construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewedText {
    text: String,
    preview: ClearablePreview,
}

impl PreviewedText {
    /// `before + preview + after`, with `preview` marked clearable. `None`
    /// when `preview` is empty.
    #[must_use]
    pub fn from_parts(
        before: &str,
        preview: &str,
        after: &str,
        kind: ClearablePreviewKind,
    ) -> Option<Self> {
        if preview.is_empty() {
            return None;
        }
        let mut text = String::with_capacity(before.len() + preview.len() + after.len());
        text.push_str(before);
        text.push_str(preview);
        text.push_str(after);
        Some(Self {
            text,
            preview: ClearablePreview {
                start: before.len(),
                end: before.len() + preview.len(),
                kind,
            },
        })
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn preview(&self) -> &ClearablePreview {
        &self.preview
    }

    #[must_use]
    pub fn into_parts(self) -> (String, ClearablePreview) {
        (self.text, self.preview)
    }
}

impl ClearablePreview {
    #[must_use]
    pub fn kind(&self) -> ClearablePreviewKind {
        self.kind
    }

    /// Whether this span is non-empty, in bounds and on UTF-8 boundaries of
    /// `text`. Holds by construction for a span paired with its own text;
    /// checked where a span arrives from outside that pairing.
    #[must_use]
    pub fn is_valid_for(&self, text: &str) -> bool {
        self.start < self.end
            && self.end <= text.len()
            && text.is_char_boundary(self.start)
            && text.is_char_boundary(self.end)
    }

    fn parts<'t>(&self, text: &'t str) -> (&'t str, &'t str, &'t str) {
        debug_assert!(self.is_valid_for(text));
        let (head, rest) = text.split_at(self.start);
        let (span, tail) = rest.split_at(self.end - self.start);
        (head, span, tail)
    }

    fn replace_in(&self, text: &str, replacement: &str) -> String {
        let (head, _, tail) = self.parts(text);
        let mut out = String::with_capacity(head.len() + replacement.len() + tail.len());
        out.push_str(head);
        out.push_str(replacement);
        out.push_str(tail);
        out
    }

    fn cleared_summary(&self, text: &str) -> String {
        let (_, span, _) = self.parts(text);
        match self.kind {
            ClearablePreviewKind::UnifiedDiff => span
                .lines()
                .filter(|line| line.starts_with("@@ "))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

/// System message content
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SystemContent {
    pub text: String,
}

/// Error message content
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ErrorContent {
    pub message: String,
}

/// Continuation summary content (REQ-BED-021)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContinuationContent {
    pub summary: String,
}

/// Skill invocation content (REQ-SK-002)
///
/// Delivered as a user-role message to the LLM but marked as system-generated
/// in conversation history. Carries the skill name, fully expanded body, and
/// the original user text that triggered the invocation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SkillContent {
    /// The skill name (e.g., "build")
    pub name: String,
    /// The fully expanded skill body (frontmatter stripped, base directory
    /// prepended, arguments substituted)
    pub body: String,
    /// The original user text that triggered the invocation (for display)
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileAttachment>,
}

/// Persisted projection of [`UserContent`].
///
/// The `messages.content` blob does NOT carry attachments — they live in the
/// `message_files` / `message_images` child tables, hydrated onto the runtime
/// [`UserContent`] by the DB layer. This stored shape has no attachment fields,
/// so a child collection cannot be smuggled back into the blob: the rollout-shim
/// bug class is structurally unrepresentable here.
#[derive(Serialize, Deserialize)]
struct StoredUserContent {
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    llm_text: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    is_meta: bool,
}

impl From<&UserContent> for StoredUserContent {
    fn from(c: &UserContent) -> Self {
        Self {
            text: c.text.clone(),
            llm_text: c.llm_text.clone(),
            is_meta: c.is_meta,
        }
    }
}

impl StoredUserContent {
    /// Rebuild the runtime content with empty attachments; the DB layer fills
    /// them from the child tables.
    fn into_runtime(self) -> UserContent {
        UserContent {
            text: self.text,
            images: Vec::new(),
            files: Vec::new(),
            llm_text: self.llm_text,
            is_meta: self.is_meta,
        }
    }
}

/// Persisted projection of [`SkillContent`] — see [`StoredUserContent`].
#[derive(Serialize, Deserialize)]
struct StoredSkillContent {
    name: String,
    body: String,
    trigger: String,
}

impl From<&SkillContent> for StoredSkillContent {
    fn from(c: &SkillContent) -> Self {
        Self {
            name: c.name.clone(),
            body: c.body.clone(),
            trigger: c.trigger.clone(),
        }
    }
}

impl StoredSkillContent {
    fn into_runtime(self) -> SkillContent {
        SkillContent {
            name: self.name,
            body: self.body,
            trigger: self.trigger,
            files: Vec::new(),
        }
    }
}

/// Typed message content
///
/// This enum provides type safety for message content while maintaining
/// backward compatibility with the database schema where `message_type`
/// and `content` are stored as separate columns.
#[derive(Debug, Clone, PartialEq)]
pub enum MessageContent {
    User(UserContent),
    Agent(Vec<ContentBlock>),
    Tool(ToolContent),
    System(SystemContent),
    Error(ErrorContent),
    Continuation(ContinuationContent),
    /// Skill invocation -- delivered as a user-role message to the LLM
    /// but marked as system-generated in conversation history (REQ-SK-002)
    Skill(SkillContent),
}

impl MessageContent {
    /// Get the message type for this content
    #[must_use]
    pub fn message_type(&self) -> MessageType {
        match self {
            Self::User(_) => MessageType::User,
            Self::Agent(_) => MessageType::Agent,
            Self::Tool(_) => MessageType::Tool,
            Self::System(_) => MessageType::System,
            Self::Error(_) => MessageType::Error,
            Self::Continuation(_) => MessageType::Continuation,
            Self::Skill(_) => MessageType::Skill,
        }
    }

    /// Serialize content to JSON value (without type tag)
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::User(c) => serde_json::to_value(c).unwrap_or(Value::Null),
            Self::Agent(c) => serde_json::to_value(c).unwrap_or(Value::Null),
            Self::Tool(c) => serde_json::to_value(c).unwrap_or(Value::Null),
            Self::System(c) => serde_json::to_value(c).unwrap_or(Value::Null),
            Self::Error(c) => serde_json::to_value(c).unwrap_or(Value::Null),
            Self::Continuation(c) => serde_json::to_value(c).unwrap_or(Value::Null),
            Self::Skill(c) => serde_json::to_value(c).unwrap_or(Value::Null),
        }
    }

    /// Deserialize content from JSON value using the message type as discriminator
    ///
    /// # Errors
    /// Returns `Err` if `value` does not deserialize into the content shape
    /// implied by `msg_type`.
    pub fn from_json(msg_type: MessageType, value: Value) -> Result<Self, String> {
        match msg_type {
            MessageType::User => serde_json::from_value(value)
                .map(Self::User)
                .map_err(|e| format!("Invalid user content: {e}")),
            MessageType::Agent => serde_json::from_value(value)
                .map(Self::Agent)
                .map_err(|e| format!("Invalid agent content: {e}")),
            MessageType::Tool => serde_json::from_value(value)
                .map(Self::Tool)
                .map_err(|e| format!("Invalid tool content: {e}")),
            MessageType::System => serde_json::from_value(value)
                .map(Self::System)
                .map_err(|e| format!("Invalid system content: {e}")),
            MessageType::Error => serde_json::from_value(value)
                .map(Self::Error)
                .map_err(|e| format!("Invalid error content: {e}")),
            MessageType::Continuation => serde_json::from_value(value)
                .map(Self::Continuation)
                .map_err(|e| format!("Invalid continuation content: {e}")),
            MessageType::Skill => serde_json::from_value(value)
                .map(Self::Skill)
                .map_err(|e| format!("Invalid skill content: {e}")),
        }
    }

    /// Serialize content for the persisted `messages.content` column.
    ///
    /// User/skill attachments are NOT included — they persist in the
    /// `message_files` / `message_images` child tables. Every other variant is
    /// byte-identical to [`Self::to_json`]. The wire path uses `to_json` (with
    /// attachments); only the DB write path uses this.
    #[must_use]
    pub fn to_stored_json(&self) -> Value {
        match self {
            Self::User(c) => {
                serde_json::to_value(StoredUserContent::from(c)).unwrap_or(Value::Null)
            }
            Self::Skill(c) => {
                serde_json::to_value(StoredSkillContent::from(c)).unwrap_or(Value::Null)
            }
            Self::Agent(_)
            | Self::Tool(_)
            | Self::System(_)
            | Self::Error(_)
            | Self::Continuation(_) => self.to_json(),
        }
    }

    /// Deserialize content from the persisted `messages.content` column.
    ///
    /// User/skill attachments come back EMPTY; the DB layer hydrates them from
    /// the child tables via [`Self::set_attachments`]. Every other variant
    /// matches [`Self::from_json`].
    ///
    /// # Errors
    /// Returns `Err` if `value` does not deserialize into the stored shape
    /// implied by `msg_type`.
    pub fn from_stored_json(msg_type: MessageType, value: Value) -> Result<Self, String> {
        match msg_type {
            MessageType::User => serde_json::from_value::<StoredUserContent>(value)
                .map(|s| Self::User(s.into_runtime()))
                .map_err(|e| format!("Invalid user content: {e}")),
            MessageType::Skill => serde_json::from_value::<StoredSkillContent>(value)
                .map(|s| Self::Skill(s.into_runtime()))
                .map_err(|e| format!("Invalid skill content: {e}")),
            MessageType::Agent
            | MessageType::Tool
            | MessageType::System
            | MessageType::Error
            | MessageType::Continuation => Self::from_json(msg_type, value),
        }
    }

    /// The user/skill attachments carried by this content — the source for the
    /// child-table writes. Empty for variants and messages that have none.
    #[must_use]
    pub fn attachments(&self) -> (&[ImageData], &[FileAttachment]) {
        match self {
            Self::User(c) => (&c.images, &c.files),
            Self::Skill(c) => (&[], &c.files),
            Self::Agent(_)
            | Self::Tool(_)
            | Self::System(_)
            | Self::Error(_)
            | Self::Continuation(_) => (&[], &[]),
        }
    }

    /// Replace the user/skill attachments — used when hydrating a row read from
    /// the DB with its child-table rows. `images` is ignored for skill content
    /// (skill invocations carry no inline images).
    pub fn set_attachments(&mut self, images: Vec<ImageData>, files: Vec<FileAttachment>) {
        match self {
            Self::User(c) => {
                c.images = images;
                c.files = files;
            }
            Self::Skill(c) => c.files = files,
            Self::Agent(_)
            | Self::Tool(_)
            | Self::System(_)
            | Self::Error(_)
            | Self::Continuation(_) => {}
        }
    }

    /// Create user content
    pub fn user(text: impl Into<String>) -> Self {
        Self::User(UserContent::new(text))
    }

    /// Create user content with images
    pub fn user_with_images(text: impl Into<String>, images: Vec<ImageData>) -> Self {
        Self::User(UserContent::with_images(text, images))
    }

    /// Create user content with typed attachments.
    pub fn user_with_attachments(
        text: impl Into<String>,
        images: Vec<ImageData>,
        files: Vec<FileAttachment>,
    ) -> Self {
        Self::User(UserContent::with_attachments(text, images, files))
    }

    /// Create agent content
    #[must_use]
    pub fn agent(blocks: Vec<ContentBlock>) -> Self {
        Self::Agent(blocks)
    }

    /// Create tool content with no images. Use [`MessageContent::tool_with_images`]
    /// when the source `ToolResult` carries images — passing none here would
    /// silently strand image bytes (the LLM/UI read images from this struct).
    pub fn tool(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::Tool(ToolContent::new(tool_use_id, content, is_error))
    }

    /// Create tool content carrying typed images for LLM/UI consumption.
    pub fn tool_with_images(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
        images: Vec<ToolContentImage>,
    ) -> Self {
        Self::Tool(ToolContent::with_images(
            tool_use_id,
            content,
            is_error,
            images,
        ))
    }

    /// Create system content
    #[allow(dead_code)] // Constructor for API completeness
    pub fn system(text: impl Into<String>) -> Self {
        Self::System(SystemContent { text: text.into() })
    }

    /// Create error content
    #[allow(dead_code)] // Used as fallback for parse errors
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error(ErrorContent {
            message: message.into(),
        })
    }

    /// Create continuation summary content
    pub fn continuation(summary: impl Into<String>) -> Self {
        Self::Continuation(ContinuationContent {
            summary: summary.into(),
        })
    }
}

// Custom Serialize for MessageContent - just serializes the inner value
impl Serialize for MessageContent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::User(c) => c.serialize(serializer),
            Self::Agent(c) => c.serialize(serializer),
            Self::Tool(c) => c.serialize(serializer),
            Self::System(c) => c.serialize(serializer),
            Self::Error(c) => c.serialize(serializer),
            Self::Continuation(c) => c.serialize(serializer),
            Self::Skill(c) => c.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoverySettlementReason {
    RetiredToolCall,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryTailStatus {
    Empty,
    Tail {
        message_id: String,
        settlement: Option<RecoverySettlementReason>,
    },
}

impl RecoverySettlementReason {
    #[must_use]
    pub fn from_db_str(value: &str) -> Option<Self> {
        match value {
            "retired_tool_call" => Some(Self::RetiredToolCall),
            _ => None,
        }
    }
}

/// Server-assigned attribution of an input. `UnknownHistorical` means no reliable
/// attribution was recorded; it does not mean the API user authored the input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct SourceToolCall {
    pub message_id: String,
    pub tool_use_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum QuestionOutcome {
    Answered,
    Dismissed,
}

impl QuestionOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Dismissed => "dismissed",
        }
    }

    #[must_use]
    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "answered" => Some(Self::Answered),
            "dismissed" => Some(Self::Dismissed),
            _ => None,
        }
    }
}

/// How one blocking structured question was settled (REQ-AUQ-014). Carried by
/// the message that settled it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct QuestionResolution {
    pub ask_message_id: String,
    pub outcome: QuestionOutcome,
}

/// The blocking question a wait belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskReference {
    /// Absent on a wait created before ask identities were recorded; resolved
    /// from the transcript where it is used.
    pub message_id: Option<String>,
    pub tool_use_id: String,
    pub request_authority: super::sm_state::QuestionRequestAuthority,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum InputOrigin {
    #[default]
    UnknownHistorical,
    UserApi,
    InternalConversation {
        #[ts(type = "string")]
        product_conversation_id: ProductConversationId,
        transcript_id: String,
        // owned: pre-locator inputs recorded no source call; absence is truthful.
        #[serde(default)]
        source_call: Option<Box<SourceToolCall>>,
    },
    SystemGenerated,
    /// Trusted gateway admission; the normalized request retains exact Slack source.
    SlackGateway {
        request_id: String,
    },
    RemoteApi {
        #[ts(type = "string")]
        instance_id: InstanceId,
    },
    RemoteConversation {
        #[ts(type = "string")]
        instance_id: InstanceId,
        #[ts(type = "string")]
        product_conversation_id: ProductConversationId,
        transcript_id: String,
        source_call: Option<Box<SourceToolCall>>,
    },
    RemoteCoordinator {
        #[ts(type = "string")]
        instance_id: InstanceId,
        #[ts(type = "string")]
        product_conversation_id: ProductConversationId,
        transcript_id: String,
        source_call: Option<Box<SourceToolCall>>,
    },
    SubscriptionEvent {
        event_id: String,
    },
    ScheduledReminder {
        #[ts(type = "string")]
        reminder_id: super::reminder::ReminderId,
    },
    /// The user's reply to a question the Coordinator posted (REQ-AUQ-011).
    /// The message id is [`coordinator_question_reply_message_id`] of the
    /// question's request id.
    CoordinatorQuestionReply,
    /// The opening task a parent conversation assigned when it spawned this
    /// sub-agent conversation.
    SubAgentTask,
}

macro_rules! input_origin_kinds {
    ($($variant:ident $({ $rest:tt })? => $label:literal),+ $(,)?) => {
        /// Payload-free classification of an input, not proof of admission or authority.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum InputOriginKind {
            $(#[serde(rename = $label)] $variant,)+
        }

        impl InputOriginKind {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $label,)+ }
            }

            #[must_use]
            pub fn from_label(label: &str) -> Option<Self> {
                match label { $($label => Some(Self::$variant),)+ _ => None }
            }
        }

        impl InputOrigin {
            #[must_use]
            pub const fn kind(&self) -> InputOriginKind {
                match self { $(Self::$variant $({ $rest })? => InputOriginKind::$variant,)+ }
            }
        }
    };
}

input_origin_kinds! {
    UnknownHistorical => "unknown_historical",
    UserApi => "user_api",
    InternalConversation { .. } => "internal_conversation",
    SystemGenerated => "system_generated",
    SlackGateway { .. } => "slack_gateway",
    RemoteApi { .. } => "remote_api",
    RemoteConversation { .. } => "remote_conversation",
    RemoteCoordinator { .. } => "remote_coordinator",
    SubscriptionEvent { .. } => "subscription_event",
    ScheduledReminder { .. } => "scheduled_reminder",
    CoordinatorQuestionReply => "coordinator_question_reply",
    SubAgentTask => "sub_agent_task",
}

const COORDINATOR_QUESTION_REPLY_PREFIX: &str = "coordinator-question-reply:";

/// The message id that delivers the reply to question `request_id`.
#[must_use]
pub fn coordinator_question_reply_message_id(request_id: &str) -> String {
    format!("{COORDINATOR_QUESTION_REPLY_PREFIX}{request_id}")
}

/// Message ids in this namespace are only accepted with the
/// [`InputOrigin::CoordinatorQuestionReply`] origin.
#[must_use]
pub fn is_coordinator_question_reply_message_id(message_id: &str) -> bool {
    message_id.starts_with(COORDINATOR_QUESTION_REPLY_PREFIX)
}

impl InputOrigin {
    /// Compare a stored admission with a retry without reattributing historical data.
    #[must_use]
    pub fn accepts_retry_origin(&self, retry: &Self) -> bool {
        match (self, retry) {
            (
                Self::InternalConversation {
                    product_conversation_id: a,
                    transcript_id: b,
                    ..
                },
                Self::InternalConversation {
                    product_conversation_id: c,
                    transcript_id: d,
                    ..
                },
            ) => a == c && b == d,
            (
                Self::RemoteApi { instance_id: a }
                | Self::RemoteConversation { instance_id: a, .. }
                | Self::RemoteCoordinator { instance_id: a, .. },
                Self::RemoteApi { instance_id: b }
                | Self::RemoteConversation { instance_id: b, .. }
                | Self::RemoteCoordinator { instance_id: b, .. },
            ) => a == b,
            _ => self == retry || matches!((self, retry), (Self::UnknownHistorical, Self::UserApi)),
        }
    }

    #[must_use]
    pub fn source_call(&self) -> Option<&SourceToolCall> {
        match self {
            Self::InternalConversation { source_call, .. }
            | Self::RemoteConversation { source_call, .. }
            | Self::RemoteCoordinator { source_call, .. } => source_call.as_deref(),
            Self::UnknownHistorical
            | Self::UserApi
            | Self::RemoteApi { .. }
            | Self::SystemGenerated
            | Self::SlackGateway { .. }
            | Self::SubscriptionEvent { .. }
            | Self::ScheduledReminder { .. }
            | Self::CoordinatorQuestionReply
            | Self::SubAgentTask => None,
        }
    }

    /// # Errors
    /// Rejects partial locator pairs and locators on non-conversation origins.
    pub fn with_source_call_columns(
        mut self,
        message_id: Option<String>,
        tool_use_id: Option<String>,
    ) -> Result<Self, String> {
        match (&mut self, message_id, tool_use_id) {
            (
                Self::InternalConversation { source_call, .. }
                | Self::RemoteConversation { source_call, .. }
                | Self::RemoteCoordinator { source_call, .. },
                Some(message_id),
                Some(tool_use_id),
            ) if !message_id.is_empty() && !tool_use_id.is_empty() => {
                *source_call = Some(Box::new(SourceToolCall {
                    message_id,
                    tool_use_id,
                }));
            }
            (_, None, None) => {}
            _ => return Err("invalid source tool call columns".into()),
        }
        Ok(self)
    }

    /// Returns kind, product conversation, transcript, subscription event, and source instance columns.
    #[must_use]
    pub fn db_parts(
        &self,
    ) -> (
        &'static str,
        Option<&str>,
        Option<&str>,
        Option<&str>,
        Option<String>,
    ) {
        let (product, transcript, event, instance) = match self {
            Self::UnknownHistorical
            | Self::UserApi
            | Self::SystemGenerated
            | Self::SlackGateway { .. }
            | Self::ScheduledReminder { .. }
            | Self::CoordinatorQuestionReply
            | Self::SubAgentTask => (None, None, None, None),
            Self::InternalConversation {
                product_conversation_id,
                transcript_id,
                ..
            } => (
                Some(product_conversation_id.as_str()),
                Some(transcript_id.as_str()),
                None,
                None,
            ),
            Self::SubscriptionEvent { event_id } => (None, None, Some(event_id.as_str()), None),
            Self::RemoteApi { instance_id } => (None, None, None, Some(instance_id.to_string())),
            Self::RemoteConversation {
                instance_id,
                product_conversation_id,
                transcript_id,
                ..
            }
            | Self::RemoteCoordinator {
                instance_id,
                product_conversation_id,
                transcript_id,
                ..
            } => (
                Some(product_conversation_id.as_str()),
                Some(transcript_id.as_str()),
                None,
                Some(instance_id.to_string()),
            ),
        };
        (self.kind().as_str(), product, transcript, event, instance)
    }

    #[must_use]
    pub fn slack_request_id(&self) -> Option<&str> {
        match self {
            Self::SlackGateway { request_id } => Some(request_id),
            Self::UnknownHistorical
            | Self::UserApi
            | Self::InternalConversation { .. }
            | Self::SystemGenerated
            | Self::SubscriptionEvent { .. }
            | Self::RemoteApi { .. }
            | Self::RemoteConversation { .. }
            | Self::RemoteCoordinator { .. }
            | Self::ScheduledReminder { .. }
            | Self::CoordinatorQuestionReply
            | Self::SubAgentTask => None,
        }
    }

    #[must_use]
    pub fn reminder_id(&self) -> Option<&str> {
        match self {
            Self::ScheduledReminder { reminder_id } => Some(reminder_id.as_str()),
            Self::UnknownHistorical
            | Self::UserApi
            | Self::InternalConversation { .. }
            | Self::SystemGenerated
            | Self::SlackGateway { .. }
            | Self::SubscriptionEvent { .. }
            | Self::RemoteApi { .. }
            | Self::RemoteConversation { .. }
            | Self::RemoteCoordinator { .. }
            | Self::CoordinatorQuestionReply
            | Self::SubAgentTask => None,
        }
    }

    /// Decode normalized source columns, rejecting identities on another kind.
    /// # Errors
    /// Rejects malformed or mixed provenance.
    #[allow(clippy::too_many_arguments)]
    pub fn from_db_source_columns(
        kind: &str,
        product: Option<String>,
        transcript: Option<String>,
        event: Option<String>,
        source_instance_id: Option<String>,
        slack: Option<String>,
        reminder: Option<String>,
    ) -> Result<Self, String> {
        match (kind, reminder) {
            ("scheduled_reminder", Some(id))
                if product.is_none()
                    && transcript.is_none()
                    && event.is_none()
                    && source_instance_id.is_none()
                    && slack.is_none() =>
            {
                Ok(Self::ScheduledReminder {
                    reminder_id: super::reminder::ReminderId::parse(id)
                        .map_err(|error| error.to_string())?,
                })
            }
            ("scheduled_reminder", _) => Err("invalid scheduled reminder origin".into()),
            (_, None) => Self::from_db_parts_with_slack(
                kind,
                product,
                transcript,
                event,
                source_instance_id,
                slack,
            ),
            _ => Err("reminder source on another origin".into()),
        }
    }

    /// Decode the independently normalized external source columns.
    /// # Errors
    /// Rejects missing Slack identity or identity on another origin.
    pub fn from_db_parts_with_slack(
        kind: &str,
        product: Option<String>,
        transcript: Option<String>,
        event: Option<String>,
        source_instance_id: Option<String>,
        slack: Option<String>,
    ) -> Result<Self, String> {
        match (kind, slack) {
            ("slack_gateway", Some(request_id))
                if !request_id.trim().is_empty()
                    && product.is_none()
                    && transcript.is_none()
                    && event.is_none()
                    && source_instance_id.is_none() =>
            {
                Ok(Self::SlackGateway { request_id })
            }
            ("slack_gateway", _) => Err("invalid Slack input origin".into()),
            (_, None) => Self::from_db_parts(kind, product, transcript, event, source_instance_id),
            _ => Err("Slack source on non-Slack origin".into()),
        }
    }

    /// # Errors
    /// Returns an error when persisted origin columns do not form a valid origin.
    pub fn from_db_parts(
        kind: &str,
        product_id: Option<String>,
        transcript_id: Option<String>,
        event_id: Option<String>,
        source_instance_id: Option<String>,
    ) -> Result<Self, String> {
        match (
            kind,
            product_id,
            transcript_id,
            event_id,
            source_instance_id,
        ) {
            ("unknown_historical", None, None, None, None) => Ok(Self::UnknownHistorical),
            ("user_api", None, None, None, None) => Ok(Self::UserApi),
            ("system_generated", None, None, None, None) => Ok(Self::SystemGenerated),
            ("coordinator_question_reply", None, None, None, None) => {
                Ok(Self::CoordinatorQuestionReply)
            }
            ("sub_agent_task", None, None, None, None) => Ok(Self::SubAgentTask),
            ("subscription_event", None, None, Some(event_id), None)
                if !event_id.trim().is_empty() =>
            {
                Ok(Self::SubscriptionEvent { event_id })
            }
            ("internal_conversation", Some(product_id), Some(transcript_id), None, None)
                if !transcript_id.trim().is_empty() =>
            {
                Ok(Self::InternalConversation {
                    product_conversation_id: ProductConversationId::parse(product_id)
                        .map_err(|e| e.to_string())?,
                    transcript_id,
                    source_call: None,
                })
            }
            ("remote_api", None, None, None, Some(instance_id)) => Ok(Self::RemoteApi {
                instance_id: instance_id
                    .parse::<InstanceId>()
                    .map_err(|e| e.to_string())?,
            }),
            (
                kind @ ("remote_conversation" | "remote_coordinator"),
                Some(product_id),
                Some(transcript_id),
                None,
                Some(instance_id),
            ) if !transcript_id.trim().is_empty() => {
                let instance_id = instance_id
                    .parse::<InstanceId>()
                    .map_err(|e| e.to_string())?;
                let product_conversation_id =
                    ProductConversationId::parse(product_id).map_err(|e| e.to_string())?;
                Ok(if kind == "remote_conversation" {
                    Self::RemoteConversation {
                        instance_id,
                        product_conversation_id,
                        transcript_id,
                        source_call: None,
                    }
                } else {
                    Self::RemoteCoordinator {
                        instance_id,
                        product_conversation_id,
                        transcript_id,
                        source_call: None,
                    }
                })
            }
            other => Err(format!("invalid input origin: {other:?}")),
        }
    }
}

#[cfg(test)]
mod input_origin_tests {
    use super::InputOrigin;

    const INSTANCE: &str = "aabbccdd-1234-4abc-8def-0123456789ab";

    fn fixtures() -> Vec<&'static str> {
        vec![
            r#"{"kind":"unknown_historical"}"#,
            r#"{"kind":"user_api"}"#,
            r#"{"kind":"internal_conversation","product_conversation_id":"product","transcript_id":"transcript","source_call":null}"#,
            r#"{"kind":"system_generated"}"#,
            r#"{"kind":"subscription_event","event_id":"event"}"#,
            r#"{"kind":"remote_api","instance_id":"aabbccdd-1234-4abc-8def-0123456789ab"}"#,
            r#"{"kind":"remote_conversation","instance_id":"aabbccdd-1234-4abc-8def-0123456789ab","product_conversation_id":"product","transcript_id":"transcript","source_call":null}"#,
            r#"{"kind":"remote_coordinator","instance_id":"aabbccdd-1234-4abc-8def-0123456789ab","product_conversation_id":"product","transcript_id":"transcript","source_call":null}"#,
        ]
    }

    #[test]
    fn scheduled_reminder_origin_is_separate_from_other_sources() {
        let origin = InputOrigin::ScheduledReminder {
            reminder_id: super::super::reminder::ReminderId::parse("reminder-1").unwrap(),
        };
        let json = serde_json::to_string(&origin).unwrap();
        assert_eq!(serde_json::from_str::<InputOrigin>(&json).unwrap(), origin);
        assert_eq!(
            InputOrigin::from_db_source_columns(
                "scheduled_reminder",
                None,
                None,
                None,
                None,
                None,
                Some("reminder-1".into())
            )
            .unwrap(),
            origin
        );
        assert!(InputOrigin::from_db_source_columns(
            "scheduled_reminder",
            None,
            None,
            None,
            None,
            None,
            None
        )
        .is_err());
        assert!(InputOrigin::from_db_source_columns(
            "user_api",
            None,
            None,
            None,
            None,
            None,
            Some("reminder-1".into())
        )
        .is_err());
        assert!(InputOrigin::from_db_source_columns(
            "scheduled_reminder",
            None,
            None,
            Some("event".into()),
            None,
            None,
            Some("reminder-1".into())
        )
        .is_err());
    }

    fn origins() -> Vec<InputOrigin> {
        fixtures()
            .into_iter()
            .map(|json| serde_json::from_str(json).unwrap())
            .collect()
    }

    #[test]
    fn input_origin_kind_labels_match_every_input_origin() {
        use super::InputOriginKind;

        let fixtures = fixtures().into_iter().chain([
            r#"{"kind":"slack_gateway","request_id":"slack-request"}"#,
            r#"{"kind":"scheduled_reminder","reminder_id":"reminder-1"}"#,
            r#"{"kind":"coordinator_question_reply"}"#,
            r#"{"kind":"sub_agent_task"}"#,
        ]);
        let mut covered = Vec::new();
        for fixture in fixtures {
            let origin: InputOrigin = serde_json::from_str(fixture).unwrap();
            let serialized = serde_json::to_value(&origin).unwrap();
            let kind = origin.kind();
            let label = kind.as_str();
            assert_eq!(origin.db_parts().0, label);
            assert_eq!(serialized["kind"], label);
            let encoded_kind = serde_json::to_value(kind).unwrap();
            assert_eq!(encoded_kind, label);
            assert_eq!(
                serde_json::from_value::<InputOriginKind>(encoded_kind).unwrap(),
                kind
            );
            assert_eq!(InputOriginKind::from_label(label), Some(kind));
            assert!(!covered.contains(&kind));
            covered.push(kind);
        }
        assert_eq!(covered.len(), InputOriginKind::ALL.len());
    }

    #[test]
    fn serde_and_column_round_trips_preserve_all_origin_kinds() {
        for json in fixtures() {
            let origin: InputOrigin = serde_json::from_str(json).unwrap();
            assert_eq!(serde_json::to_string(&origin).unwrap(), json);
            let (kind, product, transcript, event, instance) = origin.db_parts();
            let restored = InputOrigin::from_db_parts(
                kind,
                product.map(str::to_owned),
                transcript.map(str::to_owned),
                event.map(str::to_owned),
                instance,
            )
            .unwrap();
            assert_eq!(restored, origin);
        }
    }

    #[test]
    fn remote_instance_is_required_and_validated_by_serde_and_columns() {
        for origin in origins().into_iter().skip(5) {
            let mut json = serde_json::to_value(&origin).unwrap();
            json.as_object_mut().unwrap().remove("instance_id");
            assert!(serde_json::from_value::<InputOrigin>(json.clone()).is_err());
            json["instance_id"] = serde_json::Value::Null;
            assert!(serde_json::from_value::<InputOrigin>(json.clone()).is_err());
            let (kind, product, transcript, event, _) = origin.db_parts();
            for invalid in [
                None,
                Some(""),
                Some("not-a-uuid"),
                Some("00000000-0000-0000-0000-000000000000"),
                Some("aabbccdd-1234-1abc-8def-0123456789ab"),
                Some("aabbccdd-1234-4abc-cdef-0123456789ab"),
            ] {
                assert!(InputOrigin::from_db_parts(
                    kind,
                    product.map(str::to_owned),
                    transcript.map(str::to_owned),
                    event.map(str::to_owned),
                    invalid.map(str::to_owned),
                )
                .is_err());
                if let Some(invalid) = invalid {
                    json["instance_id"] = serde_json::json!(invalid);
                    assert!(serde_json::from_value::<InputOrigin>(json.clone()).is_err());
                }
            }
        }
    }

    #[test]
    fn source_instance_columns_are_normalized_and_exclusive_to_remote_origins() {
        for origin in origins() {
            let (kind, product, transcript, event, instance) = origin.db_parts();
            let decoded = InputOrigin::from_db_parts(
                kind,
                product.map(str::to_owned),
                transcript.map(str::to_owned),
                event.map(str::to_owned),
                Some(INSTANCE.to_uppercase()),
            );
            if instance.is_some() {
                let decoded = decoded.unwrap();
                assert_eq!(decoded, origin);
                assert_eq!(decoded.db_parts().4.as_deref(), Some(INSTANCE));
            } else {
                assert!(decoded.is_err());
            }
        }
        for kind in ["remote_conversation", "remote_coordinator"] {
            for (product, transcript, event) in [
                (None, Some("transcript"), None),
                (Some("product"), None, None),
                (Some(" "), Some("transcript"), None),
                (Some("product"), Some(" "), None),
                (Some("product"), Some("transcript"), Some("event")),
            ] {
                assert!(InputOrigin::from_db_parts(
                    kind,
                    product.map(str::to_owned),
                    transcript.map(str::to_owned),
                    event.map(str::to_owned),
                    Some(INSTANCE.to_owned()),
                )
                .is_err());
            }
        }
        assert!(InputOrigin::from_db_parts(
            "remote_api",
            Some("product".into()),
            Some("transcript".into()),
            None,
            Some(INSTANCE.into()),
        )
        .is_err());
    }

    #[test]
    fn source_calls_round_trip_only_on_conversation_origins() {
        for origin in origins() {
            let is_conversation = matches!(
                origin,
                InputOrigin::InternalConversation { .. }
                    | InputOrigin::RemoteConversation { .. }
                    | InputOrigin::RemoteCoordinator { .. }
            );
            let located = origin
                .clone()
                .with_source_call_columns(Some("message".into()), Some("tool".into()));
            if is_conversation {
                let located = located.unwrap();
                let source = located.source_call().unwrap();
                assert_eq!(source.message_id, "message");
                assert_eq!(source.tool_use_id, "tool");
                assert_eq!(
                    located
                        .clone()
                        .with_source_call_columns(None, None)
                        .unwrap(),
                    located
                );
                let json = serde_json::to_string(&located).unwrap();
                assert_eq!(serde_json::from_str::<InputOrigin>(&json).unwrap(), located);
                let (kind, product, transcript, event, instance) = located.db_parts();
                let restored = InputOrigin::from_db_parts(
                    kind,
                    product.map(str::to_owned),
                    transcript.map(str::to_owned),
                    event.map(str::to_owned),
                    instance,
                )
                .unwrap()
                .with_source_call_columns(
                    Some(source.message_id.clone()),
                    Some(source.tool_use_id.clone()),
                )
                .unwrap();
                assert_eq!(restored, located);
            } else {
                assert!(located.is_err());
                assert!(origin.source_call().is_none());
            }
            for (message, tool) in [
                (Some("message"), None),
                (None, Some("tool")),
                (Some(""), Some("tool")),
                (Some("message"), Some("")),
            ] {
                assert!(origin
                    .clone()
                    .with_source_call_columns(message.map(str::to_owned), tool.map(str::to_owned))
                    .is_err());
            }
        }
    }

    #[test]
    fn retry_origin_kind_and_instance_identity_cannot_be_changed() {
        let origins = origins();
        for stored in &origins {
            for retry in &origins {
                let same_remote_instance = match (stored, retry) {
                    (
                        InputOrigin::RemoteApi { instance_id: a }
                        | InputOrigin::RemoteConversation { instance_id: a, .. }
                        | InputOrigin::RemoteCoordinator { instance_id: a, .. },
                        InputOrigin::RemoteApi { instance_id: b }
                        | InputOrigin::RemoteConversation { instance_id: b, .. }
                        | InputOrigin::RemoteCoordinator { instance_id: b, .. },
                    ) => a == b,
                    _ => false,
                };
                assert_eq!(
                    stored.accepts_retry_origin(retry),
                    stored == retry
                        || same_remote_instance
                        || matches!(
                            (stored, retry),
                            (InputOrigin::UnknownHistorical, InputOrigin::UserApi)
                        ),
                    "stored={stored:?}, retry={retry:?}"
                );
            }
        }
        for stored in origins.into_iter().skip(5) {
            let mut json = serde_json::to_value(&stored).unwrap();
            json["instance_id"] = serde_json::json!("aabbccdd-1234-4abc-8def-0123456789ac");
            let retry: InputOrigin = serde_json::from_value(json).unwrap();
            assert!(!stored.accepts_retry_origin(&retry));
            assert!(!retry.accepts_retry_origin(&stored));
        }
    }

    #[test]
    fn conversation_retries_ignore_source_call_but_not_product_or_transcript() {
        let stored = InputOrigin::InternalConversation {
            product_conversation_id:
                crate::domain::product_conversation::ProductConversationId::parse("source-product")
                    .unwrap(),
            transcript_id: "source-transcript".into(),
            source_call: None,
        };
        let first = stored
            .clone()
            .with_source_call_columns(Some("first-message".into()), Some("first-tool".into()))
            .unwrap();
        let retry = stored
            .clone()
            .with_source_call_columns(Some("retry-message".into()), Some("retry-tool".into()))
            .unwrap();
        assert!(stored.accepts_retry_origin(&first));
        assert!(first.accepts_retry_origin(&stored));
        assert!(first.accepts_retry_origin(&retry));
        assert_eq!(first.source_call().unwrap().message_id, "first-message");
        assert!(stored.source_call().is_none());
        for field in ["product_conversation_id", "transcript_id"] {
            let mut json = serde_json::to_value(&retry).unwrap();
            json[field] = serde_json::json!("changed");
            let changed: InputOrigin = serde_json::from_value(json).unwrap();
            assert!(!stored.accepts_retry_origin(&changed));
            assert!(!first.accepts_retry_origin(&changed));
        }
    }
}

/// Message record
#[derive(Debug, Clone, Serialize)]
#[allow(clippy::struct_field_names)]
pub struct Message {
    pub message_id: String,
    #[serde(default)]
    pub origin: InputOrigin,
    pub conversation_id: String,
    pub sequence_id: i64,
    pub message_type: MessageType,
    pub content: MessageContent,
    pub display_data: Option<Value>,
    pub usage_data: Option<UsageData>,
    pub created_at: DateTime<Utc>,
}

/// Message type
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum MessageType {
    User,
    Agent,
    Tool,
    System,
    Error,
    Continuation,
    Skill,
}

impl fmt::Display for MessageType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MessageType::User => write!(f, "user"),
            MessageType::Agent => write!(f, "agent"),
            MessageType::Tool => write!(f, "tool"),
            MessageType::System => write!(f, "system"),
            MessageType::Error => write!(f, "error"),
            MessageType::Continuation => write!(f, "continuation"),
            MessageType::Skill => write!(f, "skill"),
        }
    }
}

/// Lifecycle status for a `chain_qa` row (REQ-CHN-005).
///
/// Stored as a lowercase TEXT column; the enum is the authoritative shape on
/// the Rust side. New variants must update [`ChainQaStatus::as_str`] and
/// [`ChainQaStatus::from_db_str`] in lockstep — `from_db_str` is exhaustive,
/// so the compiler enforces the round-trip.
#[allow(dead_code)] // Phase 2 inserts via DB helpers; Phase 4 wires the API
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum ChainQaStatus {
    /// Row inserted at submission; stream is being generated by a live process.
    InFlight,
    /// Stream finished cleanly; `answer` and `completed_at` populated.
    Completed,
    /// Stream errored before producing a full answer (model error, parse failure,
    /// network drop). `answer` may carry a partial string; `completed_at` remains NULL.
    Failed,
    /// Stream did not complete and is no longer in flight (server restart, channel
    /// closed pre-completion). Distinct from `Failed`: there is no active failure
    /// cause, the stream was simply orphaned and cannot resume.
    Abandoned,
}

#[allow(dead_code)] // Phase 4 wires API consumers
impl ChainQaStatus {
    /// Persisted (lowercase) string representation. Stable across releases —
    /// changing this breaks DB rows in flight.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InFlight => "in_flight",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Abandoned => "abandoned",
        }
    }

    /// Parse the persisted string back into the enum. Returns `None` for
    /// unknown values; callers (currently `parse_chain_qa_row` in `db.rs`)
    /// surface this as a typed error so unknown values are loud, not silent.
    #[must_use]
    pub fn from_db_str(s: &str) -> Option<Self> {
        Some(match s {
            "in_flight" => Self::InFlight,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "abandoned" => Self::Abandoned,
            _ => return None,
        })
    }
}

/// New `chain_qa` row at insertion time (REQ-CHN-005).
///
/// Insert is the only path that writes all columns at once; subsequent state
/// transitions are partial UPDATEs. `answer` and `completed_at` are NULL by
/// construction — they're populated only when [`ChainQaStatus::Completed`]
/// or [`ChainQaStatus::Failed`] is reached.
#[allow(dead_code)] // Phase 2 constructs via chain_qa::ChainQa; Phase 4 wires API
#[derive(Debug, Clone)]
pub struct NewChainQa {
    pub id: String,
    pub root_conv_id: String,
    pub question: String,
    pub model: String,
    pub chain_members_at_answer: i64,
    pub chain_messages_at_answer: i64,
    pub created_at: DateTime<Utc>,
}

/// Persisted `chain_qa` row (REQ-CHN-005).
#[allow(dead_code)] // Phase 2 reads via chain_qa::ChainQa; Phase 4 wires API
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ts_rs::TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct ChainQaRow {
    pub id: String,
    pub root_conv_id: String,
    pub question: String,
    pub answer: Option<String>,
    pub model: String,
    pub status: ChainQaStatus,
    pub chain_members_at_answer: i64,
    pub chain_messages_at_answer: i64,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// Type alias for backward compatibility — `Usage` is the canonical type.
pub type UsageData = crate::domain::llm_types::Usage;

/// Aggregated token counts and turn count for a query scope.
#[derive(Debug, Serialize)]
pub struct UsageTotals {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cache_read_tokens: i64,
    pub turns: i64,
}

/// Token usage for a conversation, broken out by scope.
///
/// `own` covers only the conversation itself; `total` includes all sub-agents
/// that share the same root conversation id.
#[derive(Debug, Serialize)]
pub struct ConversationUsage {
    pub own: UsageTotals,
    pub total: UsageTotals,
}

/// One `(day, model)` aggregate of `turn_usage`. `day` is the UTC calendar day
/// (`date(created_at)`). Cost is *not* computed here — the API layer prices each
/// row by model, so the persistence layer stays pricing-agnostic.
#[derive(Debug, Clone, Serialize)]
pub struct UsageDailyModelRow {
    pub day: String,
    pub model: String,
    pub service_tier: crate::domain::llm_types::ServiceTier,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cache_read_tokens: i64,
    pub turns: i64,
}

/// One `(root_conversation, model)` aggregate of `turn_usage`, carrying the
/// conversation's display metadata. Sub-agent turns roll into their root, so a
/// conversation with mixed models yields one row per model — the API sums their
/// per-model costs to get a correct conversation total.
#[derive(Debug, Clone, Serialize)]
pub struct UsageConversationModelRow {
    pub root_conversation_id: String,
    pub model: String,
    pub service_tier: crate::domain::llm_types::ServiceTier,
    pub slug: Option<String>,
    pub title: Option<String>,
    pub project_id: Option<String>,
    /// The conversation's worktree path from its normalized `WorkScope` environment.
    /// `None` for environments without a worktree.
    pub worktree_path: Option<String>,
    pub started_at: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cache_read_tokens: i64,
    pub turns: i64,
}

/// One `turn_usage` row, scoped to a single conversation tree, for the
/// per-conversation drill-down timeseries.
#[derive(Debug, Clone, Serialize)]
pub struct UsageTurnRow {
    pub id: i64,
    pub conversation_id: String,
    pub root_conversation_id: String,
    pub model: String,
    pub created_at: String,
    pub first_byte_at: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: Option<i64>,
    pub effort_source: crate::domain::llm_types::EffortSource,
    pub effort_level: Option<crate::domain::llm_types::ModelEffort>,
    pub service_tier: crate::domain::llm_types::ServiceTier,
    pub cache_creation_tokens: i64,
    pub cache_read_tokens: i64,
    /// Access plan that served the turn; `None` for rows recorded before plans.
    pub access_plan: Option<String>,
}

/// Timestamp-only message anchor used to derive turn latency without hydrating
/// full message content or attachments.
#[derive(Debug, Clone, Serialize)]
pub struct UsageAnchorRow {
    pub conversation_id: String,
    pub created_at: String,
}

#[cfg(test)]
mod conv_mode_tests {
    use super::*;

    #[test]
    fn test_direct_serialization() {
        let json = serde_json::to_string(&ConvMode::Direct).unwrap();
        assert_eq!(json, r#"{"mode":"Direct"}"#);
        let parsed: ConvMode = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, ConvMode::Direct);
    }

    #[test]
    fn test_standalone_no_longer_deserializes() {
        // Migration 001 rewrites "Standalone" -> "Direct" in the DB.
        // The serde alias is removed; raw "Standalone" JSON is now rejected.
        let old_json = r#"{"mode":"Standalone"}"#;
        assert!(serde_json::from_str::<ConvMode>(old_json).is_err());
    }

    #[test]
    fn test_explore_still_works() {
        let json = r#"{"mode":"Explore"}"#;
        let parsed: ConvMode = serde_json::from_str(json).unwrap();
        assert_eq!(
            parsed,
            ConvMode::Explore {
                worktree_path: None,
                next_taskmd_id_hint: None,
            }
        );
    }

    #[test]
    fn test_branch_serialization() {
        let mode = ConvMode::Branch {
            branch_name: NonEmptyString::new("fix-login").unwrap(),
            worktree_path: NonEmptyString::new("/tmp/wt").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
        };
        let json = serde_json::to_string(&mode).unwrap();
        let parsed: ConvMode = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, mode);
        // Verify no task_id in JSON
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(value.get("task_id").is_none());
    }

    #[test]
    fn test_work_serialization_roundtrip() {
        let mode = ConvMode::Work {
            branch_name: NonEmptyString::new("task-0042-fix-bug").unwrap(),
            worktree_path: NonEmptyString::new("/tmp/wt/abc").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
            task_id: NonEmptyString::new("YF042").unwrap(),
            task_title: NonEmptyString::new("Fix the bug").unwrap(),
        };
        let json = serde_json::to_string(&mode).unwrap();
        let parsed: ConvMode = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, mode);
    }

    #[test]
    fn test_non_empty_string_rejects_empty() {
        assert!(NonEmptyString::new("").is_err());
        assert!(NonEmptyString::new("ok").is_ok());
    }

    #[test]
    fn test_non_empty_string_serde_rejects_empty() {
        let result: Result<NonEmptyString, _> = serde_json::from_str(r#""""#);
        assert!(result.is_err());
    }

    #[test]
    fn test_work_missing_fields_is_hard_error() {
        // After migration cleanup, missing fields are rejected (no serde(default))
        let json = r#"{"mode":"Work","branch_name":"old-branch"}"#;
        assert!(serde_json::from_str::<ConvMode>(json).is_err());
    }

    #[test]
    fn test_worktree_config_extraction() {
        let mode = ConvMode::Work {
            branch_name: NonEmptyString::new("task-1").unwrap(),
            worktree_path: NonEmptyString::new("/wt").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
            task_id: NonEmptyString::new("T1").unwrap(),
            task_title: NonEmptyString::new("Title").unwrap(),
        };
        let config = mode.worktree_config().unwrap();
        assert_eq!(config.branch_name.as_str(), "task-1");
        assert_eq!(config.worktree_path.as_str(), "/wt");
        assert_eq!(config.base_branch.as_str(), "main");

        assert!(ConvMode::Explore {
            worktree_path: None,
            next_taskmd_id_hint: None,
        }
        .worktree_config()
        .is_none());
        assert!(ConvMode::Direct.worktree_config().is_none());
    }

    /// Pin the concrete `conv_mode` JSON shape that phoenix-db migrations query
    /// via raw SQL `json_extract`. Those SQL string literals (`$.mode`='Work',
    /// `$.worktree_path`, `$.base_branch`, `$.branch_name`, …) are untyped and
    /// hand-authored in `crates/phoenix-db/src/migrations.rs`; the serde
    /// roundtrip tests above are symmetric and would still pass if the `mode`
    /// tag or a field key were renamed — silently breaking every migration's
    /// `json_extract` path and any runtime SQL that reads this column. This
    /// test fails loudly on such a rename. If you change a key here, update the
    /// SQL literals in migrations.rs in the same change.
    #[test]
    fn test_sql_json_extract_contract() {
        // Tag values the SQL matches on `$.mode`.
        let direct: Value = serde_json::to_value(ConvMode::Direct).unwrap();
        assert_eq!(direct["mode"], "Direct");

        let explore_none: Value = serde_json::to_value(ConvMode::Explore {
            worktree_path: None,
            next_taskmd_id_hint: None,
        })
        .unwrap();
        assert_eq!(explore_none["mode"], "Explore");
        // skip_serializing_if = Option::is_none: the key must be ABSENT, which
        // the migration-007 Explore backfill relies on to detect un-backfilled
        // rows (`$.worktree_path` IS NULL).
        assert!(explore_none.get("worktree_path").is_none());
        assert!(explore_none.get("next_taskmd_id_hint").is_none());

        let explore_some: Value = serde_json::to_value(ConvMode::Explore {
            worktree_path: Some(NonEmptyString::new("/wt/explore").unwrap()),
            next_taskmd_id_hint: Some(NonEmptyString::new("43002").unwrap()),
        })
        .unwrap();
        assert_eq!(explore_some["mode"], "Explore");
        assert_eq!(explore_some["worktree_path"], "/wt/explore");
        assert_eq!(explore_some["next_taskmd_id_hint"], "43002");

        // Work: SQL reads $.mode, $.worktree_path, $.base_branch, $.branch_name.
        let work: Value = serde_json::to_value(ConvMode::Work {
            branch_name: NonEmptyString::new("task-0042-fix-bug").unwrap(),
            worktree_path: NonEmptyString::new("/wt/abc").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
            task_id: NonEmptyString::new("YF042").unwrap(),
            task_title: NonEmptyString::new("Fix the bug").unwrap(),
        })
        .unwrap();
        assert_eq!(work["mode"], "Work");
        assert_eq!(work["worktree_path"], "/wt/abc");
        assert_eq!(work["base_branch"], "main");
        assert_eq!(work["branch_name"], "task-0042-fix-bug");

        // Branch: SQL reads the same path fields, and Branch must carry no task_id.
        let branch: Value = serde_json::to_value(ConvMode::Branch {
            branch_name: NonEmptyString::new("fix-login").unwrap(),
            worktree_path: NonEmptyString::new("/wt/login").unwrap(),
            base_branch: NonEmptyString::new("main").unwrap(),
        })
        .unwrap();
        assert_eq!(branch["mode"], "Branch");
        assert_eq!(branch["worktree_path"], "/wt/login");
        assert_eq!(branch["base_branch"], "main");
        assert_eq!(branch["branch_name"], "fix-login");
        assert!(branch.get("task_id").is_none());
    }
}

#[cfg(test)]
mod error_kind_tests {
    use super::*;

    #[test]
    fn silent_stall_skips_retry_only_for_server_network_and_timeout() {
        let stalled = LlmFailureObservation {
            attempt: LlmAttemptTiming {
                elapsed_ms: 120_000,
                provider_event_count: 0,
            },
            episode: LlmAttemptTiming {
                elapsed_ms: 120_000,
                provider_event_count: 0,
            },
        };
        for kind in [
            ErrorKind::ServerError,
            ErrorKind::Network,
            ErrorKind::TimedOut,
        ] {
            assert!(kind.is_silent_stall_failure(&stalled.attempt));
            assert_eq!(
                kind.auto_retry_policy_after(Some(&stalled)),
                AutoRetryPolicy::NoAutoRetry
            );
            assert_eq!(kind.auto_retry_policy_after(None), kind.auto_retry_policy());
        }
        for kind in [
            ErrorKind::RateLimit,
            ErrorKind::InvalidResponse,
            ErrorKind::ServerOverloaded,
            ErrorKind::Auth,
        ] {
            assert!(!kind.is_silent_stall_failure(&stalled.attempt));
            assert_eq!(
                kind.auto_retry_policy_after(Some(&stalled)),
                kind.auto_retry_policy()
            );
        }
    }

    #[test]
    fn overload_is_not_exposed_as_generic_auto_retryable() {
        assert!(ErrorKind::Network.is_generic_auto_retryable());
        assert!(ErrorKind::ServerOverloaded.is_auto_retryable());
        assert!(!ErrorKind::ServerOverloaded.is_generic_auto_retryable());
    }

    #[test]
    fn all_error_kinds_have_explicit_auto_retry_and_user_resume_policy() {
        use crate::domain::retry_policy::{AutoRetryPolicy, UserResumePolicy};

        const GENERIC: AutoRetryPolicy = AutoRetryPolicy::Generic {
            max_attempts: GENERIC_MAX_ATTEMPTS,
        };
        const OVERLOAD: AutoRetryPolicy = AutoRetryPolicy::ServerOverloaded {
            max_attempts: OVERLOAD_MAX_ATTEMPTS,
        };
        use ErrorKind::{
            Auth, Cancelled, ContentFilter, ContextCapacityConflict, ContextExhausted,
            InvalidRequest, InvalidResponse, Network, PlannedContextPressure, PromptRejected,
            RateLimit, ServerError, ServerOverloaded, SubAgentError, TimedOut, TurnLimitExhausted,
            UsageLimitReached,
        };

        let cases = [
            (Network, GENERIC, UserResumePolicy::Resumable),
            (RateLimit, GENERIC, UserResumePolicy::Resumable),
            (
                UsageLimitReached,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (ServerError, GENERIC, UserResumePolicy::Resumable),
            (InvalidResponse, GENERIC, UserResumePolicy::Resumable),
            (ServerOverloaded, OVERLOAD, UserResumePolicy::Resumable),
            (TimedOut, GENERIC, UserResumePolicy::Resumable),
            (
                Auth,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (
                InvalidRequest,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (
                PromptRejected,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::Resumable,
            ),
            (
                Cancelled,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
            (
                SubAgentError,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
            (
                ContextExhausted,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
            (
                ContextCapacityConflict,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
            (
                PlannedContextPressure,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
            (
                TurnLimitExhausted,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
            (
                ContentFilter,
                AutoRetryPolicy::NoAutoRetry,
                UserResumePolicy::NotResumable,
            ),
        ];

        for (kind, auto_retry, user_resume) in cases {
            assert_eq!(
                kind.auto_retry_policy(),
                auto_retry,
                "auto retry for {kind:?}"
            );
            assert_eq!(
                kind.user_resume_policy(),
                user_resume,
                "user resume for {kind:?}"
            );
        }
    }

    #[test]
    fn test_error_kind_serialization() {
        // Ensure ServerError serializes correctly (for DB/SSE compatibility)
        let json = serde_json::to_string(&ErrorKind::ServerError).unwrap();
        assert_eq!(json, "\"server_error\"");

        let parsed: ErrorKind = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, ErrorKind::ServerError);
    }
}

#[cfg(test)]
mod conversation_serde_tests {
    use super::*;
    use chrono::TimeZone;

    fn fixture_ts() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 4, 23, 12, 0, 0).unwrap()
    }

    #[test]
    fn finalized_tool_result_preserves_disposition_content_and_metadata() {
        let images = vec![ToolContentImage {
            media_type: "image/png".into(),
            data: "aW1hZ2U=".into(),
        }];
        let cases = [
            (
                ToolOutcome::Success {
                    output: "success output".into(),
                    display_data: Some(serde_json::json!({"detail": "success", "duration_ms": 1})),
                    images: images.clone(),
                    clearable_preview: None,
                },
                FinalizedToolDisposition::Success,
                "success output",
                false,
                images.clone(),
                serde_json::json!({"detail": "success", "duration_ms": 42}),
            ),
            (
                ToolOutcome::Error {
                    output: "error output".into(),
                    display_data: Some(serde_json::json!({"detail": "error"})),
                    images: images.clone(),
                },
                FinalizedToolDisposition::Error,
                "error output",
                true,
                images,
                serde_json::json!({"detail": "error", "duration_ms": 42}),
            ),
            (
                ToolOutcome::Cancelled {
                    message: "cancelled by user".into(),
                },
                FinalizedToolDisposition::Cancelled,
                "cancelled by user",
                false,
                vec![],
                serde_json::json!({"duration_ms": 42}),
            ),
            (
                ToolOutcome::TrustedInstructions {
                    output: "private live instructions: do not persist".into(),
                },
                FinalizedToolDisposition::TrustedInstructions,
                "Authenticated built-in skill instructions were delivered for this live request.",
                false,
                vec![],
                serde_json::json!({"duration_ms": 42}),
            ),
        ];

        for (outcome, disposition, content, is_error, images, display_data) in cases {
            let finalized = FinalizedToolResult::new(
                "assistant:1",
                "conversation:2",
                17,
                fixture_ts(),
                &ToolResult {
                    tool_use_id: "tool:3".into(),
                    outcome,
                    duration_ms: Some(42),
                },
            );
            assert_eq!(finalized.disposition(), disposition);
            let row = finalized.row();
            assert_eq!(row.message_id, "tool-result:11:assistant:1:tool:3");
            assert_eq!(row.conversation_id, "conversation:2");
            assert_eq!(row.sequence_id, 17);
            assert_eq!(row.created_at, fixture_ts());
            assert_eq!(row.message_type, MessageType::Tool);
            assert_eq!(row.origin, InputOrigin::SystemGenerated);
            assert!(row.usage_data.is_none());
            assert_eq!(row.display_data, Some(display_data));
            assert_eq!(
                row.content,
                MessageContent::Tool(ToolContent {
                    tool_use_id: "tool:3".into(),
                    content: content.into(),
                    is_error,
                    images,
                    clearable_preview: None,
                })
            );
            let expected = serde_json::to_value(row).unwrap();
            assert_eq!(
                serde_json::to_value(finalized.into_message()).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn finalized_tool_result_preserves_nonobject_display_data_and_optional_duration() {
        let cases = [
            (None, None, None),
            (
                Some(serde_json::json!({"detail": "kept"})),
                None,
                Some(serde_json::json!({"detail": "kept"})),
            ),
            (
                Some(serde_json::json!(["nonobject"])),
                Some(42),
                Some(serde_json::json!(["nonobject"])),
            ),
            (
                Some(serde_json::Value::Null),
                Some(42),
                Some(serde_json::Value::Null),
            ),
        ];
        for (display_data, duration_ms, expected) in cases {
            let finalized = FinalizedToolResult::new(
                "assistant",
                "conversation",
                1,
                fixture_ts(),
                &ToolResult {
                    tool_use_id: "tool".into(),
                    outcome: ToolOutcome::Success {
                        output: "ok".into(),
                        display_data,
                        images: vec![],
                        clearable_preview: None,
                    },
                    duration_ms,
                },
            );
            assert_eq!(finalized.row().display_data, expected);
        }
    }

    fn fixture(continued_in_conv_id: Option<String>) -> Conversation {
        Conversation {
            id: "conv-1".to_string(),
            product_conversation_id: ProductConversationId::parse("conv-1")
                .expect("conversation id is non-empty"),
            slug: Some("test-conv".to_string()),
            title: Some("Test Conv".to_string()),
            cwd: "/tmp/work".to_string(),
            parent_conversation_id: None,
            user_initiated: true,
            state: ConvState::Idle,
            state_updated_at: fixture_ts(),
            created_at: fixture_ts(),
            updated_at: fixture_ts(),
            archived: false,
            transcript_generation: 1,
            model: None,
            project_id: None,
            effort: None,
            service_tier: crate::domain::llm_types::ServiceTier::Standard,
            conv_mode: ConvMode::Explore {
                worktree_path: None,
                next_taskmd_id_hint: None,
            },
            runtime_role: RuntimeRole::User,
            attached_work_scope_id: None,
            desired_base_branch: None,
            message_count: 0,
            seed_parent_id: None,
            seed_label: None,
            continued_in_conv_id,

            llm_language: crate::llm_language::LlmLanguage::default(),
            spawned_from_conversation_id: None,
        }
    }

    #[test]
    fn attached_work_scope_keeps_established_wire_key() {
        let mut conversation = fixture(None);
        conversation.attached_work_scope_id = Some(WorkScopeId::parse("scope-a").unwrap());

        let json = serde_json::to_value(&conversation).unwrap();
        assert_eq!(
            json.get("work_scope_id"),
            Some(&serde_json::json!("scope-a"))
        );
        assert!(json.get("attached_work_scope_id").is_none());

        let parsed: Conversation = serde_json::from_value(json).unwrap();
        assert_eq!(
            parsed.attached_work_scope_id,
            conversation.attached_work_scope_id
        );
    }

    /// REQ-BED-030 Phase 1: Conversation round-trips through serde with
    /// `continued_in_conv_id` absent (the default for pre-continuation rows).
    /// The field uses `skip_serializing_if = "Option::is_none"`, so the wire
    /// form omits the key entirely when None.
    #[test]
    fn continued_in_conv_id_none_round_trips() {
        let original = fixture(None);
        let json = serde_json::to_value(&original).unwrap();
        assert!(
            json.get("continued_in_conv_id").is_none(),
            "None should be omitted from serialization, got: {json}"
        );
        let parsed: Conversation = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.continued_in_conv_id, None);
        assert_eq!(parsed.id, original.id);
    }

    /// REQ-BED-030 Phase 1: Conversation round-trips with
    /// `continued_in_conv_id = Some(...)` — the wire form includes the key
    /// and deserialization preserves the pointer.
    #[test]
    fn continued_in_conv_id_some_round_trips() {
        let original = fixture(Some("other-conv-id".to_string()));
        let json = serde_json::to_value(&original).unwrap();
        assert_eq!(
            json.get("continued_in_conv_id"),
            Some(&serde_json::Value::String("other-conv-id".to_string())),
        );
        let parsed: Conversation = serde_json::from_value(json).unwrap();
        assert_eq!(
            parsed.continued_in_conv_id,
            Some("other-conv-id".to_string())
        );
    }

    /// REQ-BED-030 Phase 1: legacy DB rows that predate the column deserialize
    /// cleanly — `#[serde(default)]` fills `None` when the key is absent.
    #[test]
    fn continued_in_conv_id_defaults_to_none_for_legacy_rows() {
        let mut json = serde_json::to_value(fixture(None)).unwrap();
        if let serde_json::Value::Object(ref mut map) = json {
            map.remove("continued_in_conv_id");
        }
        let parsed: Conversation = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.continued_in_conv_id, None);
    }

    /// Task 13023: tool-result rows in `messages.content` written before the
    /// `images` feature deserialize cleanly to an empty `images` vec. This is
    /// an owned backward-compat decision (those rows genuinely had no images),
    /// not a pending-migration shim — this test locks the contract so a future
    /// change to a hard error is a deliberate, visible break.
    #[test]
    fn pre_images_tool_rows_deserialize_to_empty_images() {
        // ToolOutcome::Success / Error — the persisted tag-shaped JSON with no
        // `images` key, as old rows were written.
        let success: ToolOutcome =
            serde_json::from_str(r#"{"type":"success","output":"ok"}"#).unwrap();
        match success {
            ToolOutcome::Success { images, .. } => assert!(images.is_empty()),
            other @ (ToolOutcome::Error { .. }
            | ToolOutcome::TrustedInstructions { .. }
            | ToolOutcome::Cancelled { .. }) => {
                panic!("expected Success, got {other:?}")
            }
        }
        let error: ToolOutcome =
            serde_json::from_str(r#"{"type":"error","output":"boom"}"#).unwrap();
        match error {
            ToolOutcome::Error { images, .. } => assert!(images.is_empty()),
            other @ (ToolOutcome::Success { .. }
            | ToolOutcome::TrustedInstructions { .. }
            | ToolOutcome::Cancelled { .. }) => {
                panic!("expected Error, got {other:?}")
            }
        }

        // ToolContent — old tool-result message content with no `images` key.
        let content: ToolContent =
            serde_json::from_str(r#"{"tool_use_id":"t1","content":"out","is_error":false}"#)
                .unwrap();
        assert!(content.images.is_empty());
    }
}

#[cfg(test)]
mod clearable_preview_tests {
    use super::{ClearablePreviewKind, PreviewedText, ToolContent};
    use proptest::prelude::*;

    fn diff(before: &str, preview: &str, after: &str) -> PreviewedText {
        PreviewedText::from_parts(before, preview, after, ClearablePreviewKind::UnifiedDiff)
            .unwrap()
    }

    #[test]
    fn empty_preview_is_not_a_preview() {
        assert!(
            PreviewedText::from_parts("r", "", "", ClearablePreviewKind::UnifiedDiff).is_none()
        );
    }

    #[test]
    fn cleared_text_keeps_record_and_hunk_headers() {
        let tc = ToolContent::with_preview(
            "t",
            diff(
                "r\n",
                "<diff>\n@@ -1 +1 @@\n-a\n+b\n@@ -5,2 +5,3 @@\n x\n</diff>",
                "\nnext",
            ),
            Vec::new(),
        );
        assert_eq!(
            tc.cleared_text("<m>").unwrap(),
            "r\n@@ -1 +1 @@\n@@ -5,2 +5,3 @@\n<m>\nnext"
        );
        assert!(ToolContent::new("t", "plain", false)
            .cleared_text("<m>")
            .is_none());
    }

    #[test]
    fn absent_key_deserializes_to_none_and_none_is_not_written() {
        let old = r#"{"tool_use_id":"t","content":"c","is_error":false}"#;
        let tc: ToolContent = serde_json::from_str(old).unwrap();
        assert!(tc.clearable_preview().is_none());
        assert_eq!(serde_json::to_string(&tc).unwrap(), old);
    }

    #[test]
    fn preview_round_trips_through_serde() {
        let tc =
            ToolContent::with_preview("t", diff("receipt\n", "<diff>x</diff>", ""), Vec::new());
        let back: ToolContent = serde_json::from_str(&serde_json::to_string(&tc).unwrap()).unwrap();
        assert_eq!(back, tc);
        assert!(back.clearable_preview().is_some());
    }

    /// A stored span is untrusted: one that does not fit its row is dropped
    /// on load and the row keeps its whole text.
    #[test]
    fn invalid_stored_spans_are_dropped_on_load() {
        for (start, end, content, is_error) in [
            (3, 3, "abcdef", false),
            (2, 99, "abcdef", false),
            (2, 1, "abcdef", false),
            (1, 3, "é-x", false),
            (0, 3, "abcdef", true),
        ] {
            let json = serde_json::json!({
                "tool_use_id": "t",
                "content": content,
                "is_error": is_error,
                "clearable_preview": {"start": start, "end": end, "kind": "unified_diff"},
            });
            let tc: ToolContent = serde_json::from_value(json).unwrap();
            assert!(
                tc.clearable_preview().is_none(),
                "{start}..{end} on {content:?}"
            );
            assert_eq!(tc.content(), content);
        }
    }

    #[test]
    fn replacing_content_drops_the_preview() {
        let mut tc = ToolContent::with_preview("t", diff("r\n", "<diff>x</diff>", ""), Vec::new());
        tc.replace_content("other".into());
        assert!(tc.clearable_preview().is_none());
    }

    proptest! {
        /// For any parts, the assembled text is their concatenation, and
        /// clearing keeps every byte outside the preview verbatim.
        #[test]
        fn clearing_preserves_text_outside_the_preview(
            before in "\\PC{0,48}",
            preview in "\\PC{1,48}",
            after in "\\PC{0,48}",
            marker in "\\PC{0,16}",
        ) {
            let text = diff(&before, &preview, &after);
            prop_assert_eq!(text.text(), format!("{before}{preview}{after}"));
            let tc = ToolContent::with_preview("t", text, Vec::new());
            let cleared = tc.cleared_text(&marker).unwrap();
            prop_assert!(cleared.starts_with(&before));
            prop_assert!(cleared.ends_with(&after));
            prop_assert!(cleared.contains(&marker));
            let back: ToolContent =
                serde_json::from_str(&serde_json::to_string(&tc).unwrap()).unwrap();
            prop_assert_eq!(back, tc);
        }
    }
}
