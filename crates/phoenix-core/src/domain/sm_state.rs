//! Conversation state types

use crate::domain::bash_types::{BashInvocation, BashToolInput};
use crate::domain::conversation_goal::ToolRoundResult;
use crate::domain::db_schema::{ConversationCreationPhase, ErrorKind, UsageData};
use crate::domain::llm_types::ContentBlock;
use crate::domain::patch_types::PatchInput;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

// ============================================================================
// Tool Input Types - Strongly typed inputs for each tool
// ============================================================================

/// Input for the think tool
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkInput {
    pub thoughts: String,
}

/// Input for the `keyword_search` tool
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeywordSearchInput {
    pub query: String,
    pub search_terms: Vec<String>,
}

/// Input for file-based static SVG publication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentSvgInput {
    pub path: String,
    pub title: String,
    pub description: String,
}

/// Global Coordinator SVG publication input with explicit source authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoordinatorPresentSvgInput {
    pub work_scope_id: String,
    pub path: String,
    pub title: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadImageInput {
    pub path: String,
}

/// Task specification for `spawn_agents` tool
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubAgentTask {
    pub task: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub mode: Option<SubAgentMode>,
    #[serde(default)]
    pub execution: Option<ExecutionSelection>,
    #[serde(default)]
    pub max_turns: Option<u32>,
    /// Configured worker whose instructions apply to this task.
    #[serde(default)]
    pub agent_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExecutionSelection {
    Tier {
        name: String,
    },
    Model {
        model: String,
        connection: String,
        reasoning_effort: Option<crate::domain::llm_types::ModelEffort>,
    },
}

/// Input for the `spawn_agents` tool (parent only)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnAgentsInput {
    pub tasks: Vec<SubAgentTask>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinueSubagentInput {
    pub child_id: String,
    pub after_run_id: String,
    pub additional_turns: u32,
    pub instruction: Option<String>,
}

/// Input for the `submit_result` tool (sub-agent only)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitResultInput {
    pub result: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitPartialInput {
    #[serde(deserialize_with = "deserialize_partial_report")]
    report: String,
}

impl SubmitPartialInput {
    #[must_use]
    pub fn report(&self) -> &str {
        &self.report
    }
}

fn deserialize_partial_report<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let report = String::deserialize(deserializer)?;
    if report.trim().is_empty() {
        return Err(serde::de::Error::custom(
            "progress report must not be blank",
        ));
    }
    Ok(report)
}

/// Input for the `submit_error` tool (sub-agent only)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmitErrorInput {
    pub error: String,
}

/// Input for the `propose_task` tool (task approval workflow).
///
/// The agent passes a path (relative to the repo root) to an existing task
/// file under the project's tasks directory (typically `tasks/`, discovered
/// per project via `_TEMPLATE.md` — see
/// `taskmd_core::discover::discover_or_default`). Title, priority, status,
/// and plan body are all read from disk by the state-machine interception
/// layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposeTaskInput {
    pub task_file: String,
}

/// Phoenix-owned identity for one pending structured-question incarnation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct QuestionRequestId(String);

impl QuestionRequestId {
    #[must_use]
    pub fn new() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for QuestionRequestId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for QuestionRequestId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct QuestionRequestAuthority(Option<QuestionRequestId>);

impl QuestionRequestAuthority {
    #[must_use]
    pub fn new() -> Self {
        Self(Some(QuestionRequestId::new()))
    }

    #[must_use]
    pub fn request_id(&self) -> Option<&QuestionRequestId> {
        self.0.as_ref()
    }

    #[must_use]
    pub fn matches_submitted(&self, submitted: Option<&QuestionRequestId>) -> bool {
        self.request_id() == submitted
    }

    #[must_use]
    pub fn is_legacy(&self) -> bool {
        self.0.is_none()
    }
}

impl Default for QuestionRequestAuthority {
    fn default() -> Self {
        Self::new()
    }
}

impl<'de> Deserialize<'de> for QuestionRequestAuthority {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Option::<QuestionRequestId>::deserialize(deserializer).map(Self)
    }
}

fn legacy_question_request_authority() -> QuestionRequestAuthority {
    QuestionRequestAuthority(None)
}

/// A single question presented to the user (REQ-AUQ-001)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserQuestion {
    pub question: String,
    pub header: String,
    pub options: Vec<QuestionOption>,
    #[serde(default, rename = "multiSelect")]
    pub multi_select: bool,
}

/// An option within a user question
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Annotations attached to an answer
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnnotation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Exact preset option labels clicked by the responder (`Some([])` when
    /// only custom "Other" text was submitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_options: Option<Vec<String>>,
    /// Responder-written custom "Other" text when submitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_answer: Option<String>,
}

/// Who answered a structured question, so rendered answers attribute preset
/// selections, written custom answers, and notes to the right responder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionResponder {
    User,
    Coordinator,
}

const PRESET_PROVENANCE_NOTE_USER: &str = "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only user-written answers and notes are the user's own words.";
const PRESET_PROVENANCE_NOTE_COORDINATOR: &str = "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only Coordinator-written answers and notes are the Coordinator's own words.";

/// Split a multi-select answer string into matched preset option labels and any
/// remaining custom text. Matches the UI/iOS encoding: chosen option labels
/// joined by `", "`, optionally followed by `", <custom text>"`. At each step,
/// takes the longest unused option label that fits whole so labels containing
/// commas stay intact.
fn split_multi_select_answer<'a>(
    options: &'a [QuestionOption],
    answer: &'a str,
) -> (Vec<&'a str>, Option<&'a str>) {
    let mut rest = answer;
    let mut selected_presets: Vec<&'a str> = Vec::new();
    while !rest.is_empty() {
        let next = options
            .iter()
            .map(|option| option.label.as_str())
            .filter(|label| {
                !selected_presets.contains(label)
                    && (rest == *label
                        || rest
                            .strip_prefix(label)
                            .is_some_and(|tail| tail.starts_with(", ")))
            })
            .max_by_key(|label| label.len());
        let Some(label) = next else {
            break;
        };
        selected_presets.push(label);
        rest = rest
            .strip_prefix(label)
            .and_then(|tail| tail.strip_prefix(", "))
            .unwrap_or("");
    }
    let custom = (!rest.is_empty()).then_some(rest);
    (selected_presets, custom)
}

/// Resolve explicit `selected_options` / `custom_answer` provenance supplied by
/// the UI/iOS client without inferring presets from the formatted answer string.
///
/// Validates that the explicit provenance is internally consistent with
/// `question.options`, `question.multi_select`, and the persisted `answer`
/// string; any partial, unknown, duplicate, or mismatched annotation falls back
/// to rendering `answer` verbatim as a responder-written answer so no user text
/// is ever dropped or replaced.
fn resolve_explicit_answer_provenance<'a>(
    question: &'a UserQuestion,
    answer: &'a str,
    annotation: &'a QuestionAnnotation,
) -> (Vec<&'a str>, Option<&'a str>, Option<&'a str>) {
    let fallback = || (Vec::new(), Some(answer), None);

    let mut presets: Vec<&str> = Vec::new();
    if let Some(selected) = annotation.selected_options.as_deref() {
        for label in selected {
            let Some(opt) = question.options.iter().find(|o| o.label == *label) else {
                return fallback();
            };
            if presets.contains(&opt.label.as_str()) {
                return fallback();
            }
            presets.push(opt.label.as_str());
        }
    }

    let explicit_custom = annotation
        .custom_answer
        .as_deref()
        .filter(|text| !text.is_empty());

    if !question.multi_select {
        if presets.len() == 1 && explicit_custom.is_none() && presets[0] == answer {
            let preview = question
                .options
                .iter()
                .find(|option| option.label == presets[0])
                .and_then(|option| option.preview.as_deref());
            return (presets, None, preview);
        }
        if presets.is_empty() && explicit_custom.is_none_or(|custom| custom == answer) {
            return (Vec::new(), Some(answer), None);
        }
        return fallback();
    }

    if presets.is_empty() {
        if explicit_custom.is_none_or(|custom| custom == answer) {
            return (Vec::new(), Some(answer), None);
        }
        return fallback();
    }

    let mut reconstructed = presets.join(", ");
    if let Some(custom) = explicit_custom {
        reconstructed.push_str(", ");
        reconstructed.push_str(custom);
    }
    if reconstructed == answer {
        (presets, explicit_custom, None)
    } else {
        fallback()
    }
}

/// Render answers to structured questions as the agent reads them, in question
/// order, separating agent-authored question/preset/preview text from
/// responder-written custom answers and notes. Questions without an answer are
/// left out.
#[must_use]
pub fn render_question_answers<S: std::hash::BuildHasher>(
    questions: &[UserQuestion],
    answers: &std::collections::HashMap<String, String, S>,
    annotations: Option<&std::collections::HashMap<String, QuestionAnnotation, S>>,
    responder: QuestionResponder,
) -> String {
    let (single_preset_prefix, multi_preset_prefix, custom_prefix, note_prefix, provenance_note) =
        match responder {
            QuestionResponder::User => (
                "User selected preset: ",
                "User selected presets: ",
                "User-written answer: ",
                "User-written note: ",
                PRESET_PROVENANCE_NOTE_USER,
            ),
            QuestionResponder::Coordinator => (
                "Coordinator selected preset: ",
                "Coordinator selected presets: ",
                "Coordinator-written answer: ",
                "Coordinator-written note: ",
                PRESET_PROVENANCE_NOTE_COORDINATOR,
            ),
        };

    let mut any_preset_selected = false;
    let mut rendered_blocks: Vec<String> = questions
        .iter()
        .filter_map(|question| {
            let answer = answers.get(&question.question)?;
            let header = question.header.trim();
            let question_line = if header.is_empty() {
                format!("Agent question: \"{}\"", question.question)
            } else {
                format!("Agent question ({header}): \"{}\"", question.question)
            };

            let mut lines = vec![question_line];

            let annotation =
                annotations.and_then(|annotations| annotations.get(question.question.as_str()));
            let (selected_presets, custom_answer, selected_preview) = match annotation
                .filter(|a| a.selected_options.is_some() || a.custom_answer.is_some())
            {
                Some(explicit) => resolve_explicit_answer_provenance(question, answer, explicit),
                None => {
                    if let Some(option) = question
                        .options
                        .iter()
                        .find(|option| option.label == *answer)
                    {
                        let preview = (!question.multi_select)
                            .then_some(option.preview.as_deref())
                            .flatten();
                        (vec![option.label.as_str()], None, preview)
                    } else if question.multi_select {
                        let (presets, custom) =
                            split_multi_select_answer(&question.options, answer);
                        if !presets.is_empty() && custom.is_none() {
                            (presets, None, None)
                        } else {
                            (Vec::new(), Some(answer.as_str()), None)
                        }
                    } else {
                        (Vec::new(), Some(answer.as_str()), None)
                    }
                }
            };

            if !selected_presets.is_empty() {
                any_preset_selected = true;
                let quoted = selected_presets
                    .iter()
                    .map(|label| format!("\"{label}\""))
                    .collect::<Vec<_>>()
                    .join(", ");
                let prefix = if selected_presets.len() == 1 {
                    single_preset_prefix
                } else {
                    multi_preset_prefix
                };
                lines.push(format!("{prefix}{quoted}"));
            }

            if let Some(custom) = custom_answer {
                lines.push(format!("{custom_prefix}\"{custom}\""));
            }

            if let Some(preview) = selected_preview {
                lines.push(format!("Agent-authored option preview:\n{preview}"));
            }

            if let Some(notes) = annotation.and_then(|annotation| annotation.notes.as_ref()) {
                lines.push(format!("{note_prefix}{notes}"));
            }

            Some(lines.join("\n"))
        })
        .collect();

    if any_preset_selected {
        rendered_blocks.push(provenance_note.to_string());
    }

    rendered_blocks.join("\n\n")
}

/// True when every question has exactly one non-blank answer keyed by its
/// full text, and every note belongs to an answered question. Answers given on
/// someone else's behalf (the Coordinator's tool, Ember's question card) must
/// meet this before they are accepted.
pub fn answers_cover_questions<V, S: std::hash::BuildHasher>(
    questions: &[UserQuestion],
    answers: &std::collections::HashMap<String, String, S>,
    notes: Option<&std::collections::HashMap<String, V, S>>,
) -> bool {
    answers.len() == questions.len()
        && questions.iter().all(|question| {
            answers
                .get(&question.question)
                .is_some_and(|answer| !answer.trim().is_empty())
        })
        && notes.is_none_or(|notes| notes.keys().all(|key| answers.contains_key(key)))
}

/// Input for the `ask_user_question` tool (REQ-AUQ-001)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskUserQuestionInput {
    pub questions: Vec<UserQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<QuestionMetadata>,
}

impl AskUserQuestionInput {
    /// Validates and canonicalizes structured questions before they become pending.
    ///
    /// # Errors
    ///
    /// Returns an agent-actionable error when the input violates REQ-AUQ-001 or
    /// REQ-AUQ-005.
    pub fn validate_and_normalize(&mut self) -> Result<(), String> {
        if self.questions.is_empty() || self.questions.len() > 4 {
            return Err(format!(
                "ask_user_question requires 1-4 questions; got {}",
                self.questions.len()
            ));
        }

        let mut question_texts = std::collections::HashSet::new();
        for (question_index, question) in self.questions.iter_mut().enumerate() {
            let question_number = question_index + 1;
            let question_text = question.question.trim();
            if question_text.is_empty() {
                return Err(format!(
                    "ask_user_question question {question_number} has empty question text"
                ));
            }
            if question.header.trim().is_empty() {
                return Err(format!(
                    "ask_user_question question {question_number} has empty header"
                ));
            }
            if question.header.chars().count() > 12 {
                return Err(format!(
                    "ask_user_question question {question_number} header exceeds 12 characters"
                ));
            }
            if !question_texts.insert(question_text.to_string()) {
                return Err(format!(
                    "ask_user_question question {question_number} duplicates question text `{question_text}`"
                ));
            }
            if !(2..=4).contains(&question.options.len()) {
                return Err(format!(
                    "ask_user_question question {question_number} requires 2-4 options; got {}",
                    question.options.len()
                ));
            }

            let mut option_labels = std::collections::HashSet::new();
            for option in &mut question.options {
                let label = option.label.trim();
                if label.is_empty() {
                    return Err(format!(
                        "ask_user_question question {question_number} has an empty option label"
                    ));
                }
                if label.split_whitespace().count() > 5 {
                    return Err(format!(
                        "ask_user_question question {question_number} option label `{label}` exceeds 5 words"
                    ));
                }
                if matches!(label.to_ascii_lowercase().as_str(), "other" | "__other__") {
                    return Err(format!(
                        "ask_user_question question {question_number} uses reserved option label `{label}`"
                    ));
                }
                if !option_labels.insert(label.to_string()) {
                    return Err(format!(
                        "ask_user_question question {question_number} duplicates option label `{label}`"
                    ));
                }
                if option
                    .description
                    .as_deref()
                    .is_some_and(|description| description.trim().is_empty())
                {
                    option.description = None;
                }
            }
        }
        Ok(())
    }
}

/// Optional metadata for an `ask_user_question` invocation
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Strongly typed tool input enum
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "_tool", rename_all = "snake_case")]
pub enum ToolInput {
    Bash(BashInvocation),
    Think(ThinkInput),
    Patch(PatchInput),
    KeywordSearch(KeywordSearchInput),
    ReadImage(ReadImageInput),
    PresentSvg(PresentSvgInput),
    CoordinatorPresentSvg(CoordinatorPresentSvgInput),
    SpawnAgents(SpawnAgentsInput),
    ContinueSubagent(ContinueSubagentInput),
    SubmitResult(SubmitResultInput),
    SubmitPartial(SubmitPartialInput),
    SubmitError(SubmitErrorInput),
    ProposeTask(ProposeTaskInput),
    AskUserQuestion(AskUserQuestionInput),
    /// The tool name did not match any registered tool. Carries the original
    /// name and payload so the executor can still dispatch by name (e.g. MCP
    /// tools registered at runtime that the state machine does not know about).
    Unknown {
        name: String,
        input: Value,
    },
    /// The tool name matched a registered tool, but the payload failed to
    /// deserialize into the typed input. Structurally distinct from `Unknown`
    /// so callers can tell "the LLM called a tool we don't have" from "the
    /// LLM called a tool we do have but with a bad payload." Captures the
    /// serde error so it can be surfaced to the LLM or logged.
    Malformed {
        name: String,
        input: Value,
        error: String,
    },
}

