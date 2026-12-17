//! SSE wire format — typed serialization boundary.
//!
//! This module is the single Rust-side source of truth for the shape of SSE
//! events on the wire. `SseWireEvent` (internally tagged by `type`) replaces
//! the hand-rolled `json!()` macros that used to live in [`super::sse`]: every
//! broadcast [`crate::runtime::SseEvent`] is projected into an
//! `SseWireEvent`, then `serde_json::to_string`'d into the SSE `data:` line.
//!
//! The typed path doubles as the codegen source: `#[derive(ts_rs::TS)]` +
//! `#[ts(export)]` emits `ui/src/generated/sse.ts` during `cargo test` (see
//! `export_sse_types`). The generated file is checked into git and CI fails
//! if it drifts from the Rust types (`./dev.py check` runs
//! `git diff --exit-code ui/src/generated/`). That closes the loop: the
//! Rust type, the TS type, and the runtime valibot schema (typed against the
//! generated TS in `ui/src/sseSchemas.ts`) cannot disagree without tripping
//! a compile error or a CI gate — see task 02677.
//!
//! ### Deliberately opaque fields
//!
//! A few fields are carried as `serde_json::Value` and surface as `unknown`
//! on the TS side rather than being unfolded into generated types:
//!
//! - `EnrichedMessage.content` — the `MessageContent` union is large,
//!   already treated as `v.unknown()` on the client (see
//!   `ui/src/sseSchemas.ts`), and structurally unfolding it here would
//!   duplicate the existing hand-authored `MessageContent` TS type. The UI
//!   pattern-matches on `message_type` + structural access and casts as
//!   needed.
//! - `EnrichedMessage.display_data` — free-form UI hinting payload that
//!   varies by tool.
//! - `EnrichedConversation` (as referenced from `SseWireEvent::Init`) —
//!   the full conversation shape is hand-authored in `ui/src/api.ts` as
//!   `Conversation`; the generated wire types reference it as `unknown` to
//!   avoid duplicating a large record here. Only the two load-bearing
//!   envelope fields (`sequence_id`, `last_sequence_id`) need the codegen
//!   guarantee.
//! - `SseWireEvent::StateChange.state` — `ConvState` is a deeply-nested
//!   discriminated union. The UI routes it through `parseConversationState`
//!   which performs its own validation; duplicating the union in ts-rs
//!   would undo the "single source of truth" win and pull in many
//!   transitive types.
//! - `SseWireEvent::ConversationUpdate.conversation` — the reducer merges
//!   it shallowly onto `Conversation`; forward-compat dominates over
//!   enforcement.
//!
//! These are marked with `#[ts(type = "unknown")]` so the emitted TS
//! matches the wire reality and matches what the valibot schemas already
//! declare.

use chrono::{DateTime, Utc};
use phoenix_core::domain::bash_progress::BashToolProgress;
use serde::Serialize;
use serde_json::Value;
use ts_rs::TS;

use crate::chain_runtime::ChainSseEvent;
use crate::db::{ErrorKind, Message, MessageType, UsageData};
use crate::runtime::{
    user_facing_error::UserFacingError, ConversationMetadataUpdate, EnrichedConversation, SseEvent,
};
use crate::state_machine::event::SteerEntry;
use phoenix_core::domain::db_schema::InputOrigin;

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct ErrorPresentation {
    pub kind: ErrorKind,
    pub can_auto_retry: bool,
    pub can_user_resume: bool,
}

impl ErrorPresentation {
    fn from_kind(kind: &ErrorKind) -> Self {
        Self {
            kind: kind.clone(),
            can_auto_retry: kind.is_generic_auto_retryable(),
            can_user_resume: kind.is_user_resumable(),
        }
    }
}

/// A message enriched for API output: bash `tool_use` blocks have their
/// `display` field merged into `content`. This is what `EnrichedMessage`
/// carries on the wire; `crate::db::Message` (the DB record) is the input.
///
/// The transformation is implemented by [`enrich_content`] below, which
/// walks the `content` JSON and merges `display_data.bash[*].display` into
/// matching `tool_use` blocks. The semantics match the old
/// `enrich_message_for_api(&Message) -> Value` helper byte-for-byte.
///
/// `content` and `display_data` stay as `serde_json::Value` — see the module
/// docs for the rationale.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct EnrichedMessage {
    pub message_id: String,
    pub origin: InputOrigin,
    pub event_presentation: Option<super::event_presentation::EventPresentation>,
    /// The blocking question this message answered or dismissed (REQ-AUQ-014).
    pub question_resolution: Option<phoenix_core::domain::db_schema::QuestionResolution>,
    pub conversation_id: String,
    pub sequence_id: i64,
    pub message_type: MessageType,
    #[ts(type = "unknown")]
    pub content: Value,
    #[ts(type = "unknown | null")]
    pub display_data: Option<Value>,
    pub usage_data: Option<UsageData>,
    pub created_at: DateTime<Utc>,
}

