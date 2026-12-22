//! Consecutive identical tool-call loop breaker for the runtime executor.
//!
//! Guards against a model repeating the exact same `(tool_name, canonical_input)`
//! call with unchanged output:
//! - Attempts 1 and 2 execute normally.
//! - Attempt 3 is blocked before execution with an explicit error so the model
//!   can change course.
//! - Attempt 4 (ignoring the block error) is blocked and signals a parent
//!   conversation halt to `Idle`.
//!
//! Polling operations (`bash` `peek`/`wait`, `tmux` `capture-pane`) are exempt.

use std::collections::BTreeMap;

use phoenix_core::domain::db_schema::{ToolContentImage, ToolOutcome, ToolResult};
use phoenix_core::domain::sm_state::ToolCall;
use serde_json::Value;
use sha2::{Digest, Sha256};

const BLOCK_AT_ATTEMPT: u32 = 3;
const HALT_AT_ATTEMPT: u32 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
struct CanonicalToolCallKey {
    tool_name: String,
    canonical_input: String,
}

impl CanonicalToolCallKey {
    fn from_tool_call(tool: &ToolCall) -> Self {
        Self {
            tool_name: tool.name().to_string(),
            canonical_input: canonical_json(&tool.input.to_value()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ToolOutputDigest {
    sha256: [u8; 32],
}

impl ToolOutputDigest {
    fn from_result(result: &ToolResult) -> Option<Self> {
        let (tag, output, images): (&[u8], &str, &[ToolContentImage]) = match &result.outcome {
            ToolOutcome::Success { output, images, .. } => (b"success:", output.as_str(), images),
            ToolOutcome::TrustedInstructions { output } => (b"trusted:", output.as_str(), &[]),
            ToolOutcome::Error { output, images, .. } => (b"error:", output.as_str(), images),
            ToolOutcome::Cancelled { .. } => return None,
        };
        let mut hasher = Sha256::new();
        hasher.update(tag);
        hasher.update((output.len() as u64).to_le_bytes());
        hasher.update(output.as_bytes());
        hasher.update((images.len() as u64).to_le_bytes());
        for image in images {
            hasher.update((image.media_type.len() as u64).to_le_bytes());
            hasher.update(image.media_type.as_bytes());
            hasher.update((image.data.len() as u64).to_le_bytes());
            hasher.update(image.data.as_bytes());
        }
        Some(Self {
            sha256: hasher.finalize().into(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PreExecuteAction {
    Allow,
    Block {
        attempt: u32,
        message: String,
    },
    BlockAndHalt {
        attempt: u32,
        tool_name: String,
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompletionObservation {
    BlockedCallSettled,
    UnchangedStreak,
    Progressed,
}

#[derive(Debug, Default)]
pub(super) struct IdenticalToolLoopGuard {
    last_key: Option<CanonicalToolCallKey>,
    last_output: Option<ToolOutputDigest>,
    consecutive_count: u32,
    pending_blocked_tool_use_id: Option<String>,
    pending_halt: Option<(String, u32)>,
}

impl IdenticalToolLoopGuard {
    pub(super) fn reset(&mut self) {
        self.last_key = None;
        self.last_output = None;
        self.consecutive_count = 0;
        self.pending_blocked_tool_use_id = None;
        self.pending_halt = None;
    }

    pub(super) fn set_pending_halt(&mut self, tool_name: String, attempts: u32) {
        self.pending_halt = Some((tool_name, attempts));
    }

    pub(super) fn take_pending_halt(&mut self) -> Option<(String, u32)> {
        self.pending_halt.take()
    }

    pub(super) fn clear_pending_halt(&mut self) {
        self.pending_halt = None;
    }

    pub(super) fn check_before_execute(
        &mut self,
        tool: &ToolCall,
        allow_halt: bool,
    ) -> PreExecuteAction {
        let input_value = tool.input.to_value();
        if is_exempt_polling_call(tool.name(), &input_value) {
            return PreExecuteAction::Allow;
        }
        let key = CanonicalToolCallKey {
            tool_name: tool.name().to_string(),
            canonical_input: canonical_json(&input_value),
        };
        if self.last_key.as_ref() != Some(&key) || self.consecutive_count < BLOCK_AT_ATTEMPT - 1 {
            return PreExecuteAction::Allow;
        }

        self.consecutive_count = self.consecutive_count.saturating_add(1);
        let attempt = self.consecutive_count;
        self.pending_blocked_tool_use_id = Some(tool.id.clone());
        let tool_name = tool.name().to_string();

        if allow_halt && attempt >= HALT_AT_ATTEMPT {
            let message = format!(
                "Repeated identical tool call blocked (halting turn): `{tool_name}` was called \
                 {attempt} consecutive times with identical arguments and unchanged output."
            );
            PreExecuteAction::BlockAndHalt {
                attempt,
                tool_name,
                message,
            }
        } else {
            let message = format!(
                "Repeated identical tool call blocked: `{tool_name}` was called {attempt} \
                 consecutive times with identical arguments and unchanged output. Do not repeat \
                 the same call; change your arguments, use a different tool, or finish your turn."
            );
            PreExecuteAction::Block { attempt, message }
        }
    }

    pub(super) fn observe_completion(
        &mut self,
        tool: &ToolCall,
        result: &ToolResult,
    ) -> CompletionObservation {
        if self.pending_blocked_tool_use_id.as_deref() == Some(tool.id.as_str()) {
            self.pending_blocked_tool_use_id = None;
            return CompletionObservation::BlockedCallSettled;
        }
        self.pending_blocked_tool_use_id = None;

        let input_value = tool.input.to_value();
        if is_exempt_polling_call(tool.name(), &input_value) {
            self.reset();
            return CompletionObservation::Progressed;
        }

        let Some(digest) = ToolOutputDigest::from_result(result) else {
            self.reset();
            return CompletionObservation::Progressed;
        };

        let key = CanonicalToolCallKey::from_tool_call(tool);
        if self.last_key.as_ref() == Some(&key) && self.last_output == Some(digest) {
            self.consecutive_count = self.consecutive_count.saturating_add(1);
            CompletionObservation::UnchangedStreak
        } else {
            self.last_key = Some(key);
            self.last_output = Some(digest);
            self.consecutive_count = 1;
            CompletionObservation::Progressed
        }
    }
}

fn is_exempt_polling_call(tool_name: &str, input: &Value) -> bool {
    match tool_name {
        "bash" => {
            let op = input.get("op").and_then(Value::as_str).or_else(|| {
                input
                    .get("request")
                    .and_then(|r| r.get("op"))
                    .and_then(Value::as_str)
            });
            matches!(op, Some("peek" | "wait"))
        }
        "tmux" => {
            let first_arg = input
                .get("args")
                .and_then(Value::as_array)
                .and_then(|args| args.first())
                .and_then(Value::as_str);
            first_arg == Some("capture-pane")
        }
        _ => false,
    }
}

fn canonical_json(value: &Value) -> String {
    fn sort_value(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let sorted: BTreeMap<&String, Value> =
                    map.iter().map(|(k, v)| (k, sort_value(v))).collect();
                let mut out = serde_json::Map::with_capacity(sorted.len());
                for (k, v) in sorted {
                    out.insert(k.clone(), v);
                }
                Value::Object(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(sort_value).collect()),
            other => other.clone(),
        }
    }

    serde_json::to_string(&sort_value(value)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use phoenix_core::domain::sm_state::ToolInput;
    use serde_json::json;

    fn call(id: &str, name: &str, input: Value) -> ToolCall {
        ToolCall::new(id, ToolInput::from_name_and_value(name, input))
    }

    #[test]
    fn blocks_on_third_and_halts_on_fourth_identical_call() {
        let mut guard = IdenticalToolLoopGuard::default();

        // Attempt 1: allowed
        let c1 = call("c1", "cc-zoom__read_evidence", json!({"a": 1, "b": 2}));
        assert_eq!(
            guard.check_before_execute(&c1, true),
            PreExecuteAction::Allow
        );
        assert_eq!(
            guard.observe_completion(&c1, &ToolResult::error("c1".into(), "bad cursor".into())),
            CompletionObservation::Progressed
        );

        // Attempt 2 with reordered JSON keys: still allowed, bumps streak to 2
        let c2 = call("c2", "cc-zoom__read_evidence", json!({"b": 2, "a": 1}));
        assert_eq!(
            guard.check_before_execute(&c2, true),
            PreExecuteAction::Allow
        );
        assert_eq!(
            guard.observe_completion(&c2, &ToolResult::error("c2".into(), "bad cursor".into())),
            CompletionObservation::UnchangedStreak
        );

        // Attempt 3: blocked with error (does not halt yet)
        let c3 = call("c3", "cc-zoom__read_evidence", json!({"a": 1, "b": 2}));
        let action3 = guard.check_before_execute(&c3, true);
        assert!(matches!(
            action3,
            PreExecuteAction::Block { attempt: 3, .. }
        ));
        assert_eq!(
            guard.observe_completion(&c3, &ToolResult::error("c3".into(), "blocked".into())),
            CompletionObservation::BlockedCallSettled
        );

        // Attempt 4: blocked AND halt signaled
        let c4 = call("c4", "cc-zoom__read_evidence", json!({"a": 1, "b": 2}));
        let action4 = guard.check_before_execute(&c4, true);
        assert!(matches!(
            action4,
            PreExecuteAction::BlockAndHalt { attempt: 4, .. }
        ));
    }

    #[test]
    fn changing_output_resets_streak() {
        let mut guard = IdenticalToolLoopGuard::default();

        for (idx, output) in ["v1", "v2", "v3", "v4"].into_iter().enumerate() {
            let id = format!("c{idx}");
            let c = call(&id, "query_database", json!({"sql": "SELECT 1"}));
            assert_eq!(
                guard.check_before_execute(&c, true),
                PreExecuteAction::Allow
            );
            guard.observe_completion(&c, &ToolResult::success(id, output.into()));
        }
    }

    #[test]
    fn exempt_polling_calls_are_never_blocked() {
        let mut guard = IdenticalToolLoopGuard::default();
        let cases = [
            ("bash", json!({"op": "peek", "handle": "b-1"})),
            ("bash", json!({"op": "wait", "handle": "b-1"})),
            ("bash", json!({"request": {"op": "peek", "handle": "b-1"}})),
            ("bash", json!({"request": {"op": "wait", "handle": "b-1"}})),
            ("tmux", json!({"args": ["capture-pane", "-p", "-t", "srv"]})),
        ];

        for (name, input) in cases {
            for attempt in 0..5 {
                let id = format!("{name}-{attempt}");
                let c = call(&id, name, input.clone());
                assert_eq!(
                    guard.check_before_execute(&c, true),
                    PreExecuteAction::Allow
                );
                guard.observe_completion(&c, &ToolResult::success(id, "same".into()));
            }
        }
    }

    #[test]
    fn changing_image_payload_resets_streak() {
        let mut guard = IdenticalToolLoopGuard::default();

        for (idx, image_bytes) in ["img-frame-1", "img-frame-2", "img-frame-3", "img-frame-4"]
            .into_iter()
            .enumerate()
        {
            let id = format!("shot-{idx}");
            let c = call(
                &id,
                "browser_take_screenshot",
                json!({"path": "/tmp/page.png"}),
            );
            assert_eq!(
                guard.check_before_execute(&c, true),
                PreExecuteAction::Allow
            );
            let result = ToolResult {
                tool_use_id: id,
                outcome: ToolOutcome::Success {
                    output: "Screenshot taken (saved as /tmp/page.png)".into(),
                    display_data: None,
                    images: vec![ToolContentImage {
                        media_type: "image/png".into(),
                        data: image_bytes.into(),
                    }],
                    clearable_preview: None,
                },
                duration_ms: None,
            };
            assert_eq!(
                guard.observe_completion(&c, &result),
                CompletionObservation::Progressed
            );
        }
    }

    #[test]
    fn sub_agent_blocks_without_halting() {
        let mut guard = IdenticalToolLoopGuard::default();
        for i in 1..=2 {
            let id = format!("c{i}");
            let c = call(&id, "read_file", json!({"path": "foo.rs"}));
            assert_eq!(
                guard.check_before_execute(&c, false),
                PreExecuteAction::Allow
            );
            guard.observe_completion(&c, &ToolResult::success(id, "same".into()));
        }
        let c3 = call("c3", "read_file", json!({"path": "foo.rs"}));
        assert!(matches!(
            guard.check_before_execute(&c3, false),
            PreExecuteAction::Block { attempt: 3, .. }
        ));
        guard.observe_completion(&c3, &ToolResult::error("c3".into(), "blocked".into()));

        let c4 = call("c4", "read_file", json!({"path": "foo.rs"}));
        assert!(matches!(
            guard.check_before_execute(&c4, false),
            PreExecuteAction::Block { attempt: 4, .. }
        ));
    }
}