fn malformed_known_input(name: &str, payload: Value, error: String) -> ToolInput {
    tracing::warn!(
        tool = name,
        error = %error,
        "known tool input failed to deserialize; emitting Malformed"
    );
    ToolInput::Malformed {
        name: name.to_string(),
        input: payload,
        error,
    }
}

fn parse_tool_input_or_malformed<T>(name: &str, payload: Value) -> ToolInput
where
    T: serde::de::DeserializeOwned,
    ToolInput: From<T>,
{
    match serde_json::from_value::<T>(payload.clone()) {
        Ok(value) => ToolInput::from(value),
        Err(err) => malformed_known_input(name, payload, err.to_string()),
    }
}

impl<'de> Deserialize<'de> for ToolInput {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let Value::Object(mut obj) = Value::deserialize(deserializer)? else {
            return Err(serde::de::Error::custom("tool input must be an object"));
        };
        let tool_name = obj
            .remove("_tool")
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = Value::Object(obj);

        if tool_name == "unknown" {
            if let (Some(name), Some(input)) = (
                payload.get("name").and_then(Value::as_str),
                payload.get("input").cloned(),
            ) {
                return Ok(ToolInput::Unknown {
                    name: name.to_string(),
                    input,
                });
            }
        }

        if tool_name == "malformed" {
            if let (Some(name), Some(input), Some(error)) = (
                payload.get("name").and_then(Value::as_str),
                payload.get("input").cloned(),
                payload.get("error").and_then(Value::as_str),
            ) {
                return Ok(ToolInput::Malformed {
                    name: name.to_string(),
                    input,
                    error: error.to_string(),
                });
            }
            // A `_tool: malformed` tag with a missing field is persisted-state
            // corruption — fail loudly rather than masking it as a tool
            // literally named "malformed" (which would reach executor dispatch).
            return Err(serde::de::Error::custom(
                "tool input tagged `_tool: malformed` is missing a required \
                 name/input/error field",
            ));
        }

        Ok(match tool_name.as_str() {
            "bash" => {
                if let Ok(invocation) = serde_json::from_value::<BashInvocation>(payload.clone()) {
                    ToolInput::Bash(invocation)
                } else if let Ok(input) = serde_json::from_value::<BashToolInput>(payload.clone()) {
                    BashInvocation::from_context(input).map_or_else(
                        |error| malformed_known_input("bash", payload, error),
                        ToolInput::Bash,
                    )
                } else if let Some(command) = payload.get("command").and_then(Value::as_str) {
                    BashInvocation::from_context(BashToolInput::run(command)).map_or_else(
                        |error| malformed_known_input("bash", payload, error),
                        ToolInput::Bash,
                    )
                } else {
                    malformed_known_input(
                        "bash",
                        payload,
                        "invalid persisted bash invocation".to_string(),
                    )
                }
            }
            "coordinator_bash" => BashInvocation::from_with_work_scope_target(payload.clone())
                .map_or_else(
                    |error| malformed_known_input("bash", payload, error),
                    ToolInput::Bash,
                ),
            "coordinator_present_svg" => {
                Self::from_name_and_value_with_work_scope_target("present_svg", payload)
            }
            other => Self::from_name_and_value(other, payload),
        })
    }
}

impl From<BashToolInput> for ToolInput {
    fn from(input: BashToolInput) -> Self {
        let raw = serde_json::to_value(&input).unwrap_or(Value::Null);
        BashInvocation::from_context(input).map_or_else(
            |error| ToolInput::Malformed {
                name: "bash".to_string(),
                input: raw,
                error,
            },
            ToolInput::Bash,
        )
    }
}

impl From<BashInvocation> for ToolInput {
    fn from(input: BashInvocation) -> Self {
        ToolInput::Bash(input)
    }
}
impl From<ThinkInput> for ToolInput {
    fn from(input: ThinkInput) -> Self {
        ToolInput::Think(input)
    }
}
impl From<PatchInput> for ToolInput {
    fn from(input: PatchInput) -> Self {
        ToolInput::Patch(input)
    }
}
impl From<KeywordSearchInput> for ToolInput {
    fn from(input: KeywordSearchInput) -> Self {
        ToolInput::KeywordSearch(input)
    }
}
impl From<PresentSvgInput> for ToolInput {
    fn from(input: PresentSvgInput) -> Self {
        Self::PresentSvg(input)
    }
}

impl From<CoordinatorPresentSvgInput> for ToolInput {
    fn from(input: CoordinatorPresentSvgInput) -> Self {
        Self::CoordinatorPresentSvg(input)
    }
}

impl From<ReadImageInput> for ToolInput {
    fn from(input: ReadImageInput) -> Self {
        ToolInput::ReadImage(input)
    }
}
impl From<SpawnAgentsInput> for ToolInput {
    fn from(input: SpawnAgentsInput) -> Self {
        ToolInput::SpawnAgents(input)
    }
}
impl From<ContinueSubagentInput> for ToolInput {
    fn from(input: ContinueSubagentInput) -> Self {
        Self::ContinueSubagent(input)
    }
}
impl From<SubmitResultInput> for ToolInput {
    fn from(input: SubmitResultInput) -> Self {
        ToolInput::SubmitResult(input)
    }
}
impl From<SubmitPartialInput> for ToolInput {
    fn from(input: SubmitPartialInput) -> Self {
        Self::SubmitPartial(input)
    }
}
impl From<SubmitErrorInput> for ToolInput {
    fn from(input: SubmitErrorInput) -> Self {
        ToolInput::SubmitError(input)
    }
}
impl From<ProposeTaskInput> for ToolInput {
    fn from(input: ProposeTaskInput) -> Self {
        ToolInput::ProposeTask(input)
    }
}
impl From<AskUserQuestionInput> for ToolInput {
    fn from(input: AskUserQuestionInput) -> Self {
        ToolInput::AskUserQuestion(input)
    }
}

#[derive(Clone, Copy)]
enum ToolInputContract {
    ContextWorkingDirectory,
    WorkScopeTarget,
}

impl ToolInput {
    /// Get the tool name
    #[must_use]
    pub fn tool_name(&self) -> &str {
        match self {
            ToolInput::Bash(_) => "bash",
            ToolInput::Think(_) => "think",
            ToolInput::Patch(_) => "patch",
            ToolInput::KeywordSearch(_) => "keyword_search",
            ToolInput::ReadImage(_) => "read_image",
            ToolInput::PresentSvg(_) | ToolInput::CoordinatorPresentSvg(_) => "present_svg",
            ToolInput::SpawnAgents(_) => "spawn_agents",
            ToolInput::ContinueSubagent(_) => "continue_subagent",
            ToolInput::SubmitResult(_) => "submit_result",
            ToolInput::SubmitPartial(_) => "submit_partial",
            ToolInput::SubmitError(_) => "submit_error",
            ToolInput::ProposeTask(_) => "propose_task",
            ToolInput::AskUserQuestion(_) => "ask_user_question",
            ToolInput::Unknown { name, .. } | ToolInput::Malformed { name, .. } => name,
        }
    }

    /// Check if this is a sub-agent terminal tool
    #[must_use]
    pub fn is_terminal_tool(&self) -> bool {
        matches!(
            self,
            Self::SubmitResult(_) | Self::SubmitPartial(_) | Self::SubmitError(_)
        )
    }