impl EnrichedMessage {
    pub(crate) fn new(
        msg: &Message,
        presentations: &super::event_presentation::EventPresentations,
    ) -> Self {
        let content = enrich_content(msg);
        Self {
            message_id: msg.message_id.clone(),
            origin: msg.origin.clone(),
            event_presentation: presentations.for_message(msg),
            question_resolution: presentations.resolution_by(msg),
            conversation_id: msg.conversation_id.clone(),
            sequence_id: msg.sequence_id,
            message_type: msg.message_type,
            content,
            display_data: msg.display_data.clone(),
            usage_data: msg.usage_data.clone(),
            created_at: msg.created_at,
        }
    }
}

/// Browser-facing projection of a durable steering-queue entry.
///
/// Executor-only delivery fields are absent by construction: the UI renders
/// the submitted content while the runtime retains the richer LLM payload.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct QueuedSteeringMessage {
    pub message_id: String,
    pub origin: InputOrigin,
    pub text: String,
    #[ts(type = "Array<unknown>")]
    pub images: Vec<phoenix_core::domain::db_schema::ImageData>,
    #[ts(type = "Array<unknown>")]
    pub files: Vec<phoenix_core::domain::db_schema::FileAttachment>,
}

impl From<&SteerEntry> for QueuedSteeringMessage {
    fn from(entry: &SteerEntry) -> Self {
        Self {
            message_id: entry.message_id.clone(),
            origin: entry.origin.clone(),
            text: entry.text.clone(),
            images: entry.images.clone(),
            files: entry.files.clone(),
        }
    }
}

impl From<SteerEntry> for QueuedSteeringMessage {
    fn from(entry: SteerEntry) -> Self {
        Self::from(&entry)
    }
}

/// Serialize `msg.content` and, for agent messages, merge
/// `msg.display_data.bash[*].display` into matching `tool_use` blocks.
///
/// `MessageContent` serializes transparently to its inner value, so
/// `to_value(&msg.content)` is byte-for-byte identical to the `content`
/// sub-tree of `to_value(msg)` — serializing the field directly avoids
/// building (and discarding) the surrounding envelope on every message.
fn enrich_content(msg: &Message) -> Value {
    let mut content = serde_json::to_value(&msg.content).unwrap_or(Value::Null);

    if msg.message_type != MessageType::Agent {
        return content;
    }

    let Some(display_data) = &msg.display_data else {
        return content;
    };

    merge_bash_displays_into_content(&mut content, display_data);
    content
}

/// `display_data` shape: `{ "bash": [{ "tool_use_id": "...", "display": "..." }] }`.
/// Mutates `content` to set `display` on matching bash `tool_use` blocks.
///
/// The `bash` array is small (one entry per bash tool call in the turn), so a
/// linear scan per block is cheaper than building a lookup map and avoids the
/// per-message `HashMap` plus its key/value `String` allocations.
fn merge_bash_displays_into_content(content: &mut Value, display_data: &Value) {
    let Some(bash) = display_data.get("bash").and_then(Value::as_array) else {
        return;
    };
    if bash.is_empty() {
        return;
    }

    let Some(blocks) = content.as_array_mut() else {
        return;
    };

    for block in blocks.iter_mut() {
        let is_bash_tool_use = block.get("type").and_then(|t| t.as_str()) == Some("tool_use")
            && block.get("name").and_then(|n| n.as_str()) == Some("bash");
        if !is_bash_tool_use {
            continue;
        }
        // Resolve the display string while `block` is borrowed immutably; the
        // borrow ends before the mutable `as_object_mut` below. `next_back()`
        // preserves the prior map-based last-wins behaviour for the (data-bug)
        // case of a duplicated `tool_use_id`.
        let display = block.get("id").and_then(Value::as_str).and_then(|id| {
            bash.iter()
                .filter_map(|item| {
                    let tid = item.get("tool_use_id")?.as_str()?;
                    (tid == id).then(|| item.get("display")?.as_str()).flatten()
                })
                .next_back()
                .map(str::to_string)
        });
        if let Some(display) = display {
            if let Some(obj) = block.as_object_mut() {
                obj.insert("display".to_string(), Value::String(display));
            }
        }
    }
}

