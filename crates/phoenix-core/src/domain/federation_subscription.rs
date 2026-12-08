use serde::{Deserialize, Serialize};

use super::{
    close::TranscriptConversationId, instance_identity::InstanceId,
    product_conversation::ProductConversationId,
};

/// A sequence position, not an event identity. Zero precedes all future facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "i64", into = "i64")]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionCursor(#[schemars(range(min = 0))] i64);
impl SubscriptionCursor {
    pub const START: Self = Self(0);
    /// The committed sequence position represented by this cursor.
    #[must_use]
    pub fn get(self) -> i64 {
        self.0
    }
}
impl TryFrom<i64> for SubscriptionCursor {
    type Error = &'static str;
    fn try_from(value: i64) -> Result<Self, Self::Error> {
        if value < 0 {
            Err("negative subscription cursor")
        } else {
            Ok(Self(value))
        }
    }
}
impl From<SubscriptionCursor> for i64 {
    fn from(value: SubscriptionCursor) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum TerminalFactOutcome {
    Completed,
    Failed,
    Cancelled,
}
impl TerminalFactOutcome {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}
impl TryFrom<&str> for TerminalFactOutcome {
    type Error = &'static str;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err("not a terminal fact"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionReference {
    pub instance_id: InstanceId,
    pub product_conversation_id: ProductConversationId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionCurrentState {
    Nonterminal,
    Terminal { outcome: TerminalFactOutcome },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionSnapshot {
    pub transcript_id: TranscriptConversationId,
    pub state: SubscriptionCurrentState,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct FederatedTerminalFact {
    pub event_id: uuid::Uuid,
    pub sequence: SubscriptionCursor,
    pub occurrence: TerminalFactOccurrence,
    pub source_transcript_id: TranscriptConversationId,
    pub outcome: TerminalFactOutcome,
    pub occurred_at_us: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionGap {
    pub last_acknowledged: SubscriptionCursor,
    pub last_produced: SubscriptionCursor,
    pub reason: GapReason,
    pub failed_at_us: i64,
    pub terminal_evidence_expires_at_us: i64,
    pub snapshot: SubscriptionSnapshot,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionDelivery {
    Fact { fact: FederatedTerminalFact },
    Gap { gap: SubscriptionGap },
}
impl SubscriptionDelivery {
    /// The exclusive starting cursor and inclusive ending cursor of this delivery.
    ///
    /// # Errors
    /// Returns an error for zero-sequence facts or empty/reversed delivery ranges.
    pub fn bounds(&self) -> Result<(SubscriptionCursor, SubscriptionCursor), &'static str> {
        let (after, through) = match self {
            Self::Fact { fact } => (
                fact.sequence
                    .get()
                    .checked_sub(1)
                    .ok_or("zero fact sequence")?,
                fact.sequence.get(),
            ),
            Self::Gap { gap } => {
                if gap.last_produced < gap.last_acknowledged {
                    return Err("invalid gap cursor range");
                }
                return Ok((gap.last_acknowledged, gap.last_produced));
            }
        };
        Ok((after.try_into()?, through.try_into()?))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionAuthorization {
    Authorized { authorization_id: uuid::Uuid },
    EvidenceExpired,
    Rejected { reason: SubscriptionEnd },
    Refresh,
}

impl SubscriptionCurrentState {
    /// Classify terminal execution state without interpreting task or approval state.
    #[must_use]
    pub fn from_projection(
        state: &super::sm_state::ConvState,
        classified: Option<TerminalFactOutcome>,
    ) -> Self {
        use super::sm_state::ConvState;
        let outcome = match state {
            ConvState::Error { .. }
            | ConvState::CreationFailed { .. }
            | ConvState::RecoverableContinuationFailure { .. }
            | ConvState::Failed { .. }
            | ConvState::ContextExhausted { .. } => Some(TerminalFactOutcome::Failed),
            ConvState::CreationCancelled { .. } => Some(TerminalFactOutcome::Cancelled),
            ConvState::Completed { .. } => Some(TerminalFactOutcome::Completed),
            ConvState::Idle | ConvState::Terminal => classified,
            ConvState::LlmRequesting { .. }
            | ConvState::SeededLlmRequesting { .. }
            | ConvState::ServerOverloadRetrying { .. }
            | ConvState::Provisioning { .. }
            | ConvState::ToolExecuting { .. }
            | ConvState::CancellingTool { .. }
            | ConvState::AwaitingSubAgents { .. }
            | ConvState::CancellingSubAgents { .. }
            | ConvState::AwaitingRecovery { .. }
            | ConvState::AwaitingContinuation { .. }
            | ConvState::AwaitingTaskApproval { .. }
            | ConvState::AwaitingUserResponse { .. }
            | ConvState::HandedOff { .. } => None,
        };
        outcome.map_or(Self::Nonterminal, |outcome| Self::Terminal { outcome })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionEnd {
    Unsubscribed,
    Revoked,
    SourceClosed,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionReplay {
    Facts { events: Vec<FederatedTerminalFact> },
    Gap { gap: SubscriptionGap },
    Ended { reason: SubscriptionEnd },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionState {
    Active,
    FailedGap,
    Unsubscribed,
    Revoked,
    SourceClosed,
}
impl SubscriptionState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::FailedGap => "failed_gap",
            Self::Unsubscribed => "unsubscribed",
            Self::Revoked => "revoked",
            Self::SourceClosed => "source_closed",
        }
    }
}
impl TryFrom<&str> for SubscriptionState {
    type Error = &'static str;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "active" => Ok(Self::Active),
            "failed_gap" => Ok(Self::FailedGap),
            "unsubscribed" => Ok(Self::Unsubscribed),
            "revoked" => Ok(Self::Revoked),
            "source_closed" => Ok(Self::SourceClosed),
            _ => Err("invalid subscription state"),
        }
    }
}

pub const REPLAY_BATCH: usize = 16;
pub const MAX_UNACKNOWLEDGED_EVENTS: usize = 1024;
pub const MAX_UNACKNOWLEDGED_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_DISCONNECTED_AGE_US: i64 = 30 * 24 * 60 * 60 * 1_000_000;
pub const TERMINAL_EVIDENCE_LIFETIME_US: i64 = 30 * 24 * 60 * 60 * 1_000_000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TerminalFactOccurrenceKind {
    DirectTurn,
    Steering,
    SeededFork,
    InteractionResponse,
    Creation,
    ContinuationSummary,
}
impl TerminalFactOccurrenceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DirectTurn => "direct_turn",
            Self::Steering => "steering",
            Self::SeededFork => "seeded_fork",
            Self::InteractionResponse => "interaction_response",
            Self::Creation => "creation",
            Self::ContinuationSummary => "continuation_summary",
        }
    }
}
impl TryFrom<&str> for TerminalFactOccurrenceKind {
    type Error = &'static str;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "direct_turn" => Ok(Self::DirectTurn),
            "steering" => Ok(Self::Steering),
            "seeded_fork" => Ok(Self::SeededFork),
            "interaction_response" => Ok(Self::InteractionResponse),
            "creation" => Ok(Self::Creation),
            "continuation_summary" => Ok(Self::ContinuationSummary),
            _ => Err("invalid terminal fact occurrence kind"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
pub struct TerminalFactOccurrence {
    pub kind: TerminalFactOccurrenceKind,
    pub id: String,
    pub generation: u64,
}

impl TerminalFactOccurrence {
    /// Construct a terminal fact occurrence with its exact generation.
    ///
    /// # Errors
    /// Returns an error when the occurrence ID is empty.
    pub fn new(
        kind: TerminalFactOccurrenceKind,
        id: impl Into<String>,
        generation: u64,
    ) -> Result<Self, &'static str> {
        let id = id.into();
        if id.is_empty() {
            return Err("terminal fact occurrence id cannot be empty");
        }
        Ok(Self {
            kind,
            id,
            generation,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum GapReason {
    EventCount,
    PayloadBytes,
    DisconnectedAge,
}
impl GapReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EventCount => "event_count",
            Self::PayloadBytes => "payload_bytes",
            Self::DisconnectedAge => "disconnected_age",
        }
    }
}
impl TryFrom<&str> for GapReason {
    type Error = &'static str;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "event_count" => Ok(Self::EventCount),
            "payload_bytes" => Ok(Self::PayloadBytes),
            "disconnected_age" => Ok(Self::DisconnectedAge),
            _ => Err("invalid subscription gap reason"),
        }
    }
}

/// The event classes a subscription carries. Chosen by the consumer at create and never changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(schemars::JsonSchema)]
pub enum EventProfile {
    TerminalV1,
    TerminalAndWaitsV2,
}
impl EventProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TerminalV1 => "terminal_v1",
            Self::TerminalAndWaitsV2 => "terminal_and_waits_v2",
        }
    }