    /// Convert to JSON Value for tool execution
    #[must_use]
    pub fn to_value(&self) -> Value {
        match self {
            ToolInput::Bash(input) => input.to_tool_value(),
            ToolInput::Think(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::Patch(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::KeywordSearch(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::ReadImage(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::PresentSvg(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::CoordinatorPresentSvg(input) => {
                serde_json::to_value(input).unwrap_or(Value::Null)
            }
            ToolInput::SpawnAgents(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::ContinueSubagent(input) => {
                serde_json::to_value(input).unwrap_or(Value::Null)
            }
            ToolInput::SubmitResult(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::SubmitPartial(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::SubmitError(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::ProposeTask(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::AskUserQuestion(input) => serde_json::to_value(input).unwrap_or(Value::Null),
            ToolInput::Unknown { input, .. } | ToolInput::Malformed { input, .. } => input.clone(),
        }
    }

    /// Parse from tool name and JSON value.
    ///
    /// Returns `ToolInput::Malformed` (carrying the serde error) when the
    /// tool name matches a registered tool but the payload fails to parse,
    /// and `ToolInput::Unknown` only when the tool name itself is not
    /// registered. The two cases are structurally distinct so callers can
    /// surface a malformed-known input separately from an unsupported tool.
    #[must_use]
    pub fn from_name_and_value(name: &str, value: Value) -> Self {
        Self::from_name_and_value_with_contract(
            name,
            value,
            ToolInputContract::ContextWorkingDirectory,
        )
    }

    #[must_use]
    pub fn from_name_and_value_with_work_scope_target(name: &str, value: Value) -> Self {
        Self::from_name_and_value_with_contract(name, value, ToolInputContract::WorkScopeTarget)
    }

    fn from_name_and_value_with_contract(
        name: &str,
        value: Value,
        contract: ToolInputContract,
    ) -> Self {
        match name {
            "bash" if matches!(contract, ToolInputContract::WorkScopeTarget) => {
                BashInvocation::from_with_work_scope_target(value.clone()).map_or_else(
                    |error| malformed_known_input(name, value, error),
                    ToolInput::Bash,
                )
            }
            "bash" => serde_json::from_value::<BashToolInput>(value.clone())
                .map_err(|error| error.to_string())
                .and_then(BashInvocation::from_context)
                .map_or_else(
                    |error| malformed_known_input(name, value, error),
                    ToolInput::Bash,
                ),
            "think" => parse_tool_input_or_malformed::<ThinkInput>(name, value),
            "patch" => parse_tool_input_or_malformed::<PatchInput>(name, value),
            "keyword_search" => parse_tool_input_or_malformed::<KeywordSearchInput>(name, value),
            "read_image" => parse_tool_input_or_malformed::<ReadImageInput>(name, value),
            "present_svg" if matches!(contract, ToolInputContract::WorkScopeTarget) => {
                parse_tool_input_or_malformed::<CoordinatorPresentSvgInput>(name, value)
            }
            "present_svg" => parse_tool_input_or_malformed::<PresentSvgInput>(name, value),
            "spawn_agents" => parse_tool_input_or_malformed::<SpawnAgentsInput>(name, value),
            "continue_subagent" => {
                parse_tool_input_or_malformed::<ContinueSubagentInput>(name, value)
            }
            "submit_result" => parse_tool_input_or_malformed::<SubmitResultInput>(name, value),
            "submit_partial" => parse_tool_input_or_malformed::<SubmitPartialInput>(name, value),
            "submit_error" => parse_tool_input_or_malformed::<SubmitErrorInput>(name, value),
            "propose_task" => parse_tool_input_or_malformed::<ProposeTaskInput>(name, value),
            "ask_user_question" => {
                parse_tool_input_or_malformed::<AskUserQuestionInput>(name, value)
            }
            _ => ToolInput::Unknown {
                name: name.to_string(),
                input: value,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_agent_continuation_tools_preserve_typed_inputs_through_storage() {
        for (name, payload, terminal) in [
            (
                "continue_subagent",
                serde_json::json!({
                    "child_id": "child",
                    "after_run_id": "previous-run",
                    "additional_turns": 15,
                    "instruction": null
                }),
                false,
            ),
            (
                "submit_partial",
                serde_json::json!({"report": "Changed the file"}),
                true,
            ),
        ] {
            let input = ToolInput::from_name_and_value(name, payload.clone());
            assert!(matches!(
                input,
                ToolInput::ContinueSubagent(_) | ToolInput::SubmitPartial(_)
            ));
            assert_eq!(input.tool_name(), name);
            assert_eq!(input.to_value(), payload);
            assert_eq!(input.is_terminal_tool(), terminal);
            assert_eq!(
                serde_json::from_value::<ToolInput>(serde_json::to_value(&input).unwrap()).unwrap(),
                input
            );
        }
    }

    #[test]
    fn awaiting_user_response_identity_preserves_legacy_absence_and_new_value() {
        let legacy: ConvState = serde_json::from_value(serde_json::json!({
            "type": "awaiting_user_response",
            "questions": [],
            "tool_use_id": "provider-tool"
        }))
        .expect("legacy pending question should deserialize");
        let ConvState::AwaitingUserResponse {
            request_authority,
            ask_message_id,
            ..
        } = &legacy
        else {
            panic!("expected awaiting user response");
        };
        assert_eq!(*ask_message_id, None);
        assert!(request_authority.is_legacy());
        let serialized = serde_json::to_value(&legacy).unwrap();
        assert!(serialized.get("request_id").is_none());

        let request_authority = QuestionRequestAuthority::new();
        let request_id = request_authority.request_id().unwrap().clone();
        let identified = ConvState::AwaitingUserResponse {
            ask_message_id: None,
            questions: vec![],
            tool_use_id: "provider-tool".into(),
            request_authority,
        };
        let restored: ConvState =
            serde_json::from_value(serde_json::to_value(&identified).unwrap())
                .expect("identified pending question should roundtrip");
        assert_eq!(restored, identified);
        assert_eq!(
            serde_json::to_value(restored).unwrap()["request_id"],
            request_id.as_str()
        );
    }

    #[test]
    fn ask_user_question_validates_shape_and_normalizes_blank_descriptions() {
        let option = |label: &str, description: Option<&str>| QuestionOption {
            label: label.into(),
            description: description.map(str::to_string),
            preview: None,
        };
        let mut input = AskUserQuestionInput {
            questions: vec![UserQuestion {
                question: "Which implementation should we use?".into(),
                header: "Choice".into(),
                options: vec![
                    option("First", Some("   ")),
                    option("Second", Some("Preserved")),
                ],
                multi_select: false,
            }],
            metadata: None,
        };
        input.validate_and_normalize().unwrap();
        assert_eq!(input.questions[0].options[0].description, None);
        assert_eq!(
            input.questions[0].options[1].description.as_deref(),
            Some("Preserved")
        );

        input.questions.push(input.questions[0].clone());
        assert!(input
            .validate_and_normalize()
            .unwrap_err()
            .contains("duplicates question text"));
        input.questions.pop();
        input.questions[0].options[1].label = "First".into();
        assert!(input
            .validate_and_normalize()
            .unwrap_err()
            .contains("duplicates option label"));
    }
    #[test]
    fn render_question_answers_separates_preset_preview_and_user_note_provenance() {
        let questions = vec![UserQuestion {
            question: "Which library?".into(),
            header: "Dependencies".into(),
            options: vec![
                QuestionOption {
                    label: "lodash".into(),
                    description: None,
                    preview: Some("import _ from 'lodash';\n_.chunk(items, 2);".into()),
                },
                QuestionOption {
                    label: "date-fns".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: false,
        }];
        let answers =
            std::collections::HashMap::from([("Which library?".to_string(), "lodash".to_string())]);
        let annotations = std::collections::HashMap::from([(
            "Which library?".to_string(),
            QuestionAnnotation {
                preview: Some("caller-supplied preview must be ignored".into()),
                notes: Some("only for dates".into()),
                ..Default::default()
            },
        )]);

        let rendered = render_question_answers(
            &questions,
            &answers,
            Some(&annotations),
            QuestionResponder::User,
        );
        assert_eq!(
            rendered,
            concat!(
                "Agent question (Dependencies): \"Which library?\"\n",
                "User selected preset: \"lodash\"\n",
                "Agent-authored option preview:\n",
                "import _ from 'lodash';\n_.chunk(items, 2);\n",
                "User-written note: only for dates\n\n",
                "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only user-written answers and notes are the user's own words.",
            )
        );
    }

    #[test]
    fn render_question_answers_marks_custom_answer_as_user_written_without_preset_footer() {
        let questions = vec![UserQuestion {
            question: "Which library?".into(),
            header: "Dependencies".into(),
            options: vec![
                QuestionOption {
                    label: "lodash".into(),
                    description: None,
                    preview: Some("ignored".into()),
                },
                QuestionOption {
                    label: "date-fns".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: false,
        }];
        let answers = std::collections::HashMap::from([(
            "Which library?".to_string(),
            "use native Intl.DateTimeFormat".to_string(),
        )]);
        let annotations = std::collections::HashMap::from([(
            "Which library?".to_string(),
            QuestionAnnotation {
                preview: None,
                notes: Some("avoid new dependencies".into()),
                ..Default::default()
            },
        )]);

        let rendered = render_question_answers(
            &questions,
            &answers,
            Some(&annotations),
            QuestionResponder::User,
        );
        assert_eq!(
            rendered,
            concat!(
                "Agent question (Dependencies): \"Which library?\"\n",
                "User-written answer: \"use native Intl.DateTimeFormat\"\n",
                "User-written note: avoid new dependencies",
            )
        );
    }

    #[test]
    fn render_question_answers_preserves_explicit_provenance_and_never_invents_presets() {
        let multi = vec![UserQuestion {
            question: "Which capabilities?".into(),
            header: "Access".into(),
            options: vec![
                QuestionOption {
                    label: "Delete files".into(),
                    description: None,
                    preview: None,
                },
                QuestionOption {
                    label: "Read, write".into(),
                    description: None,
                    preview: None,
                },
                QuestionOption {
                    label: "Search".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: true,
        }];

        // Explicit provenance: multi-select preset + custom Other text.
        let preset_and_custom_answers = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            "Delete files, only scratch files".to_string(),
        )]);
        let preset_and_custom_annotations = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec!["Delete files".into()]),
                custom_answer: Some("only scratch files".into()),
                ..Default::default()
            },
        )]);
        assert_eq!(
            render_question_answers(
                &multi,
                &preset_and_custom_answers,
                Some(&preset_and_custom_annotations),
                QuestionResponder::User,
            ),
            concat!(
                "Agent question (Access): \"Which capabilities?\"\n",
                "User selected preset: \"Delete files\"\n",
                "User-written answer: \"only scratch files\"\n\n",
                "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only user-written answers and notes are the user's own words.",
            )
        );

        // Explicit provenance: Other-only answer starting with a preset label + comma
        // MUST NOT invent a preset selection.
        let other_with_prefix_answers = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            "Delete files, but only scratch files".to_string(),
        )]);
        let other_only_annotations = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec![]),
                custom_answer: Some("Delete files, but only scratch files".into()),
                ..Default::default()
            },
        )]);
        assert_eq!(
            render_question_answers(
                &multi,
                &other_with_prefix_answers,
                Some(&other_only_annotations),
                QuestionResponder::User,
            ),
            "Agent question (Access): \"Which capabilities?\"\nUser-written answer: \"Delete files, but only scratch files\""
        );

        // Legacy fallback (no explicit annotation): mixed preset prefix + custom tail
        // must NOT invent a partial preset split; render full unmodified user-written answer.
        assert_eq!(
            render_question_answers(
                &multi,
                &other_with_prefix_answers,
                None,
                QuestionResponder::User,
            ),
            "Agent question (Access): \"Which capabilities?\"\nUser-written answer: \"Delete files, but only scratch files\""
        );
    }

    #[test]
    fn render_question_answers_rejects_mismatched_explicit_provenance_without_dropping_answer() {
        let multi = vec![UserQuestion {
            question: "Which capabilities?".into(),
            header: "Access".into(),
            options: vec![
                QuestionOption {
                    label: "Delete files".into(),
                    description: None,
                    preview: None,
                },
                QuestionOption {
                    label: "Keep files".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: true,
        }];

        // Partial multi-select annotation missing custom_answer must NOT drop trailing text.
        let partial_answers = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            "Delete files, only scratch files".to_string(),
        )]);
        let partial_annotations = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec!["Delete files".into()]),
                custom_answer: None,
                ..Default::default()
            },
        )]);
        assert_eq!(
            render_question_answers(
                &multi,
                &partial_answers,
                Some(&partial_annotations),
                QuestionResponder::User,
            ),
            "Agent question (Access): \"Which capabilities?\"\nUser-written answer: \"Delete files, only scratch files\""
        );

        // Mismatched annotation must NOT overwrite answer.
        let keep_answers = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            "Keep files".to_string(),
        )]);
        let wrong_preset = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec!["Delete files".into()]),
                custom_answer: None,
                ..Default::default()
            },
        )]);
        assert_eq!(
            render_question_answers(
                &multi,
                &keep_answers,
                Some(&wrong_preset),
                QuestionResponder::User,
            ),
            "Agent question (Access): \"Which capabilities?\"\nUser-written answer: \"Keep files\""
        );

        // Mixed valid + unknown label must NOT drop the unknown part.
        let unknown_label = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec!["Delete files".into(), "Unknown".into()]),
                custom_answer: None,
                ..Default::default()
            },
        )]);
        assert_eq!(
            render_question_answers(
                &multi,
                &partial_answers,
                Some(&unknown_label),
                QuestionResponder::User,
            ),
            "Agent question (Access): \"Which capabilities?\"\nUser-written answer: \"Delete files, only scratch files\""
        );
    }

    #[test]
    fn render_question_answers_enforces_single_select_invariants_and_ignores_caller_preview() {
        let single = vec![UserQuestion {
            question: "Which action?".into(),
            header: "Action".into(),
            options: vec![
                QuestionOption {
                    label: "Delete files".into(),
                    description: None,
                    preview: Some("stored preview".into()),
                },
                QuestionOption {
                    label: "Keep files".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: false,
        }];
        let single_answers = std::collections::HashMap::from([(
            "Which action?".to_string(),
            "Delete files".to_string(),
        )]);
        let invalid_single = std::collections::HashMap::from([(
            "Which action?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec!["Delete files".into()]),
                custom_answer: Some("extra".into()),
                preview: Some("forged preview".into()),
                notes: None,
            },
        )]);
        assert_eq!(
            render_question_answers(
                &single,
                &single_answers,
                Some(&invalid_single),
                QuestionResponder::User,
            ),
            "Agent question (Action): \"Which action?\"\nUser-written answer: \"Delete files\""
        );

        let valid_single_forged_preview = std::collections::HashMap::from([(
            "Which action?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec!["Delete files".into()]),
                custom_answer: None,
                preview: Some("forged preview".into()),
                notes: None,
            },
        )]);
        let rendered_valid = render_question_answers(
            &single,
            &single_answers,
            Some(&valid_single_forged_preview),
            QuestionResponder::User,
        );
        assert!(rendered_valid.contains("Agent-authored option preview:\nstored preview"));
        assert!(!rendered_valid.contains("forged preview"));
    }

    #[test]
    fn render_question_answers_falls_back_to_canonical_answer_on_contradictions() {
        let single = vec![UserQuestion {
            question: "Which action?".into(),
            header: "Action".into(),
            options: vec![
                QuestionOption {
                    label: "Delete files".into(),
                    description: None,
                    preview: Some("stored preview".into()),
                },
                QuestionOption {
                    label: "Keep files".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: false,
        }];

        // Contradiction: answers_cover_questions validates canonical `answers` ("Keep files"),
        // and render_question_answers refuses to substitute conflicting `selected_options`
        // ("Delete files") or emit its stored preview.
        let keep_answers = std::collections::HashMap::from([(
            "Which action?".to_string(),
            "Keep files".to_string(),
        )]);
        let conflicting_preset = std::collections::HashMap::from([(
            "Which action?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec!["Delete files".into()]),
                custom_answer: None,
                ..Default::default()
            },
        )]);
        assert!(answers_cover_questions(
            &single,
            &keep_answers,
            Some(&conflicting_preset)
        ));
        let rendered_conflict = render_question_answers(
            &single,
            &keep_answers,
            Some(&conflicting_preset),
            QuestionResponder::User,
        );
        assert_eq!(
            rendered_conflict,
            "Agent question (Action): \"Which action?\"\nUser-written answer: \"Keep files\""
        );
        assert!(!rendered_conflict.contains("stored preview"));

        // Contradiction: empty selected_options with custom_answer disagreeing with canonical answer
        // falls back to canonical answer on both single-select and multi-select.
        let conflicting_custom = std::collections::HashMap::from([(
            "Which action?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec![]),
                custom_answer: Some("Delete files".into()),
                ..Default::default()
            },
        )]);
        assert_eq!(
            render_question_answers(
                &single,
                &keep_answers,
                Some(&conflicting_custom),
                QuestionResponder::User,
            ),
            "Agent question (Action): \"Which action?\"\nUser-written answer: \"Keep files\""
        );

        let mut multi_actions = single;
        multi_actions[0].multi_select = true;
        assert_eq!(
            render_question_answers(
                &multi_actions,
                &keep_answers,
                Some(&conflicting_custom),
                QuestionResponder::User,
            ),
            "Agent question (Action): \"Which action?\"\nUser-written answer: \"Keep files\""
        );

        // Duplicate preset labels in selected_options fall back to canonical answer.
        let duplicate_answers = std::collections::HashMap::from([(
            "Which action?".to_string(),
            "Delete files, Delete files".to_string(),
        )]);
        let duplicate_annotations = std::collections::HashMap::from([(
            "Which action?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec!["Delete files".into(), "Delete files".into()]),
                custom_answer: None,
                ..Default::default()
            },
        )]);
        assert_eq!(
            render_question_answers(
                &multi_actions,
                &duplicate_answers,
                Some(&duplicate_annotations),
                QuestionResponder::User,
            ),
            "Agent question (Action): \"Which action?\"\nUser-written answer: \"Delete files, Delete files\""
        );
    }

    #[test]
    fn render_question_answers_legacy_fallback_and_exact_label_in_other() {
        let multi = vec![UserQuestion {
            question: "Which capabilities?".into(),
            header: "Access".into(),
            options: vec![
                QuestionOption {
                    label: "Read, write".into(),
                    description: None,
                    preview: None,
                },
                QuestionOption {
                    label: "Search".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: true,
        }];

        // Legacy fallback (no explicit annotation): exact multi-select preset list
        // including a label containing a comma splits cleanly when no tail remains.
        let presets_only = std::collections::HashMap::from([(
            "Which capabilities?".to_string(),
            "Read, write, Search".to_string(),
        )]);
        assert_eq!(
            render_question_answers(&multi, &presets_only, None, QuestionResponder::User),
            concat!(
                "Agent question (Access): \"Which capabilities?\"\n",
                "User selected presets: \"Read, write\", \"Search\"\n\n",
                "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only user-written answers and notes are the user's own words.",
            )
        );

        // Empty multi-select answer emits empty user-written answer line rather than dropping it.
        let empty_multi =
            std::collections::HashMap::from([("Which capabilities?".to_string(), String::new())]);
        assert_eq!(
            render_question_answers(&multi, &empty_multi, None, QuestionResponder::User),
            "Agent question (Access): \"Which capabilities?\"\nUser-written answer: \"\""
        );

        // Single-select Other-only typing the exact preset label with selected_options: []
        // renders as user-written answer and omits the preset preview.
        let single = vec![UserQuestion {
            question: "Which action?".into(),
            header: "Action".into(),
            options: vec![
                QuestionOption {
                    label: "Delete files".into(),
                    description: None,
                    preview: Some("rm -rf /tmp/scratch".into()),
                },
                QuestionOption {
                    label: "Keep files".into(),
                    description: None,
                    preview: None,
                },
            ],
            multi_select: false,
        }];
        let exact_label_in_other = std::collections::HashMap::from([(
            "Which action?".to_string(),
            "Delete files".to_string(),
        )]);
        let exact_label_other_annotation = std::collections::HashMap::from([(
            "Which action?".to_string(),
            QuestionAnnotation {
                selected_options: Some(vec![]),
                custom_answer: Some("Delete files".into()),
                ..Default::default()
            },
        )]);
        assert_eq!(
            render_question_answers(
                &single,
                &exact_label_in_other,
                Some(&exact_label_other_annotation),
                QuestionResponder::User,
            ),
            "Agent question (Action): \"Which action?\"\nUser-written answer: \"Delete files\""
        );
    }

    #[test]
    fn render_question_answers_attributes_coordinator_responder_and_handles_empty_header() {
        let questions = vec![UserQuestion {
            question: "Which database?".into(),
            header: String::new(),
            options: vec![QuestionOption {
                label: "SQLite".into(),
                description: None,
                preview: None,
            }],
            multi_select: false,
        }];
        let answers = std::collections::HashMap::from([(
            "Which database?".to_string(),
            "SQLite".to_string(),
        )]);
        let annotations = std::collections::HashMap::from([(
            "Which database?".to_string(),
            QuestionAnnotation {
                preview: None,
                notes: Some("after CI".into()),
                ..Default::default()
            },
        )]);

        let rendered = render_question_answers(
            &questions,
            &answers,
            Some(&annotations),
            QuestionResponder::Coordinator,
        );
        assert_eq!(
            rendered,
            concat!(
                "Agent question: \"Which database?\"\n",
                "Coordinator selected preset: \"SQLite\"\n",
                "Coordinator-written note: after CI\n\n",
                "Note: Preset options and previews are agent-authored; selecting a preset confirms the chosen option, not incidental caveats or unrequested safeguards in agent-authored text. Only Coordinator-written answers and notes are the Coordinator's own words.",
            )
        );
    }

    #[test]
    fn legacy_bash_tool_input_deserializes_as_modern_run() {
        let input: ToolInput = serde_json::from_value(serde_json::json!({
            "_tool": "bash",
            "command": "echo legacy",
            "mode": "default"
        }))
        .expect("legacy bash state should deserialize");

        let ToolInput::Bash(input) = input else {
            panic!("expected bash input");
        };
        assert!(matches!(
            input,
            BashInvocation::Run {
                cmd,
                target: crate::domain::bash_types::BashSpawnTarget::Context,
                ..
            } if cmd == "echo legacy"
        ));
    }

    #[test]
    fn unknown_tool_input_preserves_original_name_and_payload() {
        let input: ToolInput = serde_json::from_value(serde_json::json!({
            "_tool": "unknown",
            "name": "bash",
            "input": { "op": "run", "command": "bad" }
        }))
        .expect("unknown tool state should deserialize");

        let ToolInput::Unknown { name, input } = input else {
            panic!("expected unknown input");
        };
        assert_eq!(name, "bash");
        assert_eq!(input["op"], "run");
        assert_eq!(input["command"], "bad");
    }

    #[test]
    fn retired_commission_review_input_is_an_unknown_tool() {
        let payload = serde_json::json!({"brief": "Review before merge"});
        let parsed = ToolInput::from_name_and_value("commission_review", payload.clone());
        assert_eq!(
            parsed,
            ToolInput::Unknown {
                name: "commission_review".to_string(),
                input: payload,
            }
        );
    }

    #[test]
    fn work_scope_target_bash_is_typed_and_context_bash_rejects_work_scope_id() {
        let work_scope_id = crate::work_scope::WorkScopeId::new();
        let payload = serde_json::json!({
            "op": "run",
            "cmd": "pwd",
            "work_scope_id": work_scope_id
        });
        let typed = ToolInput::from_name_and_value_with_work_scope_target("bash", payload.clone());
        assert!(matches!(typed, ToolInput::Bash(_)));
        assert_eq!(typed.tool_name(), "bash");
        let redispatched = typed.to_value();
        assert_eq!(redispatched["op"], "run");
        assert_eq!(redispatched["cmd"], "pwd");
        assert_eq!(redispatched["work_scope_id"], work_scope_id.to_string());

        let durable = serde_json::to_value(&typed).unwrap();
        let restored: ToolInput = serde_json::from_value(durable).unwrap();
        assert_eq!(restored, typed);
        let ToolInput::Bash(BashInvocation::Run { target, .. }) = restored else {
            panic!("expected bash run");
        };
        assert!(
            matches!(target, crate::domain::bash_types::BashSpawnTarget::WorkScope(id) if id == work_scope_id)
        );
        assert!(matches!(
            ToolInput::from_name_and_value("bash", payload),
            ToolInput::Malformed { .. }
        ));
    }

    #[test]
    fn short_lived_coordinator_bash_representation_migrates_to_work_scope_invocation() {
        let work_scope_id = crate::work_scope::WorkScopeId::new();
        let durable = serde_json::json!({
            "_tool": "coordinator_bash",
            "op": "run",
            "cmd": "pwd",
            "work_scope_id": work_scope_id,
            "label": null,
            "wait_seconds": null,
            "lines": null,
            "since": null
        });
        let restored: ToolInput = serde_json::from_value(durable).unwrap();
        let ToolInput::Bash(BashInvocation::Run {
            target: crate::domain::bash_types::BashSpawnTarget::WorkScope(id),
            ..
        }) = restored
        else {
            panic!("expected work-scope-target bash invocation");
        };
        assert_eq!(id, work_scope_id);
    }

    #[test]
    fn legacy_malformed_coordinator_bash_retains_redispatch_payload() {
        let durable = serde_json::json!({
            "_tool": "malformed",
            "name": "bash",
            "input": {
                "op": "run",
                "cmd": "pwd",
                "cwd": "/tmp/work"
            },
            "error": "unknown field `cwd`"
        });
        let restored: ToolInput = serde_json::from_value(durable).unwrap();
        assert!(matches!(restored, ToolInput::Malformed { .. }));
        assert_eq!(restored.tool_name(), "bash");
        assert_eq!(restored.to_value()["cwd"], "/tmp/work");
    }

    /// A known tool name with a payload that fails to deserialize must produce
    /// `ToolInput::Malformed` — structurally distinct from `Unknown` (which is
    /// reserved for unsupported tool names). This is the regression guard for
    /// task 13018: previously both cases collapsed into the same `Unknown`
    /// variant, hiding "schema drift / bad LLM output" inside "tool we don't
    /// have."
    #[test]
    fn work_scope_contract_parses_coordinator_present_svg_without_malformed_fallback() {
        let input = ToolInput::from_name_and_value_with_work_scope_target(
            "present_svg",
            serde_json::json!({
                "work_scope_id": "scope-1",
                "path": "/scope/chart.svg",
                "title": "Chart",
                "description": "A chart"
            }),
        );
        assert!(matches!(input, ToolInput::CoordinatorPresentSvg(_)));
        assert_eq!(input.tool_name(), "present_svg");
        assert_eq!(input.to_value()["work_scope_id"], "scope-1");
        let persisted = serde_json::to_string(&input).unwrap();
        let restored: ToolInput = serde_json::from_str(&persisted).unwrap();
        assert_eq!(restored, input);
        assert!(matches!(restored, ToolInput::CoordinatorPresentSvg(_)));
    }

    #[test]
    fn malformed_known_tool_is_distinct_from_unknown() {
        // `think` is a registered tool; `thoughts` is required as a string, but
        // here it's an integer — deserialisation fails.
        let bad_payload = serde_json::json!({ "thoughts": 42 });
        let parsed = ToolInput::from_name_and_value("think", bad_payload.clone());
        // reason: this assertion only cares about Malformed vs. everything else;
        // enumerating all 10+ typed-tool variants would obscure intent.
        #[allow(clippy::wildcard_enum_match_arm)]
        match parsed {
            ToolInput::Malformed { name, input, error } => {
                assert_eq!(name, "think");
                assert_eq!(input, bad_payload);
                assert!(
                    !error.is_empty(),
                    "Malformed must carry the serde error string"
                );
            }
            other => panic!("expected Malformed for malformed known tool, got {other:?}"),
        }

        // A genuinely-unknown tool name still produces `Unknown` — the two
        // cases must not collapse in either direction.
        let parsed =
            ToolInput::from_name_and_value("tool_we_do_not_have", serde_json::json!({"x": 1}));
        assert!(
            matches!(parsed, ToolInput::Unknown { .. }),
            "expected Unknown for unregistered name, got {parsed:?}"
        );
    }

    /// `ToolInput::Malformed` must round-trip through the persisted
    /// `_tool`-tagged JSON used for `ConvState` serialisation, so a tool call
    /// captured mid-execution can survive a server restart with its serde
    /// error attached for surfacing on resume.
    #[test]
    fn malformed_tool_input_round_trips() {
        let original = ToolInput::Malformed {
            name: "propose_task".to_string(),
            input: serde_json::json!({"unexpected": "shape"}),
            error: "missing field `task_file`".to_string(),
        };
        let encoded = serde_json::to_value(&original).unwrap();
        assert_eq!(encoded["_tool"], "malformed");
        let decoded: ToolInput = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, original);
    }

    /// A `_tool: malformed` payload missing a required field is persisted-state
    /// corruption — deserialization must fail loudly rather than silently
    /// degrade to `Unknown { name: "malformed" }` (which would reach executor
    /// dispatch as a tool literally named "malformed").
    #[test]
    fn malformed_tool_input_with_missing_field_is_rejected() {
        for partial in [
            serde_json::json!({"_tool": "malformed", "input": {}, "error": "e"}),
            serde_json::json!({"_tool": "malformed", "name": "bash", "error": "e"}),
            serde_json::json!({"_tool": "malformed", "name": "bash", "input": {}}),
        ] {
            assert!(
                serde_json::from_value::<ToolInput>(partial.clone()).is_err(),
                "corrupt malformed payload must fail to deserialize: {partial}"
            );
        }
    }

    /// Task 13014: `ConvState::ToolExecuting` is strict-deserialized — a
    /// persisted row missing a field is corruption, not a defaultable absence
    /// (`reset_all_to_idle` wipes this transient state on startup, so a
    /// cross-version row can never legitimately reach this code path). This
    /// test locks the strictness: re-adding `#[serde(default)]` would silently
    /// regress it.
    #[test]
    fn tool_executing_rejects_rows_missing_fields() {
        // A complete row deserializes fine.
        let complete = serde_json::json!({
            "type": "tool_executing",
            "current_tool": { "id": "t1", "name": "think",
                "input": { "_tool": "think", "thoughts": "" } },
            "remaining_tools": [],
            "completed_results": [],
            "pending_sub_agents": [],
            "assistant_message": AssistantMessage::default(),
        });
        assert!(
            serde_json::from_value::<ConvState>(complete.clone()).is_ok(),
            "a complete tool_executing row must deserialize"
        );

        // Dropping any field is now a loud error, not a silent default.
        for field in [
            "completed_results",
            "pending_sub_agents",
            "assistant_message",
        ] {
            let mut partial = complete.clone();
            partial.as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<ConvState>(partial).is_err(),
                "tool_executing missing `{field}` must fail to deserialize"
            );
        }
    }

    #[test]
    fn continuation_recovery_defaults_missing_attempt_to_first_attempt() {
        let state: ConvState = serde_json::from_value(serde_json::json!({
            "type": "awaiting_recovery",
            "message": "refresh credentials",
            "error_kind": "auth",
            "recovery_kind": "credential",
            "resume": {
                "type": "continuation_summary",
                "request": { "rejected_tool_calls": [] }
            }
        }))
        .expect("pre-feature continuation recovery row should deserialize");

        let ConvState::AwaitingRecovery {
            resume: RecoveryResumeTarget::ContinuationSummary { request },
            ..
        } = state
        else {
            panic!("expected continuation recovery state");
        };
        assert_eq!(request.attempt, 1);
    }

    /// The `match` below is intentionally wildcard-free: adding a new
    /// `ConvState` variant breaks this test's compilation, forcing an
    /// explicit decision about whether a mid-state model swap is safe
    /// for that variant (correct-by-construction guard).
    #[test]
    fn legacy_awaiting_continuation_deserializes_with_stable_operation_identity() {
        let legacy = serde_json::json!({
            "type": "awaiting_continuation",
            "rejected_tool_calls": [],
            "attempt": 2
        });
        let state: ConvState =
            serde_json::from_value(legacy).expect("legacy state must deserialize");
        assert!(matches!(
            state,
            ConvState::AwaitingContinuation { request }
                if request.operation_id == LEGACY_CONTINUATION_OPERATION_ID
                    && request.attempt == 2
        ));
    }

    // reason: exhaustive per-variant ConvState construction is inherently long.
    #[allow(clippy::too_many_lines)]
    fn one_of_each_state() -> Vec<ConvState> {
        fn err() -> ConvState {
            ConvState::Error {
                message: "overloaded".into(),
                error_kind: ErrorKind::ServerOverloaded,
                resets_at: None,
            }
        }
        fn tool_call() -> ToolCall {
            ToolCall::new(
                "t1",
                ToolInput::Think(ThinkInput {
                    thoughts: String::new(),
                }),
            )
        }

        vec![
            ConvState::Idle,
            ConvState::LlmRequesting { attempt: 1 },
            ConvState::ToolExecuting {
                current_tool: tool_call(),
                remaining_tools: vec![],
                completed_results: vec![],
                pending_sub_agents: vec![],
                assistant_message: AssistantMessage::default(),
            },
            ConvState::CancellingTool {
                tool_use_id: "t1".into(),
                cause: crate::domain::sm_event::CancelCause::UserRequested,
                skipped_tools: vec![],
                completed_results: vec![],
                assistant_message: AssistantMessage::default(),
                pending_sub_agents: vec![],
            },
            ConvState::AwaitingSubAgents {
                pending: vec![],
                completed_results: vec![],
                spawn_tool_id: None,
            },
            ConvState::CancellingSubAgents {
                pending: vec![],
                completed_results: vec![],
                cause: crate::domain::sm_event::CancelCause::UserRequested,
                spawn_tool_id: None,
                forced_tool_retirement: ForcedToolRetirement::NotObserved,
            },
            ConvState::Completed {
                result: "ok".into(),
            },
            ConvState::Failed {
                error: "boom".into(),
                error_kind: ErrorKind::SubAgentError,
            },
            ConvState::Provisioning {
                job_id: "job".into(),
                phase: ConversationCreationPhase::Provisioning,
            },
            ConvState::CreationFailed {
                job_id: "job".into(),
                error: "failed".into(),
                error_kind: ErrorKind::ServerError,
            },
            err(),
            ConvState::AwaitingRecovery {
                message: "auth".into(),
                error_kind: ErrorKind::Auth,
                recovery_kind: RecoveryKind::Credential,
                resume: RecoveryResumeTarget::ConversationTurn,
            },
            ConvState::AwaitingContinuation {
                request: ContinuationSummaryRequest {
                    operation_id: "test-operation".into(),
                    rejected_tool_calls: vec![],
                    attempt: 1,
                },
            },
            ConvState::AwaitingTaskApproval {
                task_file: "tasks/x.md".into(),
                title: "t".into(),
                priority: crate::task_source::Priority::P1,
                plan: "plan".into(),
                reviewed_proposal: None,
            },
            ConvState::AwaitingUserResponse {
                ask_message_id: None,
                questions: vec![],
                tool_use_id: "t1".into(),
                request_authority: QuestionRequestAuthority::new(),
            },
            ConvState::ContextExhausted {
                summary: "s".into(),
            },
            ConvState::HandedOff {
                successor_conv_id: "next".into(),
            },
            ConvState::SeededLlmRequesting {
                seed_message_id: "seed".into(),
                attempt: 1,
            },
            ConvState::Terminal,
            ConvState::CreationCancelled {
                job_id: "job".into(),
            },
            ConvState::ServerOverloadRetrying {
                retry: ServerOverloadRetry {
                    target: ServerOverloadTarget::Ordinary,
                    phase: ServerOverloadPhase::InFlight,
                    attempt: 1,
                    started_at: chrono::DateTime::UNIX_EPOCH,
                    deadline_at: chrono::DateTime::UNIX_EPOCH,
                    logical_request_id: "request".into(),
                    model_id: "model".into(),
                },
            },
            ConvState::RecoverableContinuationFailure {
                failure: RecoverableContinuationFailure {
                    request: ContinuationSummaryRequest {
                        operation_id: "test-operation".into(),
                        rejected_tool_calls: vec![],
                        attempt: 1,
                    },
                    message: "failed".into(),
                    error_kind: ErrorKind::ServerError,
                },
            },
        ]
    }

    /// Clients decode the `type` tag; `ConvStateKind` is what they are checked against.
    #[test]
    fn every_state_serializes_under_its_kind() {
        let mut kinds = Vec::new();
        for state in one_of_each_state() {
            let tag = serde_json::to_value(&state).unwrap()["type"].clone();
            assert_eq!(tag, state.kind().as_str());
            assert_eq!(tag, serde_json::to_value(state.kind()).unwrap());
            assert!(!kinds.contains(&state.kind()), "{tag} twice");
            kinds.push(state.kind());
        }
        for kind in ConvStateKind::ALL {
            assert!(kinds.contains(kind), "no state of kind {kind:?}");
        }
    }

    #[test]
    // reason: exhaustive per-variant ConvState construction is inherently long;
    // splitting it would scatter the correct-by-construction guard described above.
    #[allow(clippy::too_many_lines)]
    fn allows_model_change_only_from_settled_recoverable_states() {
        let all = one_of_each_state();

        for state in &all {
            // Independent restatement of the predicate. Exhaustive (no
            // `_` arm) so a new variant fails to compile here.
            let expected = match state {
                ConvState::Idle
                | ConvState::Error { .. }
                | ConvState::RecoverableContinuationFailure { .. } => true,
                ConvState::LlmRequesting { .. }
                | ConvState::ServerOverloadRetrying { .. }
                | ConvState::SeededLlmRequesting { .. }
                | ConvState::Provisioning { .. }
                | ConvState::ToolExecuting { .. }
                | ConvState::CancellingTool { .. }
                | ConvState::AwaitingSubAgents { .. }
                | ConvState::CancellingSubAgents { .. }
                | ConvState::Completed { .. }
                | ConvState::Failed { .. }
                | ConvState::CreationFailed { .. }
                | ConvState::CreationCancelled { .. }
                | ConvState::AwaitingRecovery { .. }
                | ConvState::AwaitingContinuation { .. }
                | ConvState::AwaitingTaskApproval { .. }
                | ConvState::AwaitingUserResponse { .. }
                | ConvState::ContextExhausted { .. }
                | ConvState::HandedOff { .. }
                | ConvState::Terminal => false,
            };
            assert_eq!(
                state.allows_model_change(),
                expected,
                "allows_model_change mismatch for {}",
                state.variant_name()
            );
        }
    }
}