/// Wire-format `SseEvent`. Single source of truth for what each variant looks
/// like on the `data:` line of an SSE frame. Every broadcast-side
/// [`SseEvent`] is explicitly projected with event presentations into
/// `SseWireEvent`, then serialized through `serde_json::to_string`.
///
/// `#[serde(tag = "type", rename_all = "snake_case")]` puts the discriminant
/// on the wire as the `type` field — matches the old `json!()` shape and what
/// the TS schemas + `EventSource.addEventListener(eventType, ...)` calls
/// consume.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum SseWireEvent {
    /// Full state snapshot at connect / reconnect.
    Init {
        sequence_id: i64,
        /// Hand-authored TS type `Conversation` in `ui/src/api.ts` is the
        /// consumer; we pass `unknown` through codegen so the generated file
        /// doesn't duplicate the large conversation record. Boxed to keep
        /// `SseWireEvent`'s enum discriminant small (matches the upstream
        /// `SseEvent::Init.conversation: Box<_>` indirection).
        #[ts(type = "unknown")]
        conversation: Box<InitConversation>,
        /// `EnrichedMessage` is exported as its own generated type for
        /// callers that want the Rust-derived shape, but the init payload
        /// carries it as `unknown[]` so the UI's hand-authored `Message`
        /// type (`ui/src/api.ts`) — slightly narrower in a few places —
        /// doesn't structurally clash with the codegen output. The
        /// valibot schema validates each element against `MessageSchema`
        /// and transforms to `Message` at that boundary.
        #[ts(type = "Array<unknown>")]
        messages: Vec<EnrichedMessage>,
        /// Durable server-authoritative steering queue at snapshot time.
        steering_messages: Vec<QueuedSteeringMessage>,
        agent_working: bool,
        presentation_mode: String,
        last_sequence_id: i64,
        stream_incarnation: String,
        context_window_size: u64,
        project_name: Option<String>,
        transcript_generation: i64,
        /// `ReplayRing` anchor: the seq of the last persisted Message at
        /// subscribe time. Every entry in `pending_events` has
        /// `sequence_id > pending_anchor_sequence_id`. See
        /// `sse_wire.allium` `InitSnapshot`.
        pending_anchor_sequence_id: i64,
        /// `ReplayRing` contents at subscribe time. Each entry is a full
        /// `SseWireEvent` (already converted from the runtime `SseEvent`),
        /// so the client can route through its normal per-event listeners
        /// after the DB snapshot lands. Empty when `pending_truncated`.
        /// `Init` is structurally excluded from this list by construction —
        /// the ring never accepts `Init` entries (it is per-stream, never
        /// broadcast) — but the type does not enforce this exclusion.
        ///
        /// Exported as `Array<unknown>` on the TS side (same pattern as
        /// `messages`) so the valibot schema can validate per-entry shape
        /// via the existing per-event schemas without needing a recursive
        /// `SseWireEvent` schema. Phase 3 (`tasks/62002`) wires that
        /// validation into the reducer's init path.
        #[ts(type = "Array<unknown>")]
        pending_events: Vec<SseWireEvent>,
        /// True iff the ring overflowed since the last anchor; clients
        /// should fall back to DB-only state and wait for the next live
        /// event. Q3 resolution in `sse_wire.allium`.
        pending_truncated: bool,
        transcript_coverage: crate::runtime::TranscriptCoverage,
        opening: Option<super::types::ContinuationOpeningView>,
        /// Live activity of the sub-agents this conversation is waiting on, at
        /// subscribe time. Later changes arrive as `SubAgentActivity` events.
        sub_agent_activity: Vec<SubAgentActivity>,
    },
    /// A newly-persisted message joins the conversation. The envelope
    /// `sequence_id` equals `message.sequence_id` by construction.
    Message {
        sequence_id: i64,
        /// See the note on `Init.messages` — the message payload is
        /// validated against `MessageSchema` and transformed to the UI's
        /// `Message` type at the valibot boundary.
        #[ts(type = "unknown")]
        message: Box<EnrichedMessage>,
        opening: Option<super::types::ContinuationOpeningView>,
    },
    /// In-place mutation of an existing message's mutable fields.
    MessageUpdated {
        opening: Option<super::types::ContinuationOpeningView>,
        sequence_id: i64,
        message_id: String,
        #[ts(type = "unknown | null")]
        display_data: Option<Value>,
        #[ts(type = "unknown | null")]
        content: Option<Value>,
        /// Tool-execution duration in milliseconds. Present only when the
        /// `MessageUpdated` event is emitted for a tool-result message;
        /// absent (`undefined` on the TS side) for all other update paths.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        duration_ms: Option<u64>,
        /// Conversation transcript generation after a persisted mutation commits.
        transcript_generation: Option<i64>,
    },
    /// Conversation phase transition. `state` is opaque here — the UI has
    /// its own tagged-union validator (`parseConversationState`). States that
    /// carry an `error_kind` additionally carry typed presentation policy.
    StateChange {
        sequence_id: i64,
        #[ts(type = "unknown")]
        state: Value,
        presentation_mode: String,
        /// Server clock at which the conversation entered this state — the
        /// same `Conversation.state_updated_at: DateTime<Utc>` value the
        /// runtime bumps on every state transition. RFC3339 on the wire,
        /// matching the existing Init carrier (which carries the same
        /// field via `#[serde(flatten)]` on `EnrichedConversation`); the
        /// client converts to ms once at the SSE-handler boundary.
        ///
        /// Specs: `specs/working-phase-visibility/` REQ-WPV-001.
        state_updated_at: DateTime<Utc>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<ErrorPresentation>,
    },
    /// First-byte marker: emitted exactly once per LLM request,
    /// immediately before the first `Token` event for the same
    /// `request_id`. Drives the `StateBar`'s `awaiting LLM response Ns`
    /// → `streaming` transition. Spec:
    /// `specs/working-phase-visibility/` REQ-WPV-007.
    LlmFirstByte {
        sequence_id: i64,
        request_id: String,
    },
    /// Retry-context marker: emitted from the executor's
    /// `Effect::ScheduleRetry` handler immediately before the spawned
    /// backoff sleep. Drives the `StateBar`'s `(retry K/N <reason>)`
    /// suffix per specs/working-phase-visibility/ REQ-WPV-003 and
    /// specs/llm-retry-visibility/. Replays via the ephemeral SSE ring
    /// so mid-backoff reconnects reconstruct the suffix.
    LlmAttempt {
        sequence_id: i64,
        attempt: u32,
        max_attempts: u32,
        reason: phoenix_llm::LlmAttemptReason,
        backing_off_ms: u64,
        #[ts(optional)]
        #[serde(skip_serializing_if = "Option::is_none")]
        resets_at: Option<DateTime<Utc>>,
    },
    /// Ephemeral streaming token (LLM delta).
    Token {
        sequence_id: i64,
        text: String,
        request_id: String,
    },
    /// Agent reached an idle state and is no longer working.
    AgentDone { sequence_id: i64 },
    /// Conversation hit a terminal state — the terminal subsystem uses this
    /// to tear down PTYs.
    ConversationBecameTerminal { sequence_id: i64 },
    /// Partial conversation metadata update.
    ConversationUpdate {
        sequence_id: i64,
        #[ts(type = "unknown")]
        conversation: ConversationMetadataUpdate,
    },
    /// User-facing error. Carries both a flattened `message` (what the
    /// existing toast renders) and the typed `error` payload for
    /// kind-aware affordances.
    Error {
        sequence_id: i64,
        message: String,
        /// Generated as `unknown` — the existing UI reads only the flat
        /// `message` field. Kind-aware consumers can narrow against
        /// `UserFacingError` (also exported by ts-rs for future use).
        #[ts(type = "unknown")]
        error: UserFacingError,
    },
    /// REQ-BED-032 step 6: a conversation has just been hard-deleted (its
    /// row is gone from `SQLite`, all per-conversation resources cleaned
    /// up). UI consumers refresh sidebar / navigation in response. Emitted
    /// once per hard-delete, after every cascade step.
    ConversationHardDeleted {
        sequence_id: i64,
        conversation_id: String,
        deleted_conversation_ids: Vec<String>,
    },
    /// Browser session liveness changed for the conversation this SSE
    /// stream represents. `active = true` is fired exactly once when a
    /// browser session is created in `BrowserSessionManager`; `false`
    /// fires when it's removed (kill or idle cleanup). The
    /// `conversation_id` is implied by the per-conversation broadcaster
    /// scope and not re-emitted on the wire.
    BrowserSessionState { sequence_id: i64, active: bool },
    /// Bounded ephemeral output snapshot for the active bash invocation.
    BashToolProgress {
        sequence_id: i64,
        tool_use_id: String,
        progress: BashToolProgress,
    },
    /// A steering message was accepted and queued for later delivery.
    /// Emitted immediately when the user's message is buffered rather than
    /// processed. The UI shows the message with a "Queued" indicator.
    SteerMessageQueued {
        sequence_id: i64,
        message: QueuedSteeringMessage,
        queue_position: usize,
    },
    /// A durable steering entry was removed before delivery.
    SteerMessageCancelled {
        sequence_id: i64,
        message_id: String,
    },
    /// Mid-stream quota snapshot from the codex backend. Ephemeral.
    RateLimitSnapshot {
        sequence_id: i64,
        snapshot: phoenix_llm::QuotaDetails,
    },
    /// A work-affine resource in this conversation's `ResourceScopeKey` changed
    /// state. Carries the full refreshed `WorkScopeInventory` snapshot
    /// (REQ-WSUI-007) — not a delta. `WorkScopeInventory` derives `ts_rs::TS`
    /// in `phoenix-core`, so it is referenced directly here (like
    /// `QuotaDetails` on `RateLimitSnapshot`) and emitted to the generated TS.
    WorkScopeUpdate {
        sequence_id: i64,
        inventory: phoenix_core::domain::work_scope_inventory::WorkScopeInventory,
    },
    /// A pending sub-agent of this conversation changed phase or scheduled a
    /// retry. Carries that child's full current activity, not a delta.
    SubAgentActivity {
        sequence_id: i64,
        activity: SubAgentActivity,
    },
}

