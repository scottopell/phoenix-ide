//! Versioned, optional topic projection of Ember's local transcript history.

mod model;
mod source;
mod storage;

pub use model::{Inference, INSTRUCTIONS};
use serde::{Deserialize, Serialize};
pub use storage::{Attempt, Prepared, Step};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    Paused,
    On,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Off,
    Paused,
    CatchingUp,
    CaughtUp,
    BudgetLimited,
    SourceUnavailable,
    RouteUnavailable,
    Retrying,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Feedback {
    Correct { text: String },
    Dismiss,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedbackRequest {
    pub topic_id: i64,
    pub revision: i64,
    pub feedback: Feedback,
}

#[derive(Debug, Serialize)]
pub struct State {
    pub mode: Mode,
    pub coverage: Coverage,
    pub attempts_today: i64,
    pub input_bytes_today: i64,
    pub input_tokens_today: Option<i64>,
    pub output_tokens_today: Option<i64>,
    pub unmatched_feedback: i64,
    pub unavailable_rows: i64,
    pub topics: Vec<Card>,
    pub next_cursor: Option<i64>,
    pub omitted_topics: i64,
}

#[derive(Debug, Serialize)]
pub struct Card {
    pub id: i64,
    pub revision: i64,
    pub title: String,
    pub where_left: String,
    pub why_now: String,
    pub posture: Posture,
    pub claims: Vec<CardClaim>,
    pub corrected: bool,
}

#[derive(Debug, Serialize)]
pub struct CardClaim {
    pub kind: ClaimKind,
    pub text: String,
    pub source: Anchor,
    pub corrected: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Anchor {
    pub transcript_id: String,
    pub message_id: String,
    pub part: usize,
    pub start: usize,
    pub end: usize,
    pub digest: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Posture {
    Active,
    Waiting,
    Revisit,
    Dormant,
    Settled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimKind {
    Request,
    Thinking,
    Decision,
    Restriction,
    Report,
    Lead,
    Verified,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    User,
    Assistant,
    Report,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFact {
    Waiting,
    Ended,
    GoalChanged,
}

#[derive(Clone, Debug, Serialize)]
pub struct SourceFragment {
    pub id: String,
    pub message_id: String,
    pub sequence: i64,
    pub part: usize,
    pub start: usize,
    pub digest: String,
    pub kind: SourceKind,
    pub fact: Option<SourceFact>,
    pub opening_context: Option<String>,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct Candidate {
    pub id: i64,
    pub title: String,
    pub posture: Posture,
    pub where_left: String,
}

#[derive(Debug, Serialize)]
pub struct Batch {
    pub fragments: Vec<SourceFragment>,
    pub candidates: Vec<Candidate>,
}

struct Change {
    topic_id: Option<i64>,
    group: Option<usize>,
    title: String,
    where_left: String,
    why_now: String,
    posture: Posture,
    kind: ClaimKind,
    source: Anchor,
    sequence: i64,
}