/// A tool call from the LLM with typed input.
///
/// On the wire we expose `name` at the top level (not buried inside the
/// `_tool` serde-tag of `ToolInput`). The `_tool` tag is an internal
/// encoding for the typed enum — for `ToolInput::Unknown` it serializes
/// as the literal string `"unknown"`, which is useless to consumers. The
/// authoritative tool name lives at `ToolCall.name` and is emitted by the
/// custom `Serialize` impl below. Derived `Deserialize` ignores the extra
/// `name` field on read-back (we reconstruct it from the inner variant via
/// `input.tool_name()` whenever it is needed).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub input: ToolInput,
}

impl Serialize for ToolCall {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("name", self.input.tool_name())?;
        map.serialize_entry("input", &self.input)?;
        map.end()
    }
}

impl ToolCall {
    pub fn new(id: impl Into<String>, input: ToolInput) -> Self {
        Self {
            id: id.into(),
            input,
        }
    }

    /// Get the tool name
    #[must_use]
    pub fn name(&self) -> &str {
        self.input.tool_name()
    }
}

// ============================================================================
// Assistant Message — bundled representation for atomic persistence
// ============================================================================

/// An LLM assistant message held in state until persistence.
/// Bundles content, display metadata, usage stats, and message ID so they
/// cannot be partially threaded or forgotten.
///
/// `created_at` is captured once at construction and threaded through BOTH
/// the eager SSE broadcast (`Effect::BroadcastAssistantMessage`) and the
/// eventual DB persist at `persist_checkpoint`. Keeping them in lockstep
/// prevents a user-visible timestamp jump: without this, the eager copy
/// carries one `phoenix_time::utc_now()` and the persisted DB row carries a later one,
/// so reconnecting clients would see the message timestamp shift when init
/// merges the DB row in. `#[serde(default = "phoenix_time::utc_now")]` lets old
/// `ConvState` JSON rows without the field deserialise cleanly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessage {
    pub message_id: String,
    pub content: Vec<ContentBlock>,
    pub usage: Option<UsageData>,
    pub display_data: Option<Value>,
    #[serde(default = "phoenix_time::utc_now")]
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl Default for AssistantMessage {
    fn default() -> Self {
        Self {
            message_id: String::new(),
            content: Vec::new(),
            usage: None,
            display_data: None,
            created_at: phoenix_time::utc_now(),
        }
    }
}