/// Live phase of one pending sub-agent, as shown on its parent's stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct SubAgentActivity {
    /// Matches `PendingSubAgent.agent_id` in the parent's state.
    pub agent_id: String,
    pub child_id: String,
    /// The child's state, as `StateChange.state.type`.
    pub state: phoenix_core::domain::sm_state::ConvStateKind,
    /// The tool the child is running, while it runs tools.
    pub tool: Option<String>,
    pub state_updated_at: DateTime<Utc>,
    pub retry: Option<SubAgentRetry>,
    /// Present while the child waits for its credential source to recover.
    pub reconnect: Option<SubAgentReconnect>,
}

impl SubAgentActivity {
    #[must_use]
    pub fn of_child(
        agent_id: String,
        child_id: String,
        state: &crate::state_machine::state::ConvState,
        state_updated_at: DateTime<Utc>,
        retry: Option<SubAgentRetry>,
        reconnect: Option<SubAgentReconnect>,
    ) -> Self {
        let tool =
            if let crate::state_machine::state::ConvState::ToolExecuting { current_tool, .. } =
                state
            {
                Some(current_tool.name().to_string())
            } else {
                None
            };
        Self {
            agent_id,
            child_id,
            state: state.kind(),
            tool,
            state_updated_at,
            retry,
            reconnect,
        }
    }
}

