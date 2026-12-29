use super::{NamedCoordinatorToolExecutor, ToolContext, ToolOutput};
use phoenix_db::named_observations::{ArchiveReference, ArchiveWitness, ExperimentScope};
use phoenix_llm::ToolDefinition;
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_WITNESS_JSON_BYTES: usize = 16 * 1024;
const MAX_COORDINATE_BYTES: usize = 256;
const MAX_LABEL_BYTES: usize = 256;
const MAX_TEXT_BYTES: usize = 4 * 1024;
const TURN_UNAVAILABLE: &str = "EUNAVAIL: memory tools require an active direct user turn";
const STALE_DISPATCH: &str = "EUNAVAIL: stale experiment dispatch generation";

fn archive_arguments(reference: &ArchiveReference) -> Value {
    json!({
        "occurrence_id": reference.occurrence_id,
        "artifact_id": reference.artifact_id,
        "turn_id": reference.turn_id,
    })
}

fn parse_witness(reference: &ArchiveReference, output: &str) -> Option<ArchiveWitness> {
    if output.len() > MAX_WITNESS_JSON_BYTES {
        return None;
    }
    let WitnessJson {
        occurrence_id,
        artifact_id,
        turn_id,
        revision,
        title,
        speaker,
        text,
    } = serde_json::from_str(output).ok()?;
    if occurrence_id != reference.occurrence_id
        || artifact_id != reference.artifact_id
        || turn_id != reference.turn_id
        || !valid_archive_id(&revision)
        || !valid_label(&title)
        || !valid_label(&speaker)
        || text.trim().is_empty()
        || text.len() > MAX_TEXT_BYTES
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return None;
    }
    Some(ArchiveWitness {
        occurrence_id,
        artifact_id,
        turn_id,
        revision,
        title,
        speaker,
        text,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WitnessJson {
    occurrence_id: String,
    artifact_id: String,
    turn_id: String,
    revision: String,
    title: String,
    speaker: String,
    text: String,
}

fn valid_archive_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_COORDINATE_BYTES
        && !value
            .chars()
            .any(|c| c == '/' || c.is_whitespace() || c.is_control())
}

fn valid_label(value: &str) -> bool {
    value.len() <= MAX_LABEL_BYTES
        && !value.trim().is_empty()
        && !value.chars().any(char::is_control)
}

#[derive(Clone, Copy)]
pub(super) enum MemoryTool {
    Observe,
    List,
    Read,
    Revise,
}

enum MemoryRequest<'a> {
    List,
    Referenced {
        reference: ArchiveReference,
        action: ArchiveAction<'a>,
    },
}

enum ArchiveAction<'a> {
    Observe,
    Read,
    Revise { expected_revision: &'a str },
}

fn parse_reference(value: &Value) -> Option<ArchiveReference> {
    let fields = value.as_object().filter(|fields| fields.len() == 3)?;
    let id = |key| fields.get(key)?.as_str().filter(|id| valid_archive_id(id));
    Some(ArchiveReference {
        occurrence_id: id("occurrence_id")?.to_owned(),
        artifact_id: id("artifact_id")?.to_owned(),
        turn_id: id("turn_id")?.to_owned(),
    })
}

impl MemoryTool {
    pub(super) const ALL: [Self; 4] = [Self::Observe, Self::List, Self::Read, Self::Revise];