impl AssistantMessage {
    /// Construct with an explicit `message_id`. Production code threads the
    /// LLM dispatch's `request_id` through so the streaming `Token` events
    /// (which already carry it) share identity with this finalized message —
    /// the UI keys its in-flight streaming render unit by `request_id`, the
    /// eventual `agent_turn` render unit by `message_id`, and the two match
    /// exactly because they're the same string. Tests can pass a fresh
    /// `Uuid::new_v4().to_string()` if they don't care about the wire trace.
    #[must_use]
    pub fn new(
        message_id: String,
        content: Vec<ContentBlock>,
        usage: Option<UsageData>,
        display_data: Option<Value>,
    ) -> Self {
        Self {
            message_id,
            content,
            usage,
            display_data,
            created_at: phoenix_time::utc_now(),
        }
    }

    /// Returns references to the `ToolUse` blocks in content.
    /// Used by `CheckpointData::tool_round()` to enforce the matching-count invariant.
    #[must_use]
    pub fn tool_uses(&self) -> Vec<&ContentBlock> {
        self.content
            .iter()
            .filter(|b| matches!(b, ContentBlock::ToolUse { .. }))
            .collect()
    }
}

// ============================================================================
// Conversation State
// ============================================================================

/// Active recovery mechanism in flight (REQ-BED-030).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    /// Credential helper subprocess is running (OIDC flow in progress).
    Credential,
}

const fn first_continuation_attempt() -> u32 {
    1
}

pub const LEGACY_CONTINUATION_OPERATION_ID: &str = "legacy-continuation-operation";

fn default_continuation_operation_id() -> String {
    LEGACY_CONTINUATION_OPERATION_ID.to_string()
}

/// Operation-specific inputs for a continuation summary request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContinuationSummaryRequest {
    // owned: pre-feature rows had no operation_id; a stable legacy sentinel lets
    // recovered rows deserialize and participate in stale-event absorption.
    #[serde(default = "default_continuation_operation_id")]
    pub operation_id: String,
    pub rejected_tool_calls: Vec<ToolCall>,
    // owned: pre-feature recovery rows had no attempt; the initial attempt is correct.
    #[serde(default = "first_continuation_attempt")]
    pub attempt: u32,
}

/// A recoverable continuation failure that can be retried by the user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecoverableContinuationFailure {
    pub request: ContinuationSummaryRequest,
    pub error_kind: ErrorKind,
    pub message: String,
}

/// LLM operation suspended while an external recovery mechanism runs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecoveryResumeTarget {
    ConversationTurn,
    ContinuationSummary { request: ContinuationSummaryRequest },
    ServerOverloadRetry { retry: ServerOverloadRetry },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverloadRetryGuidance {
    WithinLimit(Duration),
    ExceedsLimit(Duration),
}

impl OverloadRetryGuidance {
    #[must_use]
    pub fn duration(self) -> Duration {
        match self {
            Self::WithinLimit(duration) | Self::ExceedsLimit(duration) => duration,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerOverloadTarget {
    Ordinary,
    Continuation {
        operation_id: String,
        rejected_tool_calls: Vec<ToolCall>,
    },
}

impl ServerOverloadTarget {
    #[must_use]
    pub fn continuation_request(&self, attempt: u32) -> Option<ContinuationSummaryRequest> {
        match self {
            Self::Ordinary => None,
            Self::Continuation {
                operation_id,
                rejected_tool_calls,
            } => Some(Self::continuation_request_from_parts(
                operation_id,
                rejected_tool_calls,
                attempt,
            )),
        }
    }

    #[must_use]
    pub fn continuation_request_from_parts(
        operation_id: &str,
        rejected_tool_calls: &[ToolCall],
        attempt: u32,
    ) -> ContinuationSummaryRequest {
        ContinuationSummaryRequest {
            operation_id: operation_id.to_owned(),
            rejected_tool_calls: rejected_tool_calls.to_vec(),
            attempt,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerOverloadPhase {
    Waiting { retry_at: DateTime<Utc> },
    InFlight,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerOverloadRetry {
    pub target: ServerOverloadTarget,
    pub phase: ServerOverloadPhase,
    pub attempt: u32,
    pub started_at: DateTime<Utc>,
    pub deadline_at: DateTime<Utc>,
    pub logical_request_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ForcedToolRetirement {
    #[default]
    NotObserved,
    Observed,
}

macro_rules! conv_state_kinds {
    ($($kind:ident => $tag:literal,)+) => {
        /// The `type` tag of a [`ConvState`], as clients receive it.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ts_rs::TS)]
        #[serde(rename_all = "snake_case")]
        #[ts(export, export_to = "../../../ui/src/generated/")]
        pub enum ConvStateKind {
            $($kind,)+
        }

        impl ConvStateKind {
            pub const ALL: &'static [Self] = &[$(Self::$kind,)+];

            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$kind => $tag,)+
                }
            }
        }
    };
}

conv_state_kinds! {
    Idle => "idle",
    LlmRequesting => "llm_requesting",
    ServerOverloadRetrying => "server_overload_retrying",
    ToolExecuting => "tool_executing",
    CancellingTool => "cancelling_tool",
    AwaitingSubAgents => "awaiting_sub_agents",
    CancellingSubAgents => "cancelling_sub_agents",
    Error => "error",
    AwaitingContinuation => "awaiting_continuation",
    RecoverableContinuationFailure => "recoverable_continuation_failure",
    AwaitingRecovery => "awaiting_recovery",
    AwaitingTaskApproval => "awaiting_task_approval",
    AwaitingUserResponse => "awaiting_user_response",
    ContextExhausted => "context_exhausted",
    HandedOff => "handed_off",
    Terminal => "terminal",
    Completed => "completed",
    Failed => "failed",
    Provisioning => "provisioning",
    CreationFailed => "creation_failed",
    CreationCancelled => "creation_cancelled",
    SeededLlmRequesting => "seeded_llm_requesting",
}

impl ConvState {
    /// Sub-agents this conversation is still waiting on.
    #[must_use]
    pub fn pending_sub_agents(&self) -> &[PendingSubAgent] {
        match self {
            Self::ToolExecuting {
                pending_sub_agents, ..
            }
            | Self::CancellingTool {
                pending_sub_agents, ..
            } => pending_sub_agents,
            Self::AwaitingSubAgents { pending, .. } | Self::CancellingSubAgents { pending, .. } => {
                pending
            }
            Self::Idle
            | Self::LlmRequesting { .. }
            | Self::ServerOverloadRetrying { .. }
            | Self::SeededLlmRequesting { .. }
            | Self::Provisioning { .. }
            | Self::CreationCancelled { .. }
            | Self::Completed { .. }
            | Self::Failed { .. }
            | Self::CreationFailed { .. }
            | Self::Error { .. }
            | Self::AwaitingRecovery { .. }
            | Self::AwaitingContinuation { .. }
            | Self::RecoverableContinuationFailure { .. }
            | Self::AwaitingTaskApproval { .. }
            | Self::AwaitingUserResponse { .. }
            | Self::ContextExhausted { .. }
            | Self::HandedOff { .. }
            | Self::Terminal => &[],
        }
    }

    #[must_use]
    pub const fn kind(&self) -> ConvStateKind {
        match self {
            Self::Idle => ConvStateKind::Idle,
            Self::LlmRequesting { .. } => ConvStateKind::LlmRequesting,
            Self::ServerOverloadRetrying { .. } => ConvStateKind::ServerOverloadRetrying,
            Self::ToolExecuting { .. } => ConvStateKind::ToolExecuting,
            Self::CancellingTool { .. } => ConvStateKind::CancellingTool,
            Self::AwaitingSubAgents { .. } => ConvStateKind::AwaitingSubAgents,
            Self::CancellingSubAgents { .. } => ConvStateKind::CancellingSubAgents,
            Self::Error { .. } => ConvStateKind::Error,
            Self::AwaitingContinuation { .. } => ConvStateKind::AwaitingContinuation,
            Self::RecoverableContinuationFailure { .. } => {
                ConvStateKind::RecoverableContinuationFailure
            }
            Self::AwaitingRecovery { .. } => ConvStateKind::AwaitingRecovery,
            Self::AwaitingTaskApproval { .. } => ConvStateKind::AwaitingTaskApproval,
            Self::AwaitingUserResponse { .. } => ConvStateKind::AwaitingUserResponse,
            Self::ContextExhausted { .. } => ConvStateKind::ContextExhausted,
            Self::HandedOff { .. } => ConvStateKind::HandedOff,
            Self::Terminal => ConvStateKind::Terminal,
            Self::Completed { .. } => ConvStateKind::Completed,
            Self::Failed { .. } => ConvStateKind::Failed,
            Self::Provisioning { .. } => ConvStateKind::Provisioning,
            Self::CreationFailed { .. } => ConvStateKind::CreationFailed,
            Self::CreationCancelled { .. } => ConvStateKind::CreationCancelled,
            Self::SeededLlmRequesting { .. } => ConvStateKind::SeededLlmRequesting,
        }
    }
}

/// Conversation state
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(Default)]
pub enum ConvState {
    /// Ready for user input, no pending operations
    #[default]
    Idle,

    /// LLM request in flight, with retry tracking
    LlmRequesting {
        attempt: u32,
    },

    ServerOverloadRetrying {
        retry: ServerOverloadRetry,
    },

    /// Fresh handoff successor whose approved-plan seed is already durable.
    /// Runtime resume treats this as `LlmRequesting` so the first request can
    /// be replayed after a crash without reinserting or reconstructing the seed.
    SeededLlmRequesting {
        seed_message_id: String,
        attempt: u32,
    },

    /// Conversation shell accepted; asynchronous creation work is still provisioning.
    Provisioning {
        job_id: String,
        phase: ConversationCreationPhase,
    },

    /// Creation was cancelled; original intent remains available for restart.
    CreationCancelled {
        job_id: String,
    },

    /// Executing tools serially.
    /// The assistant message is held here (NOT yet persisted) — persistence is atomic
    /// at the end of the tool round via `CheckpointData::ToolRound` (REQ-BED-007).
    ///
    /// Fields are strict-deserialized (no `serde(default)`): `reset_all_to_idle`
    /// resets this transient state to `Idle` on startup before any row is read,
    /// so a cross-version row missing a field is never observed by a recovered
    /// conversation — a missing field instead signals corruption and must fail
    /// loudly rather than default silently (task 13014).
    ToolExecuting {
        /// Representative unresolved call.
        current_tool: ToolCall,
        /// Other unresolved calls in source order.
        remaining_tools: Vec<ToolCall>,
        /// Completed tool results — single source of truth (FM-4 Prevention).
        /// No parallel `persisted_tool_ids` tracking set.
        completed_results: Vec<ToolRoundResult>,
        /// Sub-agents spawned during this tool execution phase
        pending_sub_agents: Vec<PendingSubAgent>,
        /// Assistant message held until all tools complete (not yet persisted)
        assistant_message: AssistantMessage,
    },

    /// User requested cancellation of tool execution, waiting for abort confirmation.
    /// Carries the assistant message and completed results so the checkpoint can
    /// be persisted atomically on abort.
    CancellingTool {
        /// Representative unresolved cancellation receipt.
        tool_use_id: String,
        // owned: pre-cause rows were created only by user cancellation.
        #[serde(default)]
        cause: crate::domain::sm_event::CancelCause,
        /// Other unresolved cancellation receipts.
        skipped_tools: Vec<ToolCall>,
        /// Tool results completed before cancellation
        completed_results: Vec<ToolRoundResult>,
        /// Assistant message held for atomic persistence
        assistant_message: AssistantMessage,
        /// Sub-agents spawned earlier in this tool round, awaiting cancellation.
        /// Empty when no `spawn_agents` ran before the cancel.
        pending_sub_agents: Vec<PendingSubAgent>,
    },

    /// Waiting for sub-agents to complete.
    ///
    /// Strict-deserialized — see `ToolExecuting` (task 13014).
    AwaitingSubAgents {
        /// Sub-agents still running (id + task co-located)
        pending: Vec<PendingSubAgent>,
        completed_results: Vec<SubAgentResult>,
        /// `tool_use_id` of the `spawn_agents` call (to update `display_data` when done)
        spawn_tool_id: Option<String>,
    },

    /// User requested cancellation while waiting for sub-agents.
    ///
    /// Strict-deserialized — see `ToolExecuting` (task 13014).
    CancellingSubAgents {
        /// Sub-agents still running (id + task co-located)
        pending: Vec<PendingSubAgent>,
        completed_results: Vec<SubAgentResult>,
        /// Why teardown was initiated — maps the recorded outcome of draining
        /// sub-agents (task 61004). Transient/owned: this state is reset to Idle
        /// on startup, so it is strict-deserialized like its siblings (no
        /// `serde(default)`), and no migration is owed.
        cause: crate::domain::sm_event::CancelCause,
        /// `tool_use_id` of the originating `spawn_agents` call, when teardown
        /// began from `AwaitingSubAgents`. `None` for the `CancellingTool`-origin
        /// path; its results use a standalone summary instead of a tool result.
        /// Transient/owned like `cause`.
        spawn_tool_id: Option<String>,
        // owned: pre-feature rows recorded no forced-retirement fact. Startup
        // reconciliation decodes them before phase reset; NotObserved is correct,
        // no migration owed.
        #[serde(default)]
        forced_tool_retirement: ForcedToolRetirement,
    },

    /// Sub-agent completed successfully (terminal state, sub-agent only)
    Completed {
        result: String,
    },

    /// Sub-agent failed (terminal state, sub-agent only)
    Failed {
        error: String,
        error_kind: ErrorKind,
    },

    /// Asynchronous conversation creation failed after the shell was accepted.
    CreationFailed {
        job_id: String,
        error: String,
        error_kind: ErrorKind,
    },

    /// Error occurred - UI displays this state directly
    Error {
        message: String,
        error_kind: ErrorKind,
        /// Upstream quota-window reset time, when known. Populated only for an
        /// `error_kind == UsageLimitReached` whose 429 carried a `resets_at`;
        /// the auto-clear sweep returns the conversation to Idle once this
        /// instant has passed. `None` for every other error.
        // owned: pre-feature error rows had no reset time; None is correct,
        // no migration owed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets_at: Option<chrono::DateTime<chrono::Utc>>,
    },

    /// Recovery mechanism active — waiting for external resolution (REQ-BED-030).
    /// Distinct from `Error`: something is in flight to fix the problem.
    AwaitingRecovery {
        message: String,
        error_kind: ErrorKind,
        recovery_kind: RecoveryKind,
        resume: RecoveryResumeTarget,
    },

    /// Awaiting continuation summary from LLM (tool-less request in flight)
    AwaitingContinuation {
        #[serde(flatten)]
        request: ContinuationSummaryRequest,
    },

    /// Continuation summary request failed in a user-retryable way.
    RecoverableContinuationFailure {
        failure: RecoverableContinuationFailure,
    },

    /// Awaiting user approval of a proposed task plan (REQ-BED-028).
    ///
    /// `task_file` is the canonical source — the path (relative to the
    /// conversation cwd) to a file under `tasks/`. The other fields are a
    /// snapshot derived from that file at the moment `propose_task` was
    /// called and exist for UI display only; the executor re-reads
    /// `task_file` on approval.
    ///
    /// `serde(default)` on `task_file` is a rollout shim for pre-1.0
    /// conversations persisted before this field existed. Such rows
    /// deserialise with an empty `task_file`, which the executor surfaces
    /// as a clear "reject and re-propose" error rather than silently
    /// resetting the conversation to `Idle`.
    AwaitingTaskApproval {
        #[serde(default)]
        task_file: String,
        title: String,
        priority: crate::task_source::Priority,
        plan: String,
        // owned: pre-capture pending rows have no occurrence; absence is ineligible for native approval.
        #[serde(default)]
        reviewed_proposal: Option<crate::domain::task_approval::ReviewedProposal>,
    },

    /// Awaiting user answers to clarifying questions (REQ-AUQ-001).
    /// `ask_user_question` must be the sole tool in a response, so there are
    /// no remaining tools or persisted tool IDs to carry.
    AwaitingUserResponse {
        questions: Vec<UserQuestion>,
        tool_use_id: String,
        // owned: a wait created before ask identities were recorded has none;
        // absence is true, and the reader resolves it from the transcript.
        #[serde(default)]
        ask_message_id: Option<String>,
        // owned: pre-identity pending waits deserialize into legacy authority; current code cannot construct it.
        #[serde(
            default = "legacy_question_request_authority",
            rename = "request_id",
            skip_serializing_if = "QuestionRequestAuthority::is_legacy"
        )]
        request_authority: QuestionRequestAuthority,
    },

    /// Context window exhausted - conversation is read-only
    ContextExhausted {
        /// The continuation summary
        summary: String,
    },

    /// This conversation handed live work to a successor conversation.
    HandedOff {
        successor_conv_id: String,
    },

    /// Task lifecycle completed or abandoned — conversation is permanently read-only.
    /// Rejects all events. Preserved on server restart (not reset to Idle).
    Terminal,
}

// ============================================================================
// Split State Types — CoreState, ParentState, SubAgentState
//
// CoreState holds behavior shared between parent and sub-agent conversations.
// ParentState wraps CoreState and adds parent-only variants.
// SubAgentState wraps CoreState and adds sub-agent-only variants.
//
// ConvState remains as the DB serialization format. From/TryFrom conversions
// bridge the split types to/from the flat ConvState.
// ============================================================================

/// Shared state variants common to both parent and sub-agent conversations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // Wrapping in Box would add indirection for marginal gain
pub enum CoreState {
    #[default]
    Idle,
    LlmRequesting {
        attempt: u32,
    },
    ServerOverloadRetrying {
        retry: ServerOverloadRetry,
    },
    ToolExecuting {
        current_tool: ToolCall,
        remaining_tools: Vec<ToolCall>,
        completed_results: Vec<ToolRoundResult>,
        pending_sub_agents: Vec<PendingSubAgent>,
        assistant_message: AssistantMessage,
    },
    CancellingTool {
        tool_use_id: String,
        cause: crate::domain::sm_event::CancelCause,
        skipped_tools: Vec<ToolCall>,
        completed_results: Vec<ToolRoundResult>,
        assistant_message: AssistantMessage,
        pending_sub_agents: Vec<PendingSubAgent>,
    },
    AwaitingSubAgents {
        pending: Vec<PendingSubAgent>,
        completed_results: Vec<SubAgentResult>,
        spawn_tool_id: Option<String>,
    },
    CancellingSubAgents {
        pending: Vec<PendingSubAgent>,
        completed_results: Vec<SubAgentResult>,
        /// Why teardown was initiated — see `ConvState::CancellingSubAgents`.
        cause: crate::domain::sm_event::CancelCause,
        /// See `ConvState::CancellingSubAgents::spawn_tool_id`.
        spawn_tool_id: Option<String>,
        // owned: same pre-feature absence as ConvState::CancellingSubAgents.
        #[serde(default)]
        forced_tool_retirement: ForcedToolRetirement,
    },
    Error {
        message: String,
        error_kind: ErrorKind,
        /// See `ConvState::Error::resets_at`. Threaded through the
        /// Core↔Conv mappings so the persisted state carries the
        /// usage-limit reset time the auto-clear sweep reads.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets_at: Option<chrono::DateTime<chrono::Utc>>,
    },
    AwaitingContinuation {
        request: ContinuationSummaryRequest,
    },
    RecoverableContinuationFailure {
        failure: RecoverableContinuationFailure,
    },
}

/// Parent conversation state. Wraps `CoreState` for shared behavior and adds
/// parent-only variants that are structurally excluded from sub-agent transitions.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // Core variant is large but dominant path
pub enum ParentState {
    Core(CoreState),
    AwaitingRecovery {
        message: String,
        error_kind: ErrorKind,
        recovery_kind: RecoveryKind,
        resume: RecoveryResumeTarget,
    },
    AwaitingTaskApproval {
        task_file: String,
        title: String,
        priority: crate::task_source::Priority,
        plan: String,
        reviewed_proposal: Option<crate::domain::task_approval::ReviewedProposal>,
    },
    AwaitingUserResponse {
        questions: Vec<UserQuestion>,
        tool_use_id: String,
        ask_message_id: Option<String>,
        request_authority: QuestionRequestAuthority,
    },
    ContextExhausted {
        summary: String,
    },
    HandedOff {
        successor_conv_id: String,
    },
    Terminal,
}

/// Sub-agent conversation state. Wraps `CoreState` for shared behavior and adds
/// sub-agent-only terminal variants that are structurally excluded from parent transitions.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)] // Core variant is large but dominant path
pub enum SubAgentState {
    Core(CoreState),
    Completed {
        result: String,
    },
    Failed {
        error: String,
        error_kind: ErrorKind,
    },
    /// Waiting for the credential source to finish recovering, then re-issuing
    /// the pending request. A sub-agent resumes only its own turn, so the
    /// resume target and recovery kind are fixed rather than carried.
    AwaitingRecovery {
        message: String,
        error_kind: ErrorKind,
    },
}

// ============================================================================
// From/TryFrom: ConvState <-> ParentState / SubAgentState
// ============================================================================

impl From<ParentState> for ConvState {
    fn from(ps: ParentState) -> Self {
        match ps {
            ParentState::Core(core) => core.into(),
            ParentState::AwaitingRecovery {
                message,
                error_kind,
                recovery_kind,
                resume,
            } => ConvState::AwaitingRecovery {
                message,
                error_kind,
                recovery_kind,
                resume,
            },
            ParentState::AwaitingTaskApproval {
                task_file,
                title,
                priority,
                plan,
                reviewed_proposal,
            } => ConvState::AwaitingTaskApproval {
                task_file,
                title,
                priority,
                plan,
                reviewed_proposal,
            },
            ParentState::AwaitingUserResponse {
                questions,
                tool_use_id,
                ask_message_id,
                request_authority,
            } => ConvState::AwaitingUserResponse {
                questions,
                tool_use_id,
                ask_message_id,
                request_authority,
            },
            ParentState::ContextExhausted { summary } => ConvState::ContextExhausted { summary },
            ParentState::HandedOff { successor_conv_id } => {
                ConvState::HandedOff { successor_conv_id }
            }
            ParentState::Terminal => ConvState::Terminal,
        }
    }
}

impl From<SubAgentState> for ConvState {
    fn from(ss: SubAgentState) -> Self {
        match ss {
            SubAgentState::Core(core) => core.into(),
            SubAgentState::Completed { result } => ConvState::Completed { result },
            SubAgentState::Failed { error, error_kind } => ConvState::Failed { error, error_kind },
            SubAgentState::AwaitingRecovery {
                message,
                error_kind,
            } => ConvState::AwaitingRecovery {
                message,
                error_kind,
                recovery_kind: RecoveryKind::Credential,
                resume: RecoveryResumeTarget::ConversationTurn,
            },
        }
    }
}

impl From<CoreState> for ConvState {
    fn from(cs: CoreState) -> Self {
        match cs {
            CoreState::Idle => ConvState::Idle,
            CoreState::LlmRequesting { attempt } => ConvState::LlmRequesting { attempt },
            CoreState::ServerOverloadRetrying { retry } => {
                ConvState::ServerOverloadRetrying { retry }
            }
            CoreState::ToolExecuting {
                current_tool,
                remaining_tools,
                completed_results,
                pending_sub_agents,
                assistant_message,
            } => ConvState::ToolExecuting {
                current_tool,
                remaining_tools,
                completed_results,
                pending_sub_agents,
                assistant_message,
            },
            CoreState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            } => ConvState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            },
            CoreState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            } => ConvState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            },
            CoreState::CancellingSubAgents {
                pending,
                completed_results,
                cause,
                spawn_tool_id,
                forced_tool_retirement,
            } => ConvState::CancellingSubAgents {
                pending,
                completed_results,
                cause,
                spawn_tool_id,
                forced_tool_retirement,
            },
            CoreState::Error {
                message,
                error_kind,
                resets_at,
            } => ConvState::Error {
                message,
                error_kind,
                resets_at,
            },
            CoreState::AwaitingContinuation { request } => {
                ConvState::AwaitingContinuation { request }
            }
            CoreState::RecoverableContinuationFailure { failure } => {
                ConvState::RecoverableContinuationFailure { failure }
            }
        }
    }
}