/// A sub-agent's bounded wait for its credential source to finish recovering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct SubAgentReconnect {
    /// When the child stops waiting and fails with a timeout.
    pub deadline_at: DateTime<Utc>,
}

/// The automatic retry a sub-agent last scheduled in its current request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct SubAgentRetry {
    /// The attempt the retry is scheduled for.
    pub attempt: u32,
    pub max_attempts: u32,
    pub reason: phoenix_llm::LlmAttemptReason,
    /// When the retried attempt is dispatched.
    pub retry_at: DateTime<Utc>,
}

impl SseWireEvent {
    /// SSE `event:` label for this variant — matches the tag used by
    /// `EventSource.addEventListener` on the client.
    pub fn event_type(&self) -> &'static str {
        match self {
            SseWireEvent::Init { .. } => "init",
            SseWireEvent::Message { .. } => "message",
            SseWireEvent::MessageUpdated { .. } => "message_updated",
            SseWireEvent::StateChange { .. } => "state_change",
            SseWireEvent::LlmFirstByte { .. } => "llm_first_byte",
            SseWireEvent::LlmAttempt { .. } => "llm_attempt",
            SseWireEvent::Token { .. } => "token",
            SseWireEvent::AgentDone { .. } => "agent_done",
            SseWireEvent::ConversationBecameTerminal { .. } => "conversation_became_terminal",
            SseWireEvent::ConversationUpdate { .. } => "conversation_update",
            SseWireEvent::Error { .. } => "error",
            SseWireEvent::ConversationHardDeleted { .. } => "conversation_hard_deleted",
            SseWireEvent::BrowserSessionState { .. } => "browser_session_state",
            SseWireEvent::BashToolProgress { .. } => "bash_tool_progress",
            SseWireEvent::SteerMessageQueued { .. } => "steer_message_queued",
            SseWireEvent::SteerMessageCancelled { .. } => "steer_message_cancelled",
            SseWireEvent::RateLimitSnapshot { .. } => "rate_limit_snapshot",
            SseWireEvent::WorkScopeUpdate { .. } => "work_scope_update",
            SseWireEvent::SubAgentActivity { .. } => "sub_agent_activity",
        }
    }
}

#[derive(Debug, Clone)]
pub struct InitConversation {
    inner: EnrichedConversation,
    stop_occurrence: Option<String>,
}

impl Serialize for InitConversation {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut conversation =
            serde_json::to_value(&self.inner).map_err(serde::ser::Error::custom)?;
        if let Some(state) = conversation.get_mut("state") {
            add_stop_occurrence(state, self.stop_occurrence.as_deref());
        }
        conversation.serialize(serializer)
    }
}

fn add_stop_occurrence(state: &mut serde_json::Value, occurrence: Option<&str>) {
    if let (Some(occurrence), Some(fields)) = (occurrence, state.as_object_mut()) {
        fields.insert("stop_occurrence".into(), occurrence.into());
    }
}