    const fn name(self) -> &'static str {
        match self {
            Self::Observe => "memory_observe",
            Self::List => "memory_list",
            Self::Read => "memory_read",
            Self::Revise => "memory_revise",
        }
    }

    pub(super) fn for_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    pub(super) fn definition(self) -> ToolDefinition {
        let reference = || {
            json!({
                "type": "object",
                "properties": {
                    "occurrence_id": {"type": "string"},
                    "artifact_id": {"type": "string"},
                    "turn_id": {"type": "string"},
                },
                "required": ["occurrence_id", "artifact_id", "turn_id"],
                "additionalProperties": false,
            })
        };
        let (description, properties, required) = match self {
            Self::Observe => (
                "Save an observation for an exact archive turn. Use the occurrence_id, artifact_id, and turn_id from the approved archive, not a guess. Phoenix fetches the current passage; this does not record an owner correction.",
                json!({"reference": reference()}),
                json!(["reference"]),
            ),
            Self::List => (
                "List saved observation references. On your own initiative, before your first answer where a saved observation might matter, call memory_list and then memory_read for the relevant references. List entries are pointers, not evidence for an answer.",
                json!({}),
                json!([]),
            ),
            Self::Read => (
                "Revalidate a relevant saved reference from memory_list before answering, even when its old result is in the conversation. Cite the exact verified revision and any owner correction separately. Archive speaker is not the owner identity. If unavailable or superseded, withhold the unsupported current claim; old outputs are historical only.",
                json!({"reference": reference()}),
                json!(["reference"]),
            ),
            Self::Revise => (
                "Revise a saved observation only when the owner explicitly corrects it in ordinary language in the current message. You choose which reference the correction refers to. Pass its current revision from memory_read; Phoenix records the committed owner message verbatim as the view. Do not supply or rewrite correction text.",
                json!({"reference": reference(), "expected_revision": {"type": "string"}}),
                json!(["reference", "expected_revision"]),
            ),
        };
        ToolDefinition {
            name: self.name().into(),
            description: description.into(),
            input_schema: json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            }),
            defer_loading: false,
        }
    }

    pub(super) async fn execute(
        self,
        executor: &NamedCoordinatorToolExecutor,
        input: &Value,
        expected_schema: Option<&Value>,
        ctx: &ToolContext,
        generation: Option<u64>,
    ) -> ToolOutput {
        match self
            .checked_execute(executor, input, expected_schema, ctx, generation)
            .await
        {
            Ok(value) => ToolOutput::success(value.to_string()),
            Err(message) => ToolOutput::error(message),
        }
    }

    fn request(self, input: &Value) -> Result<MemoryRequest<'_>, &'static str> {
        let fields = input
            .as_object()
            .ok_or("memory tool input must be an object")?;
        let action = match self {
            Self::List if fields.is_empty() => return Ok(MemoryRequest::List),
            Self::List => return Err("memory_list requires an empty object"),
            Self::Observe if fields.len() == 1 => ArchiveAction::Observe,
            Self::Read if fields.len() == 1 => ArchiveAction::Read,
            Self::Observe | Self::Read => return Err("memory tool expects only a reference"),
            Self::Revise if fields.len() == 2 => {
                let expected_revision = fields
                    .get("expected_revision")
                    .and_then(Value::as_str)
                    .filter(|revision| valid_archive_id(revision))
                    .ok_or("memory_revise requires a bounded expected_revision string")?;
                ArchiveAction::Revise { expected_revision }
            }
            Self::Revise => {
                return Err("memory_revise expects only reference and expected_revision")
            }
        };
        let reference = fields
            .get("reference")
            .and_then(parse_reference)
            .ok_or("memory tool reference requires only bounded occurrence_id, artifact_id, and turn_id strings")?;
        Ok(MemoryRequest::Referenced { reference, action })
    }

    async fn checked_execute(
        self,
        executor: &NamedCoordinatorToolExecutor,
        input: &Value,
        expected_schema: Option<&Value>,
        ctx: &ToolContext,
        generation: Option<u64>,
    ) -> Result<Value, &'static str> {
        let config = executor
            .activation
            .experimental_memory(&executor.product_id)
            .ok_or("EUNAVAIL: experiment memory is not enabled for this Named Coordinator")?;
        if expected_schema != Some(&self.definition().input_schema) {
            return Err("EUNAVAIL: missing or changed retained memory tool schema");
        }
        let request = self.request(input)?;
        let turn_id = ctx.direct_turn_id().ok_or(TURN_UNAVAILABLE)?.0;
        let generation = generation.ok_or(STALE_DISPATCH)?;
        let scope = active_scope(executor, turn_id, generation).await?;
        if ctx.cancel.is_cancelled() {
            return Err(STALE_DISPATCH);
        }

        let db = &executor.db;
        let result = match request {
            MemoryRequest::List => db.named_observation_list(&scope).await,
            MemoryRequest::Referenced { reference, action } => {
                let output = if let Some(extensions) = &executor.extensions {
                    extensions
                        .read_experimental_witness(
                            &config.tool,
                            archive_arguments(&reference),
                            ctx.cancel.clone(),
                        )
                        .await
                } else {
                    None
                };
                let witness = output
                    .as_deref()
                    .and_then(|output| parse_witness(&reference, output));
                if ctx.cancel.is_cancelled() {
                    return Err(STALE_DISPATCH);
                }
                if let Some(witness) = witness {
                    match action {
                        ArchiveAction::Observe => {
                            db.named_observation_observe(&scope, &witness).await
                        }
                        ArchiveAction::Read => db.named_observation_read(&scope, &witness).await,
                        ArchiveAction::Revise { expected_revision } => {
                            db.named_observation_revise(&scope, expected_revision, &witness)
                                .await
                        }
                    }
                } else {
                    db.named_observation_unavailable(&scope, &reference).await
                }
            }
        };
        result.map_err(|error| {
            tracing::debug!(%error, "Experiment memory operation failed");
            "Experiment memory operation failed"
        })
    }
}