/// Error returned when a `ConvState` cannot be converted to the requested split type.
#[derive(Debug, Clone)]
pub struct StateConversionError {
    pub from_variant: &'static str,
    pub target_type: &'static str,
}

impl std::fmt::Display for StateConversionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot convert ConvState::{} to {}",
            self.from_variant, self.target_type
        )
    }
}

impl std::error::Error for StateConversionError {}

impl TryFrom<ConvState> for ParentState {
    type Error = StateConversionError;

    #[allow(clippy::too_many_lines)]
    fn try_from(cs: ConvState) -> Result<Self, Self::Error> {
        match cs {
            // Core states
            ConvState::Idle => Ok(ParentState::Core(CoreState::Idle)),
            ConvState::LlmRequesting { attempt }
            | ConvState::SeededLlmRequesting { attempt, .. } => {
                Ok(ParentState::Core(CoreState::LlmRequesting { attempt }))
            }
            ConvState::ServerOverloadRetrying { retry } => {
                Ok(ParentState::Core(CoreState::ServerOverloadRetrying {
                    retry,
                }))
            }
            ConvState::ToolExecuting {
                current_tool,
                remaining_tools,
                completed_results,
                pending_sub_agents,
                assistant_message,
            } => Ok(ParentState::Core(CoreState::ToolExecuting {
                current_tool,
                remaining_tools,
                completed_results,
                pending_sub_agents,
                assistant_message,
            })),
            ConvState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            } => Ok(ParentState::Core(CoreState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            })),
            ConvState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            } => Ok(ParentState::Core(CoreState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            })),
            ConvState::CancellingSubAgents {
                pending,
                completed_results,
                cause,
                spawn_tool_id,
                forced_tool_retirement,
            } => Ok(ParentState::Core(CoreState::CancellingSubAgents {
                pending,
                completed_results,
                cause,
                spawn_tool_id,
                forced_tool_retirement,
            })),
            ConvState::Error {
                message,
                error_kind,
                resets_at,
            } => Ok(ParentState::Core(CoreState::Error {
                message,
                error_kind,
                resets_at,
            })),
            ConvState::AwaitingContinuation { request } => {
                Ok(ParentState::Core(CoreState::AwaitingContinuation {
                    request,
                }))
            }
            ConvState::RecoverableContinuationFailure { failure } => Ok(ParentState::Core(
                CoreState::RecoverableContinuationFailure { failure },
            )),
            // Parent-only states
            ConvState::AwaitingRecovery {
                message,
                error_kind,
                recovery_kind,
                resume,
            } => Ok(ParentState::AwaitingRecovery {
                message,
                error_kind,
                recovery_kind,
                resume,
            }),
            ConvState::AwaitingTaskApproval {
                task_file,
                title,
                priority,
                plan,
                reviewed_proposal,
            } => Ok(ParentState::AwaitingTaskApproval {
                task_file,
                title,
                priority,
                plan,
                reviewed_proposal,
            }),
            ConvState::AwaitingUserResponse {
                questions,
                tool_use_id,
                ask_message_id,
                request_authority,
            } => Ok(ParentState::AwaitingUserResponse {
                questions,
                tool_use_id,
                ask_message_id,
                request_authority,
            }),
            ConvState::ContextExhausted { summary } => {
                Ok(ParentState::ContextExhausted { summary })
            }
            ConvState::HandedOff { successor_conv_id } => {
                Ok(ParentState::HandedOff { successor_conv_id })
            }
            ConvState::Terminal => Ok(ParentState::Terminal),
            // Sub-agent-only states are invalid for parent
            ConvState::Completed { .. }
            | ConvState::Failed { .. }
            | ConvState::Provisioning { .. }
            | ConvState::CreationFailed { .. }
            | ConvState::CreationCancelled { .. } => Err(StateConversionError {
                from_variant: cs.variant_name(),
                target_type: "ParentState",
            }),
        }
    }
}

impl TryFrom<ConvState> for SubAgentState {
    type Error = StateConversionError;

    #[allow(clippy::too_many_lines)] // one arm per ConvState variant
    fn try_from(cs: ConvState) -> Result<Self, Self::Error> {
        match cs {
            // Core states
            ConvState::Idle => Ok(SubAgentState::Core(CoreState::Idle)),
            ConvState::LlmRequesting { attempt }
            | ConvState::SeededLlmRequesting { attempt, .. } => {
                Ok(SubAgentState::Core(CoreState::LlmRequesting { attempt }))
            }
            ConvState::ServerOverloadRetrying { retry } => {
                Ok(SubAgentState::Core(CoreState::ServerOverloadRetrying {
                    retry,
                }))
            }
            ConvState::ToolExecuting {
                current_tool,
                remaining_tools,
                completed_results,
                pending_sub_agents,
                assistant_message,
            } => Ok(SubAgentState::Core(CoreState::ToolExecuting {
                current_tool,
                remaining_tools,
                completed_results,
                pending_sub_agents,
                assistant_message,
            })),
            ConvState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            } => Ok(SubAgentState::Core(CoreState::CancellingTool {
                tool_use_id,
                cause,
                skipped_tools,
                completed_results,
                assistant_message,
                pending_sub_agents,
            })),
            ConvState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            } => Ok(SubAgentState::Core(CoreState::AwaitingSubAgents {
                pending,
                completed_results,
                spawn_tool_id,
            })),
            ConvState::CancellingSubAgents {
                pending,
                completed_results,
                cause,
                spawn_tool_id,
                forced_tool_retirement,
            } => Ok(SubAgentState::Core(CoreState::CancellingSubAgents {
                pending,
                completed_results,
                cause,
                spawn_tool_id,
                forced_tool_retirement,
            })),
            ConvState::Error {
                message,
                error_kind,
                resets_at,
            } => Ok(SubAgentState::Core(CoreState::Error {
                message,
                error_kind,
                resets_at,
            })),
            ConvState::AwaitingContinuation { request } => {
                Ok(SubAgentState::Core(CoreState::AwaitingContinuation {
                    request,
                }))
            }
            ConvState::RecoverableContinuationFailure { failure } => Ok(SubAgentState::Core(
                CoreState::RecoverableContinuationFailure { failure },
            )),
            // Sub-agent-only states
            ConvState::Completed { result } => Ok(SubAgentState::Completed { result }),
            ConvState::Failed { error, error_kind } => {
                Ok(SubAgentState::Failed { error, error_kind })
            }
            ConvState::AwaitingRecovery {
                message,
                error_kind,
                recovery_kind: RecoveryKind::Credential,
                resume: RecoveryResumeTarget::ConversationTurn,
            } => Ok(SubAgentState::AwaitingRecovery {
                message,
                error_kind,
            }),
            // Parent-only states are invalid for sub-agent. A recovery that
            // resumes anything but the conversation turn belongs to a parent.
            ConvState::Provisioning { .. }
            | ConvState::CreationFailed { .. }
            | ConvState::CreationCancelled { .. }
            | ConvState::AwaitingRecovery { .. }
            | ConvState::AwaitingTaskApproval { .. }
            | ConvState::AwaitingUserResponse { .. }
            | ConvState::ContextExhausted { .. }
            | ConvState::HandedOff { .. }
            | ConvState::Terminal => Err(StateConversionError {
                from_variant: cs.variant_name(),
                target_type: "SubAgentState",
            }),
        }
    }
}