fn owner_stop_occurrence(
    audience: StopOccurrenceAudience,
    state: &crate::db::ConvState,
    runtime_stop: Option<&crate::runtime::traits::RuntimeStopOccurrence>,
) -> Option<String> {
    if !matches!(audience, StopOccurrenceAudience::Owner) {
        return None;
    }
    if let crate::db::ConvState::Provisioning { job_id, .. } = state {
        Some(format!("creation:{job_id}"))
    } else {
        runtime_stop.map(crate::runtime::traits::RuntimeStopOccurrence::wire_value)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum StopOccurrenceAudience {
    Owner,
    Redacted,
}

impl SseWireEvent {
    /// Observability-only JSON size of the base event with redacted presentations.
    /// Excludes database-backed private presentation data and SSE framing; this is
    /// an approximation of delivery size, not a sendable wire projection.
    pub(crate) fn replay_payload_size(event: &SseEvent) -> Result<usize, serde_json::Error> {
        let wire = Self::with_presentations(
            event.clone(),
            &super::event_presentation::EventPresentations::redacted(),
        );
        serde_json::to_vec(&wire).map(|bytes| bytes.len())
    }

    pub(crate) fn with_presentations(
        event: SseEvent,
        presentations: &super::event_presentation::EventPresentations,
    ) -> Self {
        Self::project(event, presentations, StopOccurrenceAudience::Redacted)
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn project(
        event: SseEvent,
        presentations: &super::event_presentation::EventPresentations,
        stop_audience: StopOccurrenceAudience,
    ) -> Self {
        match event {
            SseEvent::Init {
                sequence_id,
                conversation,
                runtime_stop,
                transcript,
                steering_messages,
                agent_working,
                presentation_mode,
                last_sequence_id,
                stream_incarnation,
                context_window_size,
                project_name,
                transcript_generation,
                pending_anchor_sequence_id,
                pending_events,
                pending_truncated,
                opening,
                sub_agent_activity,
            } => {
                let (messages, transcript_coverage) = transcript.into_parts();
                SseWireEvent::Init {
                    sequence_id,
                    conversation: Box::new(InitConversation {
                        stop_occurrence: owner_stop_occurrence(
                            stop_audience,
                            &conversation.inner.0.state,
                            runtime_stop.as_ref(),
                        ),
                        inner: *conversation,
                    }),
                    messages: messages
                        .iter()
                        .map(|message| presentations.enrich(message))
                        .collect(),
                    steering_messages: steering_messages
                        .iter()
                        .map(QueuedSteeringMessage::from)
                        .collect(),
                    agent_working,
                    presentation_mode,
                    last_sequence_id,
                    stream_incarnation,
                    context_window_size,
                    project_name,
                    transcript_generation,
                    transcript_coverage,
                    pending_anchor_sequence_id,
                    pending_events: pending_events
                        .into_iter()
                        .map(|event| Self::project(event, presentations, stop_audience))
                        .collect(),
                    pending_truncated,
                    opening,
                    sub_agent_activity,
                }
            }
            SseEvent::Message { message, opening } => {
                // The envelope `sequence_id` equals `message.sequence_id` —
                // this is what the client already expects (see
                // `ui/src/sseSchemas.ts` `SseMessageDataSchema`).
                let sequence_id = message.sequence_id;
                SseWireEvent::Message {
                    sequence_id,
                    message: Box::new(presentations.enrich(&message)),
                    opening,
                }
            }
            SseEvent::MessageUpdated {
                opening,
                sequence_id,
                message_id,
                transcript_generation,
                display_data,
                content,
                duration_ms,
            } => SseWireEvent::MessageUpdated {
                opening,
                sequence_id,
                message_id,
                transcript_generation,
                display_data,
                // `content` is `Option<MessageContent>` at the runtime layer
                // and serializes to the same JSON shape as a Message's
                // `content` field; pass through as `Value` here.
                content: content.map(|c| serde_json::to_value(&c).unwrap_or(Value::Null)),
                duration_ms,
            },
            SseEvent::StateChange {
                sequence_id,
                state,
                presentation_mode,
                runtime_stop,
                state_updated_at,
            } => {
                let error = state.error_kind().map(ErrorPresentation::from_kind);
                let occurrence =
                    owner_stop_occurrence(stop_audience, &state, runtime_stop.as_ref());
                let mut state = crate::runtime::public_conversation_state(&state);
                add_stop_occurrence(&mut state, occurrence.as_deref());
                SseWireEvent::StateChange {
                    sequence_id,
                    state,
                    presentation_mode,
                    state_updated_at,
                    error,
                }
            }
            SseEvent::LlmFirstByte {
                sequence_id,
                request_id,
            } => SseWireEvent::LlmFirstByte {
                sequence_id,
                request_id,
            },
            SseEvent::LlmAttempt {
                sequence_id,
                attempt,
                max_attempts,
                reason,
                backing_off_ms,
                resets_at,
            } => SseWireEvent::LlmAttempt {
                sequence_id,
                attempt,
                max_attempts,
                reason,
                backing_off_ms,
                resets_at,
            },
            SseEvent::Token {
                sequence_id,
                text,
                request_id,
            } => SseWireEvent::Token {
                sequence_id,
                text,
                request_id,
            },
            SseEvent::AgentDone { sequence_id } => SseWireEvent::AgentDone { sequence_id },
            SseEvent::ConversationBecameTerminal { sequence_id } => {
                SseWireEvent::ConversationBecameTerminal { sequence_id }
            }
            SseEvent::ConversationUpdate {
                sequence_id,
                update,
            } => SseWireEvent::ConversationUpdate {
                sequence_id,
                conversation: update,
            },
            SseEvent::Error { sequence_id, error } => {
                // Flat `message` (for the existing toast) + typed `error`
                // (task 24682) — wire shape unchanged.
                let message = error.flat_message();
                SseWireEvent::Error {
                    sequence_id,
                    message,
                    error,
                }
            }
            SseEvent::ConversationHardDeleted {
                sequence_id,
                conversation_id,
                deleted_conversation_ids,
            } => SseWireEvent::ConversationHardDeleted {
                sequence_id,
                conversation_id,
                deleted_conversation_ids,
            },
            SseEvent::BrowserSessionState {
                sequence_id,
                active,
            } => SseWireEvent::BrowserSessionState {
                sequence_id,
                active,
            },
            SseEvent::BashToolProgress {
                sequence_id,
                tool_use_id,
                progress,
            } => SseWireEvent::BashToolProgress {
                sequence_id,
                tool_use_id,
                progress,
            },
            SseEvent::SteerMessageQueued {
                sequence_id,
                message,
                queue_position,
            } => SseWireEvent::SteerMessageQueued {
                sequence_id,
                message: message.into(),
                queue_position,
            },
            SseEvent::SteerMessageCancelled {
                sequence_id,
                message_id,
            } => SseWireEvent::SteerMessageCancelled {
                sequence_id,
                message_id,
            },
            SseEvent::RateLimitSnapshot {
                sequence_id,
                snapshot,
            } => SseWireEvent::RateLimitSnapshot {
                sequence_id,
                snapshot,
            },
            SseEvent::WorkScopeUpdate {
                sequence_id,
                inventory,
            } => SseWireEvent::WorkScopeUpdate {
                sequence_id,
                inventory,
            },
            SseEvent::SubAgentActivity {
                sequence_id,
                activity,
            } => SseWireEvent::SubAgentActivity {
                sequence_id,
                activity,
            },
        }
    }
}

/// Wire-format chain Q&A events (Phoenix Chains v1, REQ-CHN-004).
///
/// Distinct from [`SseWireEvent`] because chain broadcasters carry their
/// own demux discriminator (`chain_qa_id`) rather than a per-conversation
/// monotonic `sequence_id`. Each variant maps 1:1 to a
/// [`ChainSseEvent`] case; the conversion lives in `From<ChainSseEvent>`
/// below. The SSE `event:` label is the variant's `snake_case` tag.
#[allow(dead_code, clippy::enum_variant_names)] // Phase 4 wires API handlers; ChainQa* prefix mirrors the wire tag domain.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub enum ChainSseWireEvent {
    /// Streaming token chunk for an in-flight Q&A. Subscribers filter on
    /// `chain_qa_id` to demultiplex concurrent questions on the same chain
    /// (REQ-CHN-006: a sibling tab's question must not render into mine).
    ChainQaToken {
        chain_qa_id: String,
        delta: String,
    },
    ChainQaAnswerReset {
        chain_qa_id: String,
    },
    /// Stream completed cleanly. `full_answer` matches what was just
    /// persisted to `chain_qa.answer`; subsequent reads via
    /// `list_chain_qa` would return the same string.
    ChainQaCompleted {
        chain_qa_id: String,
        full_answer: String,
    },
    /// Stream ended in error. `partial_answer` carries whatever tokens
    /// streamed before the failure (may be `None` when no token was emitted
    /// before the error).
    ChainQaFailed {
        chain_qa_id: String,
        error: String,
        partial_answer: Option<String>,
    },
}

impl ChainSseWireEvent {
    /// SSE `event:` label for this variant.
    #[allow(dead_code)] // Phase 4 wires API handlers that consume this on the wire.
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::ChainQaToken { .. } => "chain_qa_token",
            Self::ChainQaAnswerReset { .. } => "chain_qa_answer_reset",
            Self::ChainQaCompleted { .. } => "chain_qa_completed",
            Self::ChainQaFailed { .. } => "chain_qa_failed",
        }
    }
}