    /// Whether a subscription with this profile may carry the event body.
    #[must_use]
    pub const fn admits(self, body: &SubscriptionEventBody) -> bool {
        match (self, body) {
            (Self::TerminalAndWaitsV2, _)
            | (Self::TerminalV1, SubscriptionEventBody::Terminal { .. }) => true,
            (
                Self::TerminalV1,
                SubscriptionEventBody::TaskApprovalWait { .. }
                | SubscriptionEventBody::QuestionWait { .. },
            ) => false,
        }
    }
}
impl TryFrom<&str> for EventProfile {
    type Error = &'static str;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "terminal_v1" => Ok(Self::TerminalV1),
            "terminal_and_waits_v2" => Ok(Self::TerminalAndWaitsV2),
            _ => Err("invalid subscription event profile"),
        }
    }
}

fn strict_occurrence<'de, D>(deserializer: D) -> Result<TerminalFactOccurrence, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Strict {
        kind: TerminalFactOccurrenceKind,
        id: String,
        generation: u64,
    }
    let Strict {
        kind,
        id,
        generation,
    } = Strict::deserialize(deserializer)?;
    Ok(TerminalFactOccurrence {
        kind,
        id,
        generation,
    })
}

/// What happened at a sequence position. A wait carries no outcome and a terminal carries no wait.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionEventBody {
    Terminal {
        #[serde(deserialize_with = "strict_occurrence")]
        occurrence: TerminalFactOccurrence,
        outcome: TerminalFactOutcome,
    },
    TaskApprovalWait {
        occurrence_id: String,
    },
    QuestionWait {
        occurrence_id: String,
    },
}