impl CoreState {
    /// Stable variant name (mirrors `ConvState::variant_name`)
    #[must_use]
    pub fn variant_name(&self) -> &'static str {
        match self {
            CoreState::Idle => "Idle",
            CoreState::LlmRequesting { .. } => "LlmRequesting",
            CoreState::ServerOverloadRetrying { .. } => "ServerOverloadRetrying",
            CoreState::ToolExecuting { .. } => "ToolExecuting",
            CoreState::CancellingTool { .. } => "CancellingTool",
            CoreState::AwaitingSubAgents { .. } => "AwaitingSubAgents",
            CoreState::CancellingSubAgents { .. } => "CancellingSubAgents",
            CoreState::Error { .. } => "Error",
            CoreState::AwaitingContinuation { .. } => "AwaitingContinuation",
            CoreState::RecoverableContinuationFailure { .. } => "RecoverableContinuationFailure",
        }
    }
}

impl ParentState {
    /// Stable variant name
    #[must_use]
    pub fn variant_name(&self) -> &'static str {
        match self {
            ParentState::Core(c) => c.variant_name(),
            ParentState::AwaitingRecovery { .. } => "AwaitingRecovery",
            ParentState::AwaitingTaskApproval { .. } => "AwaitingTaskApproval",
            ParentState::AwaitingUserResponse { .. } => "AwaitingUserResponse",
            ParentState::ContextExhausted { .. } => "ContextExhausted",
            ParentState::HandedOff { .. } => "HandedOff",
            ParentState::Terminal => "Terminal",
        }
    }

    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ParentState::ContextExhausted { .. }
                | ParentState::HandedOff { .. }
                | ParentState::Terminal
        )
    }
}

impl SubAgentState {
    /// Stable variant name
    #[allow(dead_code)] // Will be used when callers migrate to split types
    #[must_use]
    pub fn variant_name(&self) -> &'static str {
        match self {
            SubAgentState::Core(c) => c.variant_name(),
            SubAgentState::Completed { .. } => "Completed",
            SubAgentState::Failed { .. } => "Failed",
            SubAgentState::AwaitingRecovery { .. } => "AwaitingRecovery",
        }
    }

    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            SubAgentState::Completed { .. } | SubAgentState::Failed { .. }
        )
    }

    /// Get reference to core state if this is a Core variant
    #[allow(dead_code)] // Will be used when callers migrate to split types
    #[must_use]
    pub fn as_core(&self) -> Option<&CoreState> {
        match self {
            SubAgentState::Core(c) => Some(c),
            SubAgentState::Completed { .. }
            | SubAgentState::Failed { .. }
            | SubAgentState::AwaitingRecovery { .. } => None,
        }
    }
}

/// Outcome of user's decision on a proposed task plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskApprovalOutcome {
    Approved {
        #[serde(default)]
        handoff: TaskApprovalHandoff,
    },
    Rejected,
    FeedbackProvided {
        annotations: String,
    },
    /// A Coordinator's decision, guarded by the proposal occurrence it inspected.
    Delegated(crate::domain::task_approval::DelegatedTaskDecision),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskApprovalHandoff {
    #[default]
    ContinueInCurrentConversation,
    CompactAndContinue,
}

/// Semantic state category for UI display.
///
/// Single source of truth for how conversation states map to visual indicators.
/// The API serializes this so the UI never re-derives state categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayState {
    /// Ready for user input (green dot, static)
    Idle,
    /// Agent is processing (yellow dot, pulsing)
    Working,
    /// Retryable error occurred (red dot)
    Error,
    /// Conversation cannot continue — context exhausted, completed, or failed (gray dot, static)
    Terminal,
    /// Awaiting user action on a proposed task plan (REQ-BED-028)
    AwaitingApproval,
}

/// Executor lifecycle signal — forces explicit handling of terminal states (FM-5 prevention).
///
/// The executor loop checks this after every transition. `Terminal` means the loop
/// must exit — no reliance on channel-drop semantics.
#[derive(Debug, Clone, PartialEq)]
pub enum StepResult {
    Continue,
    Terminal(TerminalOutcome),
}

/// Why the executor is exiting.
#[derive(Debug, Clone, PartialEq)]
pub enum TerminalOutcome {
    /// Sub-agent completed successfully
    Completed(String),
    /// Sub-agent or conversation failed
    Failed(String, ErrorKind),
    /// Context window exhausted — conversation is read-only
    ContextExhausted { summary: String },
    /// Task lifecycle ended (complete or abandon) — conversation is permanently read-only
    TaskResolved,
}

impl ConvState {
    /// Check if this is a terminal state — cannot transition out.
    /// `Completed`/`Failed` are sub-agent specific; `Terminal` is the
    /// user-facing lifecycle end state (complete/abandon).
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ConvState::Completed { .. }
                | ConvState::Failed { .. }
                | ConvState::ContextExhausted { .. }
                | ConvState::HandedOff { .. }
                | ConvState::CreationFailed { .. }
                | ConvState::CreationCancelled { .. }
                | ConvState::Terminal
        )
    }

    /// Mirror of the Allium-defined `is_busy` derivation in
    /// `specs/bedrock/bedrock.allium`:
    ///
    /// > `is_busy: core_status in { llm_requesting, server_overload_retrying,
    /// >                            executing_tools, awaiting_sub_agents, cancelling_tool,
    /// >                            cancelling_sub_agents }`
    ///
    /// Used by REQ-BED-032's `RejectHardDeleteWhileBusy` rule. The
    /// hard-delete cascade refuses to fire while busy because the cleanup
    /// would race the in-flight tool execution's own teardown.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            ConvState::LlmRequesting { .. }
                | ConvState::ServerOverloadRetrying { .. }
                | ConvState::SeededLlmRequesting { .. }
                | ConvState::Provisioning { .. }
                | ConvState::ToolExecuting { .. }
                | ConvState::CancellingTool { .. }
                | ConvState::AwaitingSubAgents { .. }
                | ConvState::CancellingSubAgents { .. }
        )
    }

    /// True when `UserCancel` is a supported user action for this state.
    #[must_use]
    pub fn allows_user_cancel(&self) -> bool {
        matches!(
            self,
            ConvState::LlmRequesting { .. }
                | ConvState::ServerOverloadRetrying { .. }
                | ConvState::SeededLlmRequesting { .. }
                | ConvState::ToolExecuting { .. }
                | ConvState::AwaitingSubAgents { .. }
                | ConvState::AwaitingTaskApproval { .. }
                | ConvState::AwaitingRecovery { .. }
        )
    }

    /// True only for settled states with nothing in flight that a model swap
    /// would race. Error-state recovery ("pick another model") is specified by
    /// REQ-LLM-006; continuation failures also permit choosing another model
    /// before explicitly retrying the retained operation.
    #[must_use]
    pub fn allows_model_change(&self) -> bool {
        matches!(
            self,
            ConvState::Idle
                | ConvState::Error { .. }
                | ConvState::RecoverableContinuationFailure { .. }
        )
    }

    #[must_use]
    pub fn allows_terminal_action(&self) -> bool {
        matches!(
            self,
            ConvState::Idle
                | ConvState::Error { .. }
                | ConvState::RecoverableContinuationFailure { .. }
                | ConvState::ContextExhausted { .. }
        )
    }

    #[must_use]
    pub fn error_kind(&self) -> Option<&ErrorKind> {
        match self {
            Self::CreationFailed { error_kind, .. }
            | Self::Error { error_kind, .. }
            | Self::Failed { error_kind, .. }
            | Self::AwaitingRecovery { error_kind, .. } => Some(error_kind),
            Self::RecoverableContinuationFailure { failure } => Some(&failure.error_kind),
            Self::Idle
            | Self::LlmRequesting { .. }
            | Self::ServerOverloadRetrying { .. }
            | Self::SeededLlmRequesting { .. }
            | Self::Provisioning { .. }
            | Self::CreationCancelled { .. }
            | Self::ToolExecuting { .. }
            | Self::CancellingTool { .. }
            | Self::AwaitingSubAgents { .. }
            | Self::CancellingSubAgents { .. }
            | Self::Completed { .. }
            | Self::AwaitingContinuation { .. }
            | Self::AwaitingTaskApproval { .. }
            | Self::AwaitingUserResponse { .. }
            | Self::ContextExhausted { .. }
            | Self::HandedOff { .. }
            | Self::Terminal => None,
        }
    }

    /// Stable, payload-free name of this variant. Used by structured
    /// error types (e.g. `TransitionError::InvalidTransition`) and
    /// tracing so they can carry a state discriminator without the
    /// `Debug` format of the variant's payloads — task 24682 follow-up.
    /// This is the single source of truth; do not inline another
    /// `match self { ... => "Name" }` elsewhere.
    #[must_use]
    pub fn variant_name(&self) -> &'static str {
        match self {
            ConvState::Idle => "Idle",
            ConvState::LlmRequesting { .. } => "LlmRequesting",
            ConvState::ServerOverloadRetrying { .. } => "ServerOverloadRetrying",
            ConvState::SeededLlmRequesting { .. } => "SeededLlmRequesting",
            ConvState::Provisioning { .. } => "Provisioning",
            ConvState::CreationFailed { .. } => "CreationFailed",
            ConvState::CreationCancelled { .. } => "CreationCancelled",
            ConvState::ToolExecuting { .. } => "ToolExecuting",
            ConvState::CancellingTool { .. } => "CancellingTool",
            ConvState::AwaitingSubAgents { .. } => "AwaitingSubAgents",
            ConvState::CancellingSubAgents { .. } => "CancellingSubAgents",
            ConvState::Completed { .. } => "Completed",
            ConvState::Failed { .. } => "Failed",
            ConvState::Error { .. } => "Error",
            ConvState::AwaitingRecovery { .. } => "AwaitingRecovery",
            ConvState::AwaitingContinuation { .. } => "AwaitingContinuation",
            ConvState::RecoverableContinuationFailure { .. } => "RecoverableContinuationFailure",
            ConvState::ContextExhausted { .. } => "ContextExhausted",
            ConvState::HandedOff { .. } => "HandedOff",
            ConvState::AwaitingTaskApproval { .. } => "AwaitingTaskApproval",
            ConvState::AwaitingUserResponse { .. } => "AwaitingUserResponse",
            ConvState::Terminal => "Terminal",
        }
    }

    /// Structural terminal-state check for the executor loop.
    ///
    /// Returns `StepResult::Terminal` for states that cannot produce further transitions,
    /// forcing the executor to exit explicitly rather than relying on channel lifecycle.
    #[must_use]
    pub fn step_result(&self) -> StepResult {
        match self {
            ConvState::Completed { result } => {
                StepResult::Terminal(TerminalOutcome::Completed(result.clone()))
            }
            ConvState::Failed { error, error_kind }
            | ConvState::CreationFailed {
                error, error_kind, ..
            } => StepResult::Terminal(TerminalOutcome::Failed(error.clone(), error_kind.clone())),
            ConvState::ContextExhausted { summary, .. } => {
                StepResult::Terminal(TerminalOutcome::ContextExhausted {
                    summary: summary.clone(),
                })
            }
            ConvState::Terminal
            | ConvState::HandedOff { .. }
            | ConvState::CreationCancelled { .. } => {
                StepResult::Terminal(TerminalOutcome::TaskResolved)
            }
            ConvState::Idle
            | ConvState::LlmRequesting { .. }
            | ConvState::ServerOverloadRetrying { .. }
            | ConvState::SeededLlmRequesting { .. }
            | ConvState::Provisioning { .. }
            | ConvState::ToolExecuting { .. }
            | ConvState::CancellingTool { .. }
            | ConvState::AwaitingSubAgents { .. }
            | ConvState::CancellingSubAgents { .. }
            | ConvState::Error { .. }
            | ConvState::AwaitingRecovery { .. }
            | ConvState::AwaitingContinuation { .. }
            | ConvState::RecoverableContinuationFailure { .. }
            | ConvState::AwaitingTaskApproval { .. }
            | ConvState::AwaitingUserResponse { .. } => StepResult::Continue,
        }
    }

    /// Typed presentation mode for the frontend.
    ///
    /// Maps states to the 5 presentation variants the UI renders.
    /// Note: `ContextExhausted` always returns `"needs_action"` here.
    /// Callers that have a full `Conversation` and want the `"done"` variant
    /// for the case where `continued_in_conv_id.is_some()` must override this.
    #[must_use]
    pub fn presentation_mode(&self) -> &'static str {
        match self {
            ConvState::Idle => "idle",
            ConvState::CreationFailed { .. }
            | ConvState::Error { .. }
            | ConvState::RecoverableContinuationFailure { .. } => "error",
            ConvState::AwaitingTaskApproval { .. }
            | ConvState::AwaitingUserResponse { .. }
            | ConvState::ContextExhausted { .. } => "needs_action",
            ConvState::CreationCancelled { .. }
            | ConvState::HandedOff { .. }
            | ConvState::Terminal
            | ConvState::Completed { .. }
            | ConvState::Failed { .. } => "done",
            ConvState::LlmRequesting { .. }
            | ConvState::ServerOverloadRetrying { .. }
            | ConvState::SeededLlmRequesting { .. }
            | ConvState::Provisioning { .. }
            | ConvState::ToolExecuting { .. }
            | ConvState::CancellingTool { .. }
            | ConvState::AwaitingSubAgents { .. }
            | ConvState::CancellingSubAgents { .. }
            | ConvState::AwaitingRecovery { .. }
            | ConvState::AwaitingContinuation { .. } => "working",
        }
    }

    /// Semantic category for UI display. This is the single source of truth
    /// for mapping raw conversation states to visual indicators.
    #[must_use]
    pub fn display_state(&self) -> DisplayState {
        match self {
            ConvState::Idle => DisplayState::Idle,
            ConvState::CreationFailed { .. }
            | ConvState::Error { .. }
            | ConvState::RecoverableContinuationFailure { .. } => DisplayState::Error,
            ConvState::AwaitingTaskApproval { .. } | ConvState::AwaitingUserResponse { .. } => {
                DisplayState::AwaitingApproval
            }
            ConvState::CreationCancelled { .. }
            | ConvState::ContextExhausted { .. }
            | ConvState::HandedOff { .. }
            | ConvState::Completed { .. }
            | ConvState::Failed { .. }
            | ConvState::Terminal => DisplayState::Terminal,
            ConvState::LlmRequesting { .. }
            | ConvState::ServerOverloadRetrying { .. }
            | ConvState::SeededLlmRequesting { .. }
            | ConvState::Provisioning { .. }
            | ConvState::ToolExecuting { .. }
            | ConvState::CancellingTool { .. }
            | ConvState::AwaitingSubAgents { .. }
            | ConvState::CancellingSubAgents { .. }
            | ConvState::AwaitingRecovery { .. }
            | ConvState::AwaitingContinuation { .. } => DisplayState::Working,
        }
    }
}

// ============================================================================
// Sub-Agent Types
// ============================================================================

/// Mode for sub-agent execution (REQ-PROJ-008)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentMode {
    /// Read-only tools, cheaper model default (haiku)
    #[default]
    Explore,
    /// Full tool suite, inherits parent model
    Work,
}