impl From<ChainSseEvent> for ChainSseWireEvent {
    fn from(event: ChainSseEvent) -> Self {
        match event {
            ChainSseEvent::Token { chain_qa_id, delta } => {
                Self::ChainQaToken { chain_qa_id, delta }
            }
            ChainSseEvent::AnswerReset { chain_qa_id } => Self::ChainQaAnswerReset { chain_qa_id },
            ChainSseEvent::Completed {
                chain_qa_id,
                full_answer,
            } => Self::ChainQaCompleted {
                chain_qa_id,
                full_answer,
            },
            ChainSseEvent::Failed {
                chain_qa_id,
                error,
                partial_answer,
            } => Self::ChainQaFailed {
                chain_qa_id,
                error,
                partial_answer,
            },
        }
    }
}

// Codegen note: types annotated with `#[ts(export)]` above are emitted to
// `ui/src/generated/` automatically whenever `cargo test` is run — no
// explicit test is needed (ts-rs v12 has built-in test-time export
// plumbing). `./dev.py check` runs `cargo test` followed by
// `git diff --exit-code ui/src/generated/` so a developer who edits a
// Rust type here without running tests will see the check fail.

/// An event on the product-conversation list stream
/// (`GET /api/product-conversations/events`): the whole list. The first is
/// sent at once; each later one when the list has changed.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../ui/src/generated/")]
pub struct ProductConversationsSnapshot {
    /// Count of list writes run before `list` was read; every one of them is
    /// reflected in `list`. Grows from one event to the next.
    pub sequence_id: i64,
    pub list: super::types::ProductConversationListResponse,
}

impl ProductConversationsSnapshot {
    /// SSE `event:` label.
    pub const EVENT_TYPE: &'static str = "product_conversations_snapshot";
}

#[cfg(test)]
mod chain_wire_tests {
    use super::*;

    #[test]
    fn chain_qa_answer_reset_serializes_with_expected_tag_and_fields() {
        let wire: ChainSseWireEvent = ChainSseEvent::AnswerReset {
            chain_qa_id: "qa-reset".into(),
        }
        .into();
        assert_eq!(
            serde_json::to_value(&wire).unwrap(),
            serde_json::json!({"type":"chain_qa_answer_reset","chain_qa_id":"qa-reset"})
        );
        assert_eq!(wire.event_type(), "chain_qa_answer_reset");
    }