/// The persisted columns of one event body: occurrence kind, id, generation and outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredEventBody<'a> {
    pub occurrence_kind: &'a str,
    pub occurrence_id: &'a str,
    pub generation: u64,
    pub outcome: &'a str,
}

pub const TASK_APPROVAL_WAIT_KIND: &str = "task_approval_wait";
pub const QUESTION_WAIT_KIND: &str = "question_request";
pub const TASK_APPROVAL_WAIT_OUTCOME: &str = "awaiting_task_approval";
pub const QUESTION_WAIT_OUTCOME: &str = "awaiting_user_response";

impl SubscriptionEventBody {
    /// The occurrence identity text, whatever the event class.
    #[must_use]
    pub fn occurrence_id(&self) -> &str {
        match self {
            Self::Terminal { occurrence, .. } => &occurrence.id,
            Self::TaskApprovalWait { occurrence_id } | Self::QuestionWait { occurrence_id } => {
                occurrence_id
            }
        }
    }

    #[must_use]
    pub fn stored(&self) -> StoredEventBody<'_> {
        match self {
            Self::Terminal {
                occurrence,
                outcome,
            } => StoredEventBody {
                occurrence_kind: occurrence.kind.as_str(),
                occurrence_id: &occurrence.id,
                generation: occurrence.generation,
                outcome: outcome.as_str(),
            },
            Self::TaskApprovalWait { occurrence_id } => StoredEventBody {
                occurrence_kind: TASK_APPROVAL_WAIT_KIND,
                occurrence_id,
                generation: 0,
                outcome: TASK_APPROVAL_WAIT_OUTCOME,
            },
            Self::QuestionWait { occurrence_id } => StoredEventBody {
                occurrence_kind: QUESTION_WAIT_KIND,
                occurrence_id,
                generation: 0,
                outcome: QUESTION_WAIT_OUTCOME,
            },
        }
    }

    /// Decode persisted columns, rejecting any kind/outcome/generation pairing no body represents.
    ///
    /// # Errors
    /// Returns an error for unknown kinds or outcomes, mismatched pairs, or an empty occurrence id.
    pub fn from_stored(stored: StoredEventBody<'_>) -> Result<Self, &'static str> {
        if stored.occurrence_id.is_empty() {
            return Err("event occurrence id cannot be empty");
        }
        match (stored.occurrence_kind, stored.outcome, stored.generation) {
            (TASK_APPROVAL_WAIT_KIND, TASK_APPROVAL_WAIT_OUTCOME, 0) => {
                Ok(Self::TaskApprovalWait {
                    occurrence_id: stored.occurrence_id.to_owned(),
                })
            }
            (QUESTION_WAIT_KIND, QUESTION_WAIT_OUTCOME, 0) => Ok(Self::QuestionWait {
                occurrence_id: stored.occurrence_id.to_owned(),
            }),
            (kind, outcome, generation) => Ok(Self::Terminal {
                occurrence: TerminalFactOccurrence::new(
                    TerminalFactOccurrenceKind::try_from(kind)?,
                    stored.occurrence_id,
                    generation,
                )?,
                outcome: TerminalFactOutcome::try_from(outcome)?,
            }),
        }
    }
}