/// Outcome of a sub-agent execution - pit of success design
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SubAgentOutcome {
    Success {
        result: String,
    },
    ImplicitCompletion {
        result: String,
    },
    BudgetExhausted {
        report: Option<String>,
    },
    Failure {
        error: String,
        error_kind: ErrorKind,
    },
    /// Sub-agent exceeded its time limit (REQ-SA-006)
    TimedOut,
}

/// A sub-agent that is still running.
///
/// Only ever held inside transient states (`ToolExecuting`, `CancellingTool`,
/// `AwaitingSubAgents`, `CancellingSubAgents`), all of which `reset_all_to_idle`
/// resets on startup — so `mode` is strict-deserialized with no `serde(default)`
/// (task 13014).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingSubAgent {
    pub agent_id: String,
    // owned: before continuation, the run identity also identified the transcript.
    // None retains that meaning for a child's initial run.
    #[serde(default)]
    pub child_id: Option<String>,
    pub task: String,
    pub mode: SubAgentMode,
}

/// Result from a completed sub-agent
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubAgentResult {
    pub agent_id: String,
    // owned: before continuation, the run identity also identified the transcript.
    // None retains that meaning for a child's initial run.
    #[serde(default)]
    pub child_id: Option<String>,
    pub task: String,
    pub outcome: SubAgentOutcome,
}

/// Specification for spawning a sub-agent (used in effects)
#[derive(Debug, Clone, PartialEq)]
pub struct SubAgentSpec {
    pub agent_id: String,
    pub task: String,
    pub environment: ConversationExecutionEnvironment,
    /// Mandatory timeout — caller must make a conscious decision (REQ-SA-006)
    pub timeout: Duration,
    /// Sub-agent execution mode (REQ-PROJ-008)
    pub mode: SubAgentMode,
    /// Resolved model ID for this sub-agent
    pub model_id: String,
    pub connection: String,
    pub effort: Option<crate::domain::llm_types::ModelEffort>,
    /// Maximum LLM turns before forced completion
    pub max_turns: u32,
    /// Named agent that produced this spec, if any (see `specs/agents/`).
    pub agent_name: Option<String>,
    /// Resolved agent persona; replaces the base preamble in the sub-agent's
    /// system prompt (REQ-AG-006). `None` for anonymous spawns.
    pub persona: Option<String>,
}

/// How a conversation handles approaching context limits
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextExhaustionBehavior {
    /// Normal conversations: trigger continuation at
    /// [`context_threshold_tokens`] (REQ-BED-019). `token_limit` is the
    /// operator's `[compaction]` value for the active route, if any.
    ThresholdBasedContinuation { token_limit: Option<usize> },
    /// Sub-agents: fail immediately (no continuation flow)
    IntentionallyUnhandled,
}

/// Used tokens at which a context counts as exhausted (REQ-BED-019): 90% of the
/// window, or the configured limit when that is lower.
#[must_use]
pub fn context_threshold_tokens(context_window: usize, token_limit: Option<usize>) -> usize {
    let default = context_window.saturating_mul(9) / 10;
    token_limit.map_or(default, |limit| limit.min(default))
}

/// Simplified mode identifier for state machine guards.
/// The full `ConvMode` (with branch names, worktree paths, etc.) is not needed --
/// only which category matters for transition-level defense.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeKind {
    Direct,
    Managed, // Explore or Work
    Branch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExploreBashCapability {
    Sandboxed,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConversationExecutionEnvironment {
    Filesystem { working_dir: PathBuf },
    NoFilesystem,
}

impl ConversationExecutionEnvironment {
    #[must_use]
    pub fn working_dir(&self) -> Option<&std::path::Path> {
        match self {
            Self::Filesystem { working_dir } => Some(working_dir),
            Self::NoFilesystem => None,
        }
    }
}

/// Prompt and tool authority, distinct from the persisted coordinator role.
#[derive(Debug, Clone)]
pub enum RuntimeProfile {
    Ordinary,
    Ember,
    NamedCoordinator { instructions: std::sync::Arc<str> },
}

/// Context for a conversation (immutable configuration)
#[derive(Debug, Clone)]
pub struct ConvContext {
    pub conversation_id: String,
    pub sub_agent_run_id: Option<String>,
    pub sub_agent_grace: bool,

    /// The top-level conversation that owns this work tree.
    /// For root conversations this equals `conversation_id`.
    /// For sub-agents it is the root ancestor's id.
    pub root_conversation_id: String,
    pub execution_environment: ConversationExecutionEnvironment,
    #[allow(dead_code)] // Used by LLM client selection
    pub model_id: String,
    /// The access plan this conversation is pinned to; with `model_id` it
    /// names the one execution route every request uses. `None` only when no
    /// plan served the model when the runtime was built, so nothing was
    /// pinned and every request fails as unavailable.
    pub access_plan: Option<String>,
    pub effort: Option<crate::domain::llm_types::ModelEffort>,
    pub effective_effort: crate::domain::llm_types::EffectiveEffort,
    pub service_tier: crate::domain::llm_types::ServiceTier,
    /// Whether this is a sub-agent conversation
    pub is_sub_agent: bool,
    /// Model's context window size in tokens
    pub context_window: usize,
    /// The request's resolved output-token budget: the model's declared
    /// supported output maximum (REQ-LLM-004f, ADR-144). The provider request
    /// sends it as the output limit and the context planner reserves it when
    /// deciding whether input still fits, so it is one value, never an
    /// effort-keyed or invented number. Production installs the registry's
    /// declared maximum for the active model and refreshes it on model/config
    /// changes alongside `context_window`.
    pub output_budget: usize,
    /// How this conversation handles context exhaustion
    pub context_exhaustion_behavior: ContextExhaustionBehavior,
    /// Conversation mode context for system prompt (stable per mode, updated on Explore->Work)
    pub mode_context: Option<crate::domain::mode_context::ModeContext>,
    /// Explore-mode bash authority surfaced to the system prompt. This is a
    /// typed capability (not inferred from tool names) so sandboxed and
    /// unavailable bash cannot be conflated.
    pub explore_bash: ExploreBashCapability,
    /// Maximum LLM turns for this conversation (0 = unlimited, for parent conversations)
    pub max_turns: u32,
    /// Mode category for transition-level guards (defense-in-depth behind tool registry)
    pub mode: ModeKind,
    /// Resource namespace for this runtime. Ordinary conversations carry a
    /// persisted work scope; the Coordinator occupies its disjoint namespace.
    pub resource_scope: crate::work_scope::ResourceScopeKey,
    /// Runtime authority projected from the persisted `WorkScope`.
    pub resource_authority: crate::work_scope::ResourceAuthority,
    /// Persisted worktree location, if this conversation has one. This is
    /// environment context only and never participates in resource identity.
    pub work_scope_worktree: Option<PathBuf>,
    /// Relative name of the project's tasks directory (e.g. `"tasks"` or
    /// `"taskmds"`). Discovered at conversation startup via
    /// `taskmd_core::discover::discover_or_default` and cached here so the
    /// state machine, executor, patch-tool registration, and system prompt
    /// all agree on the same name without re-walking the worktree on every
    /// reference.
    pub tasks_dir_name: String,
    /// LLM-facing prose language for this conversation. Drives the system
    /// prompt builder and tool description selection.
    pub llm_language: crate::llm_language::LlmLanguage,
    /// Named-agent persona for this conversation, when spawned from a named
    /// agent (see `specs/agents/`). Replaces the base preamble in the system
    /// prompt (REQ-AG-006). Only ever set for sub-agents.
    pub persona: std::sync::Arc<Option<String>>,
    pub profile: RuntimeProfile,
}

/// Default context window for unknown models (conservative)
pub const DEFAULT_CONTEXT_WINDOW: usize = 128_000;

impl ConvContext {
    pub fn new(
        conversation_id: impl Into<String>,
        working_dir: PathBuf,
        model_id: impl Into<String>,
        context_window: usize,
        output_budget: usize,
        access_plan: Option<String>,
    ) -> Self {
        Self::with_execution_environment(
            conversation_id,
            ConversationExecutionEnvironment::Filesystem { working_dir },
            model_id,
            context_window,
            output_budget,
            access_plan,
        )
    }

    fn with_execution_environment(
        conversation_id: impl Into<String>,
        execution_environment: ConversationExecutionEnvironment,
        model_id: impl Into<String>,
        context_window: usize,
        output_budget: usize,
        access_plan: Option<String>,
    ) -> Self {
        let id = conversation_id.into();
        Self {
            root_conversation_id: id.clone(),
            conversation_id: id,
            sub_agent_run_id: None,
            sub_agent_grace: false,
            execution_environment,
            model_id: model_id.into(),
            access_plan,
            is_sub_agent: false,
            effort: None,
            effective_effort: crate::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: crate::domain::llm_types::ServiceTier::Standard,
            context_window,
            output_budget,
            context_exhaustion_behavior: ContextExhaustionBehavior::ThresholdBasedContinuation {
                token_limit: None,
            },
            mode_context: None,
            explore_bash: ExploreBashCapability::Unavailable,
            max_turns: 0,
            mode: ModeKind::Managed,
            resource_scope: crate::work_scope::ResourceScopeKey::Work(
                crate::work_scope::WorkScopeId::new(),
            ),
            resource_authority: crate::work_scope::ResourceAuthority::Restricted,
            work_scope_worktree: None,
            tasks_dir_name: taskmd_core::constants::DEFAULT_TASKS_DIR_NAME.to_string(),
            llm_language: crate::llm_language::LlmLanguage::default(),
            persona: std::sync::Arc::new(None),
            profile: RuntimeProfile::Ordinary,
        }
    }

    #[must_use]
    pub fn coordinator(
        conversation_id: impl Into<String>,
        model_id: impl Into<String>,
        context_window: usize,
        output_budget: usize,
        access_plan: Option<String>,
    ) -> Self {
        let mut context = Self::with_execution_environment(
            conversation_id,
            ConversationExecutionEnvironment::NoFilesystem,
            model_id,
            context_window,
            output_budget,
            access_plan,
        );
        context.resource_scope = crate::work_scope::ResourceScopeKey::Coordinator;
        context.profile = RuntimeProfile::Ember;
        context
    }

    #[must_use]
    pub fn named_coordinator(
        conversation_id: impl Into<String>,
        model_id: impl Into<String>,
        context_window: usize,
        output_budget: usize,
        access_plan: Option<String>,
        instructions: std::sync::Arc<str>,
    ) -> Self {
        let mut context = Self::with_execution_environment(
            conversation_id,
            ConversationExecutionEnvironment::NoFilesystem,
            model_id,
            context_window,
            output_budget,
            access_plan,
        );
        context.resource_scope =
            crate::work_scope::ResourceScopeKey::Unattached(context.conversation_id.clone());
        context.profile = RuntimeProfile::NamedCoordinator { instructions };
        context
    }

    /// Install the configured continuation limit for the active route. A
    /// sub-agent has no continuation flow, so it keeps the default threshold.
    pub fn set_continuation_token_limit(&mut self, limit: Option<usize>) {
        match &mut self.context_exhaustion_behavior {
            ContextExhaustionBehavior::ThresholdBasedContinuation { token_limit } => {
                *token_limit = limit;
            }
            ContextExhaustionBehavior::IntentionallyUnhandled => {}
        }
    }

    #[must_use]
    pub fn continuation_token_limit(&self) -> Option<usize> {
        match self.context_exhaustion_behavior {
            ContextExhaustionBehavior::ThresholdBasedContinuation { token_limit } => token_limit,
            ContextExhaustionBehavior::IntentionallyUnhandled => None,
        }
    }

    /// Whether `used_tokens` reaches this conversation's threshold
    /// (REQ-BED-019, REQ-BED-024).
    #[must_use]
    pub fn context_exhausted_by(&self, used_tokens: u64) -> bool {
        let threshold =
            context_threshold_tokens(self.context_window, self.continuation_token_limit());
        used_tokens >= u64::try_from(threshold).unwrap_or(u64::MAX)
    }

    #[must_use]
    pub fn is_ember(&self) -> bool {
        matches!(self.profile, RuntimeProfile::Ember)
    }

    #[must_use]
    pub fn is_named_coordinator(&self) -> bool {
        matches!(self.profile, RuntimeProfile::NamedCoordinator { .. })
    }

    #[must_use]
    pub fn is_ordinary_parent(&self) -> bool {
        matches!(self.profile, RuntimeProfile::Ordinary) && !self.is_sub_agent
    }

    /// Return the conversation's filesystem root.
    ///
    /// # Panics
    /// Panics when called for a filesystem-free context.
    #[must_use]
    pub fn filesystem_root(&self) -> &std::path::Path {
        self.execution_environment
            .working_dir()
            .expect("filesystem capability required by this transition")
    }

    pub fn set_filesystem_root(&mut self, working_dir: PathBuf) {
        self.execution_environment = ConversationExecutionEnvironment::Filesystem { working_dir };
    }

    #[must_use]
    pub fn sub_agent_run_id(&self) -> &str {
        self.sub_agent_run_id
            .as_deref()
            .unwrap_or(&self.conversation_id)
    }

    /// Create a sub-agent context
    pub fn sub_agent(
        conversation_id: impl Into<String>,
        working_dir: PathBuf,
        model_id: impl Into<String>,
        context_window: usize,
        output_budget: usize,
        root_conversation_id: impl Into<String>,
        access_plan: Option<String>,
    ) -> Self {
        Self::sub_agent_with_environment(
            conversation_id,
            ConversationExecutionEnvironment::Filesystem { working_dir },
            model_id,
            context_window,
            output_budget,
            root_conversation_id,
            access_plan,
        )
    }

    pub fn sub_agent_with_environment(
        conversation_id: impl Into<String>,
        execution_environment: ConversationExecutionEnvironment,
        model_id: impl Into<String>,
        context_window: usize,
        output_budget: usize,
        root_conversation_id: impl Into<String>,
        access_plan: Option<String>,
    ) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            sub_agent_run_id: None,
            sub_agent_grace: false,
            root_conversation_id: root_conversation_id.into(),
            execution_environment,
            model_id: model_id.into(),
            access_plan,
            is_sub_agent: true,
            effort: None,
            effective_effort: crate::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: crate::domain::llm_types::ServiceTier::Standard,
            context_window,
            output_budget,
            context_exhaustion_behavior: ContextExhaustionBehavior::IntentionallyUnhandled,
            mode_context: None,
            explore_bash: ExploreBashCapability::Unavailable,
            max_turns: 0,
            mode: ModeKind::Managed,
            resource_scope: crate::work_scope::ResourceScopeKey::Work(
                crate::work_scope::WorkScopeId::new(),
            ),
            resource_authority: crate::work_scope::ResourceAuthority::Restricted,
            work_scope_worktree: None,
            tasks_dir_name: taskmd_core::constants::DEFAULT_TASKS_DIR_NAME.to_string(),
            llm_language: crate::llm_language::LlmLanguage::default(),
            persona: std::sync::Arc::new(None),
            profile: RuntimeProfile::Ordinary,
        }
    }
}

#[cfg(test)]
mod svg_input_tests {
    use super::*;

    #[test]
    fn present_svg_survives_checkpoint_roundtrip_without_raw_markup() {
        let args = serde_json::json!({"path":"/var/tmp/chart.svg","title":"Storage","description":"Directory sizes in GiB"});
        let input = ToolInput::from_name_and_value("present_svg", args.clone());
        assert!(matches!(input, ToolInput::PresentSvg(_)));
        let saved = serde_json::to_string(&input).unwrap();
        let restored: ToolInput = serde_json::from_str(&saved).unwrap();
        assert_eq!(restored.tool_name(), "present_svg");
        assert_eq!(restored.to_value(), args);
        let malformed =
            ToolInput::from_name_and_value("present_svg", serde_json::json!({"path":"/tmp/x.svg"}));
        assert!(matches!(malformed, ToolInput::Malformed { .. }));
    }
}