    /// Wire round-trip parity for `ChainQaToken`: the typed wire variant
    /// serializes to the JSON shape the UI's valibot schema will validate
    /// against (`type: "chain_qa_token"`, `snake_case` fields).
    #[test]
    fn chain_qa_token_serializes_with_expected_tag_and_fields() {
        let wire: ChainSseWireEvent = ChainSseEvent::Token {
            chain_qa_id: "qa-1".to_string(),
            delta: "Hello".to_string(),
        }
        .into();
        let json = serde_json::to_value(&wire).unwrap();
        assert_eq!(json["type"], "chain_qa_token");
        assert_eq!(json["chain_qa_id"], "qa-1");
        assert_eq!(json["delta"], "Hello");
        assert_eq!(wire.event_type(), "chain_qa_token");
    }

    #[test]
    fn chain_qa_completed_carries_full_answer() {
        let wire: ChainSseWireEvent = ChainSseEvent::Completed {
            chain_qa_id: "qa-2".to_string(),
            full_answer: "the assembled answer".to_string(),
        }
        .into();
        let json = serde_json::to_value(&wire).unwrap();
        assert_eq!(json["type"], "chain_qa_completed");
        assert_eq!(json["chain_qa_id"], "qa-2");
        assert_eq!(json["full_answer"], "the assembled answer");
        assert_eq!(wire.event_type(), "chain_qa_completed");
    }

    #[test]
    fn chain_qa_failed_carries_error_and_partial() {
        let wire: ChainSseWireEvent = ChainSseEvent::Failed {
            chain_qa_id: "qa-3".to_string(),
            error: "boom".to_string(),
            partial_answer: Some("hel".to_string()),
        }
        .into();
        let json = serde_json::to_value(&wire).unwrap();
        assert_eq!(json["type"], "chain_qa_failed");
        assert_eq!(json["chain_qa_id"], "qa-3");
        assert_eq!(json["error"], "boom");
        assert_eq!(json["partial_answer"], "hel");
        assert_eq!(wire.event_type(), "chain_qa_failed");
    }

    #[test]
    fn chain_qa_failed_with_null_partial_serializes_as_null() {
        let wire: ChainSseWireEvent = ChainSseEvent::Failed {
            chain_qa_id: "qa-4".to_string(),
            error: "nope".to_string(),
            partial_answer: None,
        }
        .into();
        let json = serde_json::to_value(&wire).unwrap();
        assert!(json["partial_answer"].is_null());
    }
}

// Bash and tmux tool response wire types live in the base crate
// (`phoenix_core::domain::tool_wire`) so the `tools` layer can depend *down*
// onto them without depending on `api`. The `tools` layer and the ts-rs
// codegen both source them from phoenix-core directly, so `api::wire` does not
// re-export them.

#[cfg(test)]
impl From<&Message> for EnrichedMessage {
    fn from(message: &Message) -> Self {
        super::event_presentation::EventPresentations::redacted().enrich(message)
    }
}
#[cfg(test)]
impl From<SseEvent> for SseWireEvent {
    fn from(event: SseEvent) -> Self {
        Self::with_presentations(
            event,
            &super::event_presentation::EventPresentations::redacted(),
        )
    }
}

#[cfg(test)]
mod replay_payload_size_tests {
    use super::*;
    use crate::api::event_presentation::{event_messages, EventPresentations};

    #[test]
    fn base_event_size_matches_serialized_fixture() {
        let event = SseEvent::AgentDone { sequence_id: 17 };
        let fixture: SseWireEvent = event.clone().into();
        assert_eq!(
            SseWireEvent::replay_payload_size(&event).unwrap(),
            serde_json::to_vec(&fixture).unwrap().len(),
        );
    }

    #[tokio::test]
    async fn accounting_excludes_private_projection_without_changing_event() {
        let (db, mut messages) = super::super::event_presentation::tests::fixture(1).await;
        let event = SseEvent::Message {
            message: messages.remove(0),
            opening: None,
        };
        let redacted: SseWireEvent = event.clone().into();
        let redacted_json = serde_json::to_value(&redacted).unwrap();
        assert_eq!(redacted_json.get("opening"), Some(&Value::Null));
        assert_eq!(
            redacted_json["message"]["event_presentation"]["reason"],
            "redacted"
        );
        let size = SseWireEvent::replay_payload_size(&event).unwrap();
        assert_eq!(size, serde_json::to_vec(&redacted).unwrap().len());

        let presentations = EventPresentations::load(&db, event_messages(&event)).await;
        let projected = SseWireEvent::with_presentations(event.clone(), &presentations);
        let projected_json = serde_json::to_value(&projected).unwrap();
        assert_eq!(projected_json.get("opening"), Some(&Value::Null));
        assert_eq!(
            projected_json["message"]["event_presentation"]["status"],
            "available"
        );
        assert_ne!(size, serde_json::to_vec(&projected).unwrap().len());
        assert_eq!(size, SseWireEvent::replay_payload_size(&event).unwrap());
    }
}