async fn active_scope(
    executor: &NamedCoordinatorToolExecutor,
    turn_id: u64,
    generation: u64,
) -> Result<ExperimentScope, &'static str> {
    let scope = executor
        .db
        .named_observation_active_scope(&executor.product_id, &executor.transcript_id, turn_id)
        .await
        .map_err(|error| {
            tracing::debug!(%error, "Experiment memory turn attestation failed");
            TURN_UNAVAILABLE
        })?;
    if !scope.matches_dispatch_generation(generation) {
        return Err(STALE_DISPATCH);
    }
    Ok(scope)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference() -> ArchiveReference {
        ArchiveReference {
            occurrence_id: "occ-1".into(),
            artifact_id: "artifact-1".into(),
            turn_id: "turn-1".into(),
        }
    }

    fn reference_json() -> Value {
        json!({"occurrence_id": "occ-1", "artifact_id": "artifact-1", "turn_id": "turn-1"})
    }

    fn document() -> Value {
        json!({
            "occurrence_id": "occ-1",
            "artifact_id": "artifact-1",
            "turn_id": "turn-1",
            "revision": "r2",
            "title": "Launch checklist",
            "speaker": "Speaker A",
            "text": "I'll publish the checklist.",
        })
    }

    #[test]
    fn archive_witness_requires_exact_reference_and_json_shape() {
        let reference = reference();
        let payload = document().to_string();
        assert_eq!(archive_arguments(&reference), reference_json());
        let witness = parse_witness(&reference, &payload).unwrap();
        assert_eq!(witness.revision, "r2");
        assert_eq!(witness.title, "Launch checklist");
        assert_eq!(witness.speaker, "Speaker A");
        assert_eq!(witness.text, "I'll publish the checklist.");
        for field in ["occurrence_id", "artifact_id", "turn_id"] {
            let mut other = document();
            other[field] = json!("other");
            assert!(parse_witness(&reference, &other.to_string()).is_none());
        }
        for field in ["canonical_message_id", "owner", "view", "endpoint"] {
            let mut forged = document();
            forged[field] = json!("forged");
            assert!(parse_witness(&reference, &forged.to_string()).is_none());
        }
        let mut missing = document();
        missing.as_object_mut().unwrap().remove("title");
        for output in [
            missing.to_string(),
            format!(
                "{} , \"turn_id\":\"turn-1\"}}",
                payload.trim_end_matches('}')
            ),
            format!("{payload} {{}}"),
            format!("```json\n{payload}\n```"),
        ] {
            assert!(parse_witness(&reference, &output).is_none());
        }
    }

    #[test]
    fn archive_witness_rejects_oversized_or_malformed_field_values() {
        let reference = reference();
        for (field, value) in [
            ("revision", json!("archived/r2")),
            ("title", Value::Null),
            ("title", json!(" ")),
            ("title", json!("some\ntitle")),
            ("title", json!("é".repeat(MAX_LABEL_BYTES / 2 + 1))),
            ("speaker", Value::Null),
            ("speaker", json!(" ")),
            ("speaker", json!("s".repeat(MAX_LABEL_BYTES + 1))),
            ("text", json!("t".repeat(MAX_TEXT_BYTES + 1))),
            ("text", json!("bad\0text")),
        ] {
            let mut input = document();
            input[field] = value;
            assert!(parse_witness(&reference, &input.to_string()).is_none());
        }
        let oversized = format!(
            "{}{padding}",
            document(),
            padding = " ".repeat(MAX_WITNESS_JSON_BYTES)
        );
        assert!(parse_witness(&reference, &oversized).is_none());
    }

    #[test]
    fn memory_tools_advertise_only_reference_and_expected_revision_inputs() {
        for (tool, name, required) in [
            (MemoryTool::Observe, "memory_observe", json!(["reference"])),
            (MemoryTool::List, "memory_list", json!([])),
            (MemoryTool::Read, "memory_read", json!(["reference"])),
            (
                MemoryTool::Revise,
                "memory_revise",
                json!(["reference", "expected_revision"]),
            ),
        ] {
            let definition = MemoryTool::for_name(name).unwrap().definition();
            assert_eq!(definition.name, tool.name());
            assert!(!definition.defer_loading);
            let schema = definition.input_schema;
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(schema["required"], required);
            assert_eq!(
                schema["properties"].as_object().unwrap().len(),
                required.as_array().unwrap().len()
            );
            if !matches!(tool, MemoryTool::List) {
                let reference = &schema["properties"]["reference"];
                assert_eq!(reference["additionalProperties"], false);
                assert_eq!(
                    reference["required"],
                    json!(["occurrence_id", "artifact_id", "turn_id"])
                );
                assert_eq!(reference["properties"].as_object().unwrap().len(), 3);
            }
        }
    }

    #[test]
    fn memory_tool_inputs_require_exact_reference_and_disallow_owner_text() {
        let input = json!({"reference": reference_json()});
        assert!(matches!(
            MemoryTool::List.request(&json!({})),
            Ok(MemoryRequest::List)
        ));
        assert!(MemoryTool::List.request(&input).is_err());
        assert!(matches!(
            MemoryTool::Observe.request(&input),
            Ok(MemoryRequest::Referenced {
                action: ArchiveAction::Observe,
                ..
            })
        ));
        assert!(matches!(
            MemoryTool::Read.request(&input),
            Ok(MemoryRequest::Referenced {
                action: ArchiveAction::Read,
                ..
            })
        ));
        let revise = json!({"reference": reference_json(), "expected_revision": "r2"});
        let Ok(MemoryRequest::Referenced {
            reference,
            action: ArchiveAction::Revise { expected_revision },
        }) = MemoryTool::Revise.request(&revise)
        else {
            panic!("valid revision request was not accepted");
        };
        assert_eq!(archive_arguments(&reference), reference_json());
        assert_eq!(expected_revision, "r2");
        for invalid in [
            Value::Null,
            json!({}),
            reference_json(),
            json!({"reference": reference_json(), "tool": "different__reader"}),
            json!({"reference": {"occurrence_id": "occ-1", "artifact_id": "artifact-1", "turn_id": "turn-1", "product_id": "other"}}),
            json!({"reference": {"occurrence_id": 1, "artifact_id": "artifact-1", "turn_id": "turn-1"}}),
            json!({"reference": {"occurrence_id": "occ/1", "artifact_id": "artifact-1", "turn_id": "turn-1"}}),
            json!({"reference": {"occurrence_id": "occ-1", "artifact_id": "artifact-1", "turn_id": "turn 1"}}),
            json!({"reference": {"occurrence_id": "x".repeat(MAX_COORDINATE_BYTES + 1), "artifact_id": "artifact-1", "turn_id": "turn-1"}}),
        ] {
            assert!(MemoryTool::Observe.request(&invalid).is_err());
            assert!(MemoryTool::Read.request(&invalid).is_err());
        }
        for invalid in [
            json!({"expected_revision": "r2"}),
            json!({"reference": reference_json(), "expected_revision": 2}),
            json!({"reference": reference_json(), "expected_revision": "r/2"}),
            json!({"reference": reference_json(), "expected_revision": "r2", "text": "fake owner text"}),
            json!({"reference": reference_json(), "expected_revision": "r2", "owner_message_id": "fake"}),
        ] {
            assert!(MemoryTool::Revise.request(&invalid).is_err());
        }
    }
}