/// One sequenced subscription event under the `terminal_and_waits_v2` profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct SubscriptionEvent {
    pub event_id: uuid::Uuid,
    pub sequence: SubscriptionCursor,
    pub source_transcript_id: TranscriptConversationId,
    pub occurred_at_us: i64,
    pub body: SubscriptionEventBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionEventDelivery {
    Fact { fact: SubscriptionEvent },
    Gap { gap: SubscriptionGap },
}
impl SubscriptionEventDelivery {
    /// The exclusive starting cursor and inclusive ending cursor of this delivery.
    ///
    /// # Errors
    /// Returns an error for zero-sequence facts or empty/reversed delivery ranges.
    pub fn bounds(&self) -> Result<(SubscriptionCursor, SubscriptionCursor), &'static str> {
        match self {
            Self::Fact { fact } => {
                let through = fact.sequence.get();
                let after = through.checked_sub(1).ok_or("zero fact sequence")?;
                Ok((after.try_into()?, fact.sequence))
            }
            Self::Gap { gap } => {
                if gap.last_produced < gap.last_acknowledged {
                    return Err("invalid gap cursor range");
                }
                Ok((gap.last_acknowledged, gap.last_produced))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum SubscriptionEventReplay {
    Facts { events: Vec<SubscriptionEvent> },
    Gap { gap: SubscriptionGap },
    Ended { reason: SubscriptionEnd },
}

const WAIT_HAS_NO_V1_SHAPE: &str = "wait event has no terminal-fact v1 representation";

impl From<FederatedTerminalFact> for SubscriptionEvent {
    fn from(fact: FederatedTerminalFact) -> Self {
        Self {
            event_id: fact.event_id,
            sequence: fact.sequence,
            source_transcript_id: fact.source_transcript_id,
            occurred_at_us: fact.occurred_at_us,
            body: SubscriptionEventBody::Terminal {
                occurrence: fact.occurrence,
                outcome: fact.outcome,
            },
        }
    }
}
impl TryFrom<SubscriptionEvent> for FederatedTerminalFact {
    type Error = &'static str;
    fn try_from(event: SubscriptionEvent) -> Result<Self, Self::Error> {
        let SubscriptionEventBody::Terminal {
            occurrence,
            outcome,
        } = event.body
        else {
            return Err(WAIT_HAS_NO_V1_SHAPE);
        };
        Ok(Self {
            event_id: event.event_id,
            sequence: event.sequence,
            occurrence,
            source_transcript_id: event.source_transcript_id,
            outcome,
            occurred_at_us: event.occurred_at_us,
        })
    }
}
impl From<SubscriptionDelivery> for SubscriptionEventDelivery {
    fn from(delivery: SubscriptionDelivery) -> Self {
        match delivery {
            SubscriptionDelivery::Fact { fact } => Self::Fact { fact: fact.into() },
            SubscriptionDelivery::Gap { gap } => Self::Gap { gap },
        }
    }
}
impl TryFrom<SubscriptionEventDelivery> for SubscriptionDelivery {
    type Error = &'static str;
    fn try_from(delivery: SubscriptionEventDelivery) -> Result<Self, Self::Error> {
        Ok(match delivery {
            SubscriptionEventDelivery::Fact { fact } => Self::Fact {
                fact: fact.try_into()?,
            },
            SubscriptionEventDelivery::Gap { gap } => Self::Gap { gap },
        })
    }
}
impl From<SubscriptionReplay> for SubscriptionEventReplay {
    fn from(replay: SubscriptionReplay) -> Self {
        match replay {
            SubscriptionReplay::Facts { events } => Self::Facts {
                events: events.into_iter().map(Into::into).collect(),
            },
            SubscriptionReplay::Gap { gap } => Self::Gap { gap },
            SubscriptionReplay::Ended { reason } => Self::Ended { reason },
        }
    }
}
impl TryFrom<SubscriptionEventReplay> for SubscriptionReplay {
    type Error = &'static str;
    fn try_from(replay: SubscriptionEventReplay) -> Result<Self, Self::Error> {
        Ok(match replay {
            SubscriptionEventReplay::Facts { events } => Self::Facts {
                events: events
                    .into_iter()
                    .map(TryInto::try_into)
                    .collect::<Result<_, _>>()?,
            },
            SubscriptionEventReplay::Gap { gap } => Self::Gap { gap },
            SubscriptionEventReplay::Ended { reason } => Self::Ended { reason },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_terminal_wire_and_cursor_domains() {
        assert!(serde_json::from_str::<SubscriptionCursor>("-1").is_err());
        for invalid in [
            "awaiting_user_response",
            "cleanup_failed",
            "token",
            "awaiting_task_approval",
        ] {
            assert!(
                serde_json::from_value::<TerminalFactOutcome>(serde_json::json!(invalid)).is_err()
            );
        }
        assert!(serde_json::from_value::<SubscriptionReplay>(
            serde_json::json!({"kind":"facts","events":[],"token":"no"})
        )
        .is_err());
    }

    const V1_FACT: &str = r#"{"event_id":"6f1c2a52-8c1e-4d8f-9a39-2f4e6b1d7c01","sequence":3,"occurrence":{"kind":"direct_turn","id":"turn-1","generation":2},"source_transcript_id":"transcript-a","outcome":"failed","occurred_at_us":1700000000000000}"#;
    const V1_GAP: &str = r#"{"last_acknowledged":1,"last_produced":4,"reason":"payload_bytes","failed_at_us":10,"terminal_evidence_expires_at_us":2592000000010,"snapshot":{"transcript_id":"transcript-b","state":{"kind":"terminal","outcome":"cancelled"}}}"#;

    /// Decoding then re-encoding a golden v1 literal reproduces it byte for byte.
    fn assert_golden<T: serde::de::DeserializeOwned + Serialize>(literal: &str) {
        let value: T = serde_json::from_str(literal).unwrap();
        assert_eq!(serde_json::to_string(&value).unwrap(), literal);
    }

    #[test]
    fn terminal_fact_v1_wire_shapes_are_frozen() {
        assert_golden::<FederatedTerminalFact>(V1_FACT);
        assert_golden::<SubscriptionGap>(V1_GAP);
        assert_golden::<SubscriptionSnapshot>(
            r#"{"transcript_id":"transcript-c","state":{"kind":"nonterminal"}}"#,
        );
        assert_golden::<SubscriptionReplay>(&format!(r#"{{"kind":"facts","events":[{V1_FACT}]}}"#));
        assert_golden::<SubscriptionReplay>(&format!(r#"{{"kind":"gap","gap":{V1_GAP}}}"#));
        for reason in ["unsubscribed", "revoked", "source_closed"] {
            assert_golden::<SubscriptionReplay>(&format!(
                r#"{{"kind":"ended","reason":"{reason}"}}"#
            ));
        }
        assert_golden::<SubscriptionDelivery>(&format!(r#"{{"kind":"fact","fact":{V1_FACT}}}"#));
        assert_golden::<SubscriptionDelivery>(&format!(r#"{{"kind":"gap","gap":{V1_GAP}}}"#));
        for authorization in [
            r#"{"kind":"authorized","authorization_id":"0d8f7a4e-1b2c-4d3e-8f9a-0b1c2d3e4f50"}"#,
            r#"{"kind":"evidence_expired"}"#,
            r#"{"kind":"rejected","reason":"revoked"}"#,
            r#"{"kind":"refresh"}"#,
        ] {
            assert_golden::<SubscriptionAuthorization>(authorization);
        }
        for outcome in ["awaiting_task_approval", "awaiting_user_response"] {
            assert!(serde_json::from_str::<FederatedTerminalFact>(
                &V1_FACT.replace("\"failed\"", &format!("\"{outcome}\""))
            )
            .is_err());
        }
        for kind in ["task_approval_wait", "question_request"] {
            assert!(serde_json::from_str::<FederatedTerminalFact>(
                &V1_FACT.replace("direct_turn", kind)
            )
            .is_err());
        }
    }

    fn wait_event(body: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "event_id": "6f1c2a52-8c1e-4d8f-9a39-2f4e6b1d7c01",
            "sequence": 1,
            "source_transcript_id": "transcript-a",
            "occurred_at_us": 5,
            "body": body,
        })
    }

    #[test]
    fn v2_event_wire_is_closed_and_typed_by_event_class() {
        let task =
            wait_event(&serde_json::json!({"kind":"task_approval_wait","occurrence_id":"w-1"}));
        let parsed: SubscriptionEvent = serde_json::from_value(task.clone()).unwrap();
        assert_eq!(
            parsed.body,
            SubscriptionEventBody::TaskApprovalWait {
                occurrence_id: "w-1".into()
            }
        );
        assert_eq!(serde_json::to_value(&parsed).unwrap(), task);
        let question: SubscriptionEvent = serde_json::from_value(wait_event(
            &serde_json::json!({"kind":"question_wait","occurrence_id":"q-1"}),
        ))
        .unwrap();
        assert!(!EventProfile::TerminalV1.admits(&question.body));
        assert!(EventProfile::TerminalAndWaitsV2.admits(&question.body));
        assert!(FederatedTerminalFact::try_from(question).is_err());

        let terminal = wait_event(&serde_json::json!({
            "kind":"terminal",
            "occurrence":{"kind":"steering","id":"m","generation":0},
            "outcome":"completed",
        }));
        let terminal: SubscriptionEvent = serde_json::from_value(terminal).unwrap();
        assert!(EventProfile::TerminalV1.admits(&terminal.body));
        let v1 = FederatedTerminalFact::try_from(terminal.clone()).unwrap();
        assert_eq!(SubscriptionEvent::from(v1), terminal);

        for invalid in [
            serde_json::json!({"kind":"task_approval_wait","occurrence_id":"w","outcome":"completed"}),
            serde_json::json!({"kind":"question_wait","occurrence_id":"q","text":"peer text"}),
            serde_json::json!({"kind":"terminal","occurrence":{"kind":"task_approval_wait","id":"w","generation":0},"outcome":"completed"}),
            serde_json::json!({"kind":"terminal","occurrence":{"kind":"steering","id":"m","generation":0},"outcome":"awaiting_user_response"}),
            serde_json::json!({"kind":"terminal","occurrence":{"kind":"steering","id":"m","generation":0,"extra":1},"outcome":"completed"}),
            serde_json::json!({"kind":"plan_wait","occurrence_id":"p"}),
        ] {
            assert!(
                serde_json::from_value::<SubscriptionEvent>(wait_event(&invalid)).is_err(),
                "{invalid}"
            );
        }
        let mut extra =
            wait_event(&serde_json::json!({"kind":"question_wait","occurrence_id":"q"}));
        extra["reason"] = serde_json::json!("peer text");
        assert!(serde_json::from_value::<SubscriptionEvent>(extra).is_err());
        assert!(serde_json::from_value::<SubscriptionEventReplay>(
            serde_json::json!({"kind":"facts","events":[],"token":"no"})
        )
        .is_err());
        assert!(serde_json::from_value::<SubscriptionEventDelivery>(
            serde_json::json!({"kind":"wait","fact":{}})
        )
        .is_err());
    }

    #[test]
    fn stored_event_columns_pair_kind_outcome_and_generation() {
        for body in [
            SubscriptionEventBody::TaskApprovalWait {
                occurrence_id: "w".into(),
            },
            SubscriptionEventBody::QuestionWait {
                occurrence_id: "q".into(),
            },
            SubscriptionEventBody::Terminal {
                occurrence: TerminalFactOccurrence::new(
                    TerminalFactOccurrenceKind::Creation,
                    "job",
                    3,
                )
                .unwrap(),
                outcome: TerminalFactOutcome::Cancelled,
            },
        ] {
            assert_eq!(
                SubscriptionEventBody::from_stored(body.stored()).unwrap(),
                body
            );
        }
        for (kind, outcome, generation) in [
            (TASK_APPROVAL_WAIT_KIND, QUESTION_WAIT_OUTCOME, 0),
            (QUESTION_WAIT_KIND, "completed", 0),
            (TASK_APPROVAL_WAIT_KIND, TASK_APPROVAL_WAIT_OUTCOME, 1),
            ("direct_turn", TASK_APPROVAL_WAIT_OUTCOME, 0),
        ] {
            assert!(SubscriptionEventBody::from_stored(StoredEventBody {
                occurrence_kind: kind,
                occurrence_id: "x",
                generation,
                outcome,
            })
            .is_err());
        }
    }
}
