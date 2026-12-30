//! Anthropic Claude provider implementation

use super::headers::apply_source_header;
use super::models::ModelSpec;
use super::retry_guidance::retry_after_from_headers;
use super::stream_telemetry::{GenerationKind, StreamTelemetryRecorder};
use super::types::{
    ContentBlock, ImageSource, LlmMessage, LlmRequest, LlmResponse, MessageRole, ModelEffort, Usage,
};
use super::LlmError;
use phoenix_core::builtin_models::BuiltinModelId;
use phoenix_core::domain::llm_types::UsageObservation;
use phoenix_core::domain::provider_replay::{
    AnthropicPrivateBlock, AnthropicResponseIdentity, AnthropicResponseSet, ContentIndex,
    ProviderReplayUpdate,
};
use reqwest::header::HeaderMap;

use phoenix_core::domain::tool_availability::{ToolAvailability, ToolChange};
use phoenix_time::{Duration, Instant};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize)]
struct AnthropicCountInput {
    model: String,
    messages: Vec<AnthropicMessage>,
    system: Vec<AnthropicSystemBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<AnthropicToolEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<AnthropicThinkingConfig>,
}

impl From<AnthropicRequest> for AnthropicCountInput {
    fn from(request: AnthropicRequest) -> Self {
        let AnthropicRequest {
            model,
            messages,
            system,
            tools,
            thinking,
            max_tokens: _,
            output_config,
            speed: _,
            stream: _,
            tags: _,
        } = request;
        let _generation_effort = output_config.map(|AnthropicOutputConfig { effort }| effort);
        Self {
            model,
            messages,
            system,
            tools,
            thinking,
        }
    }
}

fn count_sources_supported(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(fields) => {
            if matches!(
                fields.get("type").and_then(serde_json::Value::as_str),
                Some("image" | "document")
            ) && fields
                .get("source")
                .and_then(|source| source.get("type"))
                .and_then(serde_json::Value::as_str)
                != Some("base64")
            {
                return false;
            }
            fields.values().all(count_sources_supported)
        }
        serde_json::Value::Array(items) => items.iter().all(count_sources_supported),
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => true,
    }
}

pub(crate) async fn count_input(
    spec: &ModelSpec,
    request_name: &super::models::RequestModelName,
    auth: &super::ResolvedAuth,
    custom_headers: &[(String, String)],
    request: &LlmRequest,
) -> Result<Option<super::ProviderInputCount>, LlmError> {
    let fast = is_fast_mode(spec, None, request);
    let binding = supports_thinking_binding(spec, None);
    let native = supports_native_tool_changes(spec, None);
    let mut wire = translate_request_with_tool_policy(spec, request, fast, binding, native)?;
    wire.model = request_name.as_str().to_owned();
    let body = serde_json::to_value(AnthropicCountInput::from(wire))
        .map_err(|_| LlmError::invalid_request("Cannot serialize counting input"))?;
    if !count_sources_supported(&body) || body.get("mcp_servers").is_some() {
        return Ok(None);
    }
    // Server tools (including tool search) have no supported complete count.
    if body
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tools| tools.iter().any(|tool| tool.get("type").is_some()))
    {
        return Ok(None);
    }
    let mut builder = Client::new()
        .post("https://api.anthropic.com/v1/messages/count_tokens")
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json");
    builder = match auth.style {
        super::AuthStyle::ApiKey => builder.header("x-api-key", &auth.credential),
        super::AuthStyle::PlainBearer => builder.bearer_auth(&auth.credential),
    };
    let mut beta = anthropic_beta_tokens(false, fast, binding);
    if native {
        beta.push(INLINE_TOOLS_BETA);
    }
    if !beta.is_empty() {
        builder = builder.header("anthropic-beta", beta.join(", "));
    }
    builder = apply_source_header(builder, custom_headers);
    let response = builder
        .json(&body)
        .send()
        .await
        .map_err(|_| LlmError::network("Input count transport failed"))?;
    if !response.status().is_success() {
        return Err(LlmError::network(format!(
            "Input count returned HTTP {}",
            response.status()
        )));
    }
    let value: serde_json::Value = response
        .json()
        .await
        .map_err(|_| LlmError::network("Invalid input count response"))?;
    let tokens = value
        .get("input_tokens")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| LlmError::network("Missing input token count"))?;
    Ok(Some(super::ProviderInputCount::AnthropicEstimate {
        tokens,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CurrentBlockKind {
    None,
    Text,
    Thinking,
    Tool,
    ServerTool,
}

/// Accumulates state across Anthropic SSE stream events to assemble the final response.
struct StreamAccumulator {
    usage_observation: UsageObservation,
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_tokens: u64,
    cache_read_tokens: u64,
    response_id: Option<String>,
    response_model: Option<String>,
    requested_fast: bool,
    dropped_thinking_blocks: u64,
    /// Effective request speed echoed by Anthropic in `message_start` /
    /// `message_delta` usage. Observational only; validated at finalize.
    speed: Option<String>,
    stop_reason: Option<String>,
    stop_details: Option<AnthropicStopDetails>,
    content_blocks: Vec<(usize, AnthropicContentBlock)>,
    // Current block being parsed
    current_index: Option<usize>,
    current_block_kind: CurrentBlockKind,
    current_text: String,
    current_thinking: String,
    current_signature: String,
    current_tool_id: String,
    current_tool_name: String,
    current_tool_json: String,
    /// Raw JSON for server-handled blocks that arrive complete in `content_block_start`.
    current_server_block: Option<serde_json::Value>,
    /// Set true when `message_stop` is received -- signals outer loop to stop
    pub done: bool,
    telemetry: StreamTelemetryRecorder,
}

impl StreamAccumulator {
    fn new(dispatch_at: Instant, request: &LlmRequest, requested_fast: bool) -> Self {
        Self {
            usage_observation: UsageObservation::default(),
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_tokens: 0,
            cache_read_tokens: 0,
            response_id: None,
            response_model: None,
            requested_fast,
            dropped_thinking_blocks: 0,
            speed: None,
            stop_reason: None,
            stop_details: None,
            content_blocks: Vec::new(),
            current_index: None,
            current_block_kind: CurrentBlockKind::None,
            current_text: String::new(),
            current_thinking: String::new(),
            current_signature: String::new(),
            current_tool_id: String::new(),
            current_tool_name: String::new(),
            current_tool_json: String::new(),
            current_server_block: None,
            done: false,
            telemetry: StreamTelemetryRecorder::new(
                dispatch_at,
                request
                    .telemetry
                    .as_ref()
                    .map(|t| t.attempt_capture.clone()),
            ),
        }
    }

    /// Process one complete SSE event (`event_type` + JSON data).
    async fn process_event(
        &mut self,
        event_type: &str,
        data: &str,
        chunk_tx: &tokio::sync::mpsc::Sender<super::TokenChunk>,
    ) -> Result<(), LlmError> {
        let now = Instant::now();
        self.telemetry.record_provider_event_at(now);
        let v: serde_json::Value = serde_json::from_str(data).map_err(|e| {
            LlmError::invalid_response(format!(
                "Failed to parse Anthropic SSE JSON ({e}); event data withheld"
            ))
        })?;
        match event_type {
            "message_start" => {
                self.response_id = v
                    .pointer("/message/id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                self.response_model = v
                    .pointer("/message/model")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                self.usage_observation = UsageObservation {
                    input_total: [
                        "input_tokens",
                        "cache_creation_input_tokens",
                        "cache_read_input_tokens",
                    ]
                    .iter()
                    .all(|field| v["message"]["usage"][field].as_u64().is_some()),
                    output: false,
                    cache_write: v["message"]["usage"]["cache_creation_input_tokens"]
                        .as_u64()
                        .is_some(),
                    cache_read: v["message"]["usage"]["cache_read_input_tokens"]
                        .as_u64()
                        .is_some(),
                };
                self.input_tokens = v
                    .pointer("/message/usage/input_tokens")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                self.cache_creation_tokens = v
                    .pointer("/message/usage/cache_creation_input_tokens")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                self.cache_read_tokens = v
                    .pointer("/message/usage/cache_read_input_tokens")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                if let Some(speed) = v
                    .pointer("/message/usage/speed")
                    .and_then(serde_json::Value::as_str)
                {
                    self.speed = Some(speed.to_string());
                }
                self.dropped_thinking_blocks += count_dropped_thinking_blocks(&v);
            }
            "content_block_start" => self.on_block_start(&v, now),
            "content_block_delta" => self.on_block_delta(&v, chunk_tx, now).await,
            "content_block_stop" => self.on_block_stop(),
            "message_delta" => {
                if let Some(sr) = v
                    .pointer("/delta/stop_reason")
                    .and_then(serde_json::Value::as_str)
                {
                    self.stop_reason = Some(sr.to_string());
                }
                if let Some(details) = v.pointer("/delta/stop_details") {
                    self.stop_details = serde_json::from_value(details.clone()).ok();
                }
                self.usage_observation.output |= v["usage"]["output_tokens"].as_u64().is_some();
                self.output_tokens = v
                    .pointer("/usage/output_tokens")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(self.output_tokens);
                if let Some(speed) = v
                    .pointer("/usage/speed")
                    .and_then(serde_json::Value::as_str)
                {
                    self.speed = Some(speed.to_string());
                }
                self.dropped_thinking_blocks += count_dropped_thinking_blocks(&v);
            }
            "error" => return Err(parse_anthropic_sse_error(&v)),
            "message_stop" => self.done = true,
            _ => {} // "ping" and unknown events ignored
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)] // single-pass dispatch over Anthropic block variants
    fn on_block_start(&mut self, v: &serde_json::Value, now: Instant) {
        let idx = usize::try_from(
            v.get("index")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        )
        .unwrap_or(0);
        let block_type = v
            .pointer("/content_block/type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("text");

        match block_type {
            "text" => {
                self.current_index = Some(idx);
                self.current_block_kind = CurrentBlockKind::Text;
                self.current_text.clear();
            }
            "thinking" => {
                self.telemetry
                    .record_generation_event_at(now, GenerationKind::Reasoning);
                self.current_index = Some(idx);
                self.current_block_kind = CurrentBlockKind::Thinking;
                self.current_thinking.clear();
                self.current_signature.clear();
            }
            "redacted_thinking" => {
                self.telemetry
                    .record_generation_event_at(now, GenerationKind::Reasoning);
                if let Some(block) = v.get("content_block") {
                    self.current_index = Some(idx);
                    self.current_block_kind = CurrentBlockKind::None;
                    self.current_server_block = Some(block.clone());
                }
            }
            "tool_use" => {
                self.telemetry
                    .record_generation_event_at(now, GenerationKind::Tool);
                self.current_index = Some(idx);
                self.current_block_kind = CurrentBlockKind::Tool;
                self.current_tool_id = v
                    .pointer("/content_block/id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.current_tool_name = v
                    .pointer("/content_block/name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.current_tool_json.clear();
            }
            "server_tool_use" => {
                self.telemetry
                    .record_generation_event_at(now, GenerationKind::Structured);
                // Server-side execution -- accumulate like tool_use for history.
                self.current_index = Some(idx);
                self.current_block_kind = CurrentBlockKind::ServerTool;
                self.current_tool_id = v
                    .pointer("/content_block/id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.current_tool_name = v
                    .pointer("/content_block/name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.current_tool_json.clear();
                let name = &self.current_tool_name;
                tracing::debug!(name, "Streaming: server_tool_use block");
            }
            "tool_search_tool_result"
            | "web_search_tool_result"
            | "web_fetch_tool_result"
            | "code_execution_tool_result"
            | "bash_code_execution_tool_result"
            | "text_editor_code_execution_tool_result"
            | "mcp_tool_result" => {
                self.telemetry
                    .record_generation_event_at(now, GenerationKind::Structured);
                // Server result blocks arrive complete -- capture the whole block.
                if let Some(block) = v.get("content_block") {
                    self.current_index = Some(idx);
                    self.current_server_block = Some(block.clone());
                    tracing::debug!(block_type, "Streaming: server result block captured");
                }
            }
            "mcp_tool_use" => {
                self.telemetry
                    .record_generation_event_at(now, GenerationKind::Structured);
                // MCP tool use blocks -- capture the whole block.
                if let Some(block) = v.get("content_block") {
                    self.current_index = Some(idx);
                    self.current_server_block = Some(block.clone());
                    tracing::debug!("Streaming: mcp_tool_use block captured");
                }
            }
            other => {
                tracing::warn!(
                    block_type = other,
                    "Streaming: unknown block type -- may need code update"
                );
            }
        }
    }

    async fn on_block_delta(
        &mut self,
        v: &serde_json::Value,
        chunk_tx: &tokio::sync::mpsc::Sender<super::TokenChunk>,
        now: Instant,
    ) {
        let delta_type = v
            .pointer("/delta/type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        match delta_type {
            "text_delta" => {
                if let Some(text) = v.pointer("/delta/text").and_then(serde_json::Value::as_str) {
                    if !text.is_empty() {
                        self.telemetry
                            .record_generation_event_at(now, GenerationKind::Text);
                        self.telemetry.record_visible_text_at(now);
                    }
                    self.current_text.push_str(text);
                    // Forward token to UI — failures are fine (ephemeral, no subscribers)
                    let _ = chunk_tx
                        .send(super::TokenChunk::Text(text.to_string()))
                        .await;
                }
            }
            "input_json_delta" => {
                if let Some(partial) = v
                    .pointer("/delta/partial_json")
                    .and_then(serde_json::Value::as_str)
                {
                    if !partial.is_empty() {
                        self.telemetry
                            .record_generation_event_at(now, GenerationKind::Tool);
                    }
                    self.current_tool_json.push_str(partial);
                }
            }
            "thinking_delta" => {
                if let Some(delta) = v
                    .pointer("/delta/thinking")
                    .and_then(serde_json::Value::as_str)
                {
                    if !delta.is_empty() {
                        self.telemetry
                            .record_generation_event_at(now, GenerationKind::Reasoning);
                    }
                    self.current_thinking.push_str(delta);
                }
            }
            "signature_delta" => {
                if let Some(signature) = v
                    .pointer("/delta/signature")
                    .and_then(serde_json::Value::as_str)
                {
                    self.current_signature.push_str(signature);
                }
            }
            _ => {}
        }
    }

    fn on_block_stop(&mut self) {
        self.flush_current_block();
    }

    /// Commit whatever block is currently being accumulated.
    /// Called by `on_block_stop` during normal flow, and by `into_response`
    /// as a safety net for truncated streams.
    fn flush_current_block(&mut self) {
        let Some(idx) = self.current_index.take() else {
            return;
        };
        // Server result/mcp blocks captured whole from content_block_start.
        if let Some(block) = self.current_server_block.take() {
            if let Ok(parsed) = serde_json::from_value::<AnthropicContentBlock>(block) {
                self.content_blocks.push((idx, parsed));
            } else {
                tracing::warn!(
                    "Failed to deserialize server block from streaming content_block_start"
                );
            }
            return;
        }
        if self.current_block_kind == CurrentBlockKind::Thinking {
            if !self.current_thinking.is_empty() || !self.current_signature.is_empty() {
                self.content_blocks.push((
                    idx,
                    AnthropicContentBlock::Thinking {
                        thinking: std::mem::take(&mut self.current_thinking),
                        signature: std::mem::take(&mut self.current_signature),
                    },
                ));
            }
            self.current_block_kind = CurrentBlockKind::None;
        } else if self.current_block_kind == CurrentBlockKind::Text {
            if !self.current_text.is_empty() {
                self.content_blocks.push((
                    idx,
                    AnthropicContentBlock::Text {
                        text: self.current_text.clone(),
                        cache_control: None,
                    },
                ));
                self.current_text.clear();
            }
        } else if !self.current_tool_name.is_empty() {
            let input: serde_json::Value = serde_json::from_str(&self.current_tool_json)
                .unwrap_or(serde_json::Value::Object(serde_json::Map::new()));
            let block = if self.current_block_kind == CurrentBlockKind::ServerTool {
                AnthropicContentBlock::ServerToolUse {
                    id: self.current_tool_id.clone(),
                    name: self.current_tool_name.clone(),
                    input,
                }
            } else {
                AnthropicContentBlock::ToolUse {
                    id: self.current_tool_id.clone(),
                    name: self.current_tool_name.clone(),
                    input,
                }
            };
            self.content_blocks.push((idx, block));
            self.current_tool_json.clear();
            self.current_tool_name.clear();
            self.current_tool_id.clear();
            self.current_block_kind = CurrentBlockKind::None;
        }
    }

    fn into_response_with_diagnostics(
        mut self,
        diagnostics: Option<super::sse::SseDiagnostics>,
    ) -> Result<LlmResponse, LlmError> {
        // Flush any in-progress block that never received content_block_stop.
        // This happens when the stream is truncated (e.g. stop_reason=max_tokens):
        // Anthropic sends message_delta + message_stop but skips content_block_stop
        // for the block being generated, so the text/tool_use sits uncommitted.
        self.flush_current_block();
        self.content_blocks.sort_by_key(|(idx, _)| *idx);
        let telemetry = self.telemetry;
        let mut response = normalize_response_with_diagnostics(
            AnthropicResponse {
                id: self.response_id.ok_or_else(|| {
                    LlmError::invalid_response("Anthropic stream omitted message id")
                })?,
                model: self
                    .response_model
                    .ok_or_else(|| LlmError::invalid_response("Anthropic stream omitted model"))?,
                content: self.content_blocks.into_iter().map(|(_, b)| b).collect(),
                stop_reason: self.stop_reason,
                stop_details: self.stop_details,
                usage: AnthropicUsage {
                    input_tokens: self.input_tokens,
                    output_tokens: self.output_tokens,
                    cache_creation_input_tokens: Some(self.cache_creation_tokens),
                    cache_read_input_tokens: Some(self.cache_read_tokens),
                    speed: self.speed,
                },
            },
            diagnostics,
            self.requested_fast,
        )?;
        if self.dropped_thinking_blocks > 0 {
            tracing::debug!(
                dropped_thinking_blocks = self.dropped_thinking_blocks,
                "Anthropic dropped preserved-thinking blocks after prefix mismatch"
            );
        }
        response.usage_observation = self.usage_observation;
        telemetry.attach_success(&mut response);
        Ok(response)
    }
}

fn parse_anthropic_sse_error(v: &serde_json::Value) -> LlmError {
    let error_type = v
        .pointer("/error/type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("error");
    let message = v
        .pointer("/error/message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Anthropic stream error");
    let detail = format!("Anthropic {error_type}: {message}");

    match error_type {
        "overloaded_error" => LlmError::server_overloaded(
            "Anthropic is overloaded for this model. Try a different model or retry later.",
        ),
        "rate_limit_error" => LlmError::rate_limit(detail),
        "authentication_error" | "permission_error" => LlmError::auth(detail),
        "invalid_request_error" => LlmError::invalid_request(detail),
        _ => LlmError::server_error(detail),
    }
}

fn anthropic_http_error(status: u16, headers: &HeaderMap, body: &str) -> LlmError {
    let overloaded = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/type")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .is_some_and(|error_type| error_type == "overloaded_error");

    if status == 529 || overloaded {
        LlmError::server_overloaded_with_retry_after(
            "Anthropic is overloaded for this model. Try a different model or retry later.",
            retry_after_from_headers(headers),
        )
    } else {
        LlmError::from_http_status(status, body)
    }
}

const OFFICIAL_ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/messages";

/// Beta token enabling Anthropic Fast mode (research preview, direct Claude API).
const FAST_MODE_BETA: &str = "fast-mode-2026-02-01";
const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
/// Beta token enabling advanced tool use (tool search).
const ADVANCED_TOOL_USE_BETA: &str = "advanced-tool-use-2025-11-20";

fn count_dropped_thinking_blocks(value: &serde_json::Value) -> u64 {
    value
        .pointer("/input_transformations")
        .or_else(|| value.pointer("/message/input_transformations"))
        .or_else(|| value.pointer("/delta/input_transformations"))
        .and_then(serde_json::Value::as_array)
        .map_or(0, |items| {
            items
                .iter()
                .filter(|item| {
                    item.get("type").and_then(serde_json::Value::as_str) == Some("thinking_dropped")
                })
                .count() as u64
        })
}

fn resolve_anthropic_url(base_url_override: Option<&str>) -> String {
    if let Some(url) = base_url_override {
        url.to_string()
    } else {
        OFFICIAL_ANTHROPIC_URL.to_string()
    }
}

/// True when the request targets the official direct Claude API — either no
/// base-URL override, or an override that is exactly the official endpoint. A
/// compatible/proxy base URL is not official, so route-gated capabilities
/// (Fast mode) must not be advertised or sent there.
pub(crate) fn is_official_anthropic_route(base_url_override: Option<&str>) -> bool {
    base_url_override.is_none_or(|url| url == OFFICIAL_ANTHROPIC_URL)
}

/// True when this request should send Anthropic Fast mode: the resolved
/// effective service tier is Fast, the model supports Fast, and the route is
/// the official Claude API. Effort and speed are independent.
fn is_fast_mode(spec: &ModelSpec, base_url_override: Option<&str>, request: &LlmRequest) -> bool {
    matches!(
        spec.builtin_model(),
        Some(BuiltinModelId::ClaudeOpus55 | BuiltinModelId::ClaudeFable52)
    ) && request.service_tier == super::types::EffectiveServiceTier::Fast
        && is_official_anthropic_route(base_url_override)
}

fn supports_thinking_binding(spec: &ModelSpec, base_url_override: Option<&str>) -> bool {
    matches!(
        spec.builtin_model(),
        Some(
            BuiltinModelId::ClaudeOpus55
                | BuiltinModelId::ClaudeSonnet55
                | BuiltinModelId::ClaudeFable52
                | BuiltinModelId::ClaudeHaiku55
        )
    ) && is_official_anthropic_route(base_url_override)
}

const INLINE_TOOLS_BETA: &str = "inline-tools-2026-09-15";

fn supports_native_tool_changes(spec: &ModelSpec, base_url_override: Option<&str>) -> bool {
    is_official_anthropic_route(base_url_override)
        && matches!(
            spec.builtin_model(),
            Some(BuiltinModelId::ClaudeOpus55 | BuiltinModelId::ClaudeSonnet55)
        )
}

#[cfg(feature = "test-support")]
/// # Errors
/// Rejects invalid continuation history or a request that cannot be serialized.
pub fn render_anthropic_request_for_test(
    spec: &ModelSpec,
    request: &LlmRequest,
) -> Result<serde_json::Value, LlmError> {
    let wire = translate_request_with_tool_policy(
        spec,
        request,
        false,
        supports_thinking_binding(spec, None),
        supports_native_tool_changes(spec, None),
    )?;
    serde_json::to_value(wire)
        .map_err(|_| LlmError::invalid_request("Anthropic test request could not be serialized"))
}

/// Compose the ordered `anthropic-beta` token list for a request. Tool search
/// and Fast mode are independent betas that can both apply; they are joined
/// into one comma-separated header value.
fn anthropic_beta_tokens(
    has_deferred: bool,
    fast_mode: bool,
    thinking_binding: bool,
) -> Vec<&'static str> {
    let mut tokens = Vec::new();
    if has_deferred {
        tokens.push(ADVANCED_TOOL_USE_BETA);
    }
    if fast_mode {
        tokens.push(FAST_MODE_BETA);
    }
    if thinking_binding {
        tokens.push(THINKING_BINDING_BETA);
    }
    tokens
}

/// Complete using Anthropic Messages API with streaming.
///
/// Emits `TokenChunk::Text` events via `chunk_tx` as text tokens arrive,
/// then returns the fully assembled `LlmResponse`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn complete_streaming(
    spec: &ModelSpec,
    request_name: &super::models::RequestModelName,
    auth: &super::ResolvedAuth,
    base_url_override: Option<&str>,
    custom_headers: &[(String, String)],
    request_tags: &BTreeMap<String, String>,
    request: &LlmRequest,
    chunk_tx: &tokio::sync::mpsc::Sender<super::TokenChunk>,
    stream_read_timeout: Duration,
) -> Result<LlmResponse, LlmError> {
    let base_url = resolve_anthropic_url(base_url_override);
    let client = Client::builder()
        .timeout(Duration::from_mins(10))
        .read_timeout(stream_read_timeout)
        .build()
        .map_err(|e| LlmError::network(format!("Failed to create HTTP client: {e}")))?;

    let fast_mode = is_fast_mode(spec, base_url_override, request);
    let thinking_binding = supports_thinking_binding(spec, base_url_override);
    let native_tool_changes = supports_native_tool_changes(spec, base_url_override);
    let mut anthropic_request = translate_request_with_tool_policy(
        spec,
        request,
        fast_mode,
        thinking_binding,
        native_tool_changes,
    )?;
    anthropic_request.model = request_name.as_str().to_owned();
    anthropic_request.stream = Some(true);
    if !request_tags.is_empty() {
        anthropic_request.tags = Some(request_tags.clone());
    }

    let has_deferred = uses_tool_search(spec, request, native_tool_changes);

    if let Some(telemetry) = request.telemetry.as_ref() {
        telemetry
            .attempt_capture
            .set_transport(crate::LlmTransport::HttpSse);
    }

    let mut builder = client.post(&base_url);
    builder = match auth.style {
        super::AuthStyle::ApiKey => builder.header("x-api-key", &auth.credential),
        super::AuthStyle::PlainBearer => {
            builder.header("Authorization", format!("Bearer {}", auth.credential))
        }
    };
    // Tool search and Fast mode are independent betas; compose them into one
    // comma-separated header value so both can apply on the same request.
    let mut beta_tokens = anthropic_beta_tokens(has_deferred, fast_mode, thinking_binding);
    if native_tool_changes {
        beta_tokens.push(INLINE_TOOLS_BETA);
    }
    if !beta_tokens.is_empty() {
        builder = builder.header("anthropic-beta", beta_tokens.join(", "));
    }
    builder = builder
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json");
    builder = apply_source_header(builder, custom_headers);
    let dispatch_at = Instant::now();
    let response = builder.json(&anthropic_request).send().await.map_err(|e| {
        if e.is_timeout() {
            LlmError::network(format!("Request timeout: {e}"))
        } else if e.is_connect() {
            LlmError::network(format!("Connection failed: {e}"))
        } else {
            LlmError::network(format!("Request failed: {e}"))
        }
    })?;

    let status = response.status();
    if !status.is_success() {
        let headers = response.headers().clone();
        let body = response
            .text()
            .await
            .map_err(|e| LlmError::network(format!("Failed to read error response: {e}")))?;
        return Err(anthropic_http_error(status.as_u16(), &headers, &body));
    }

    let mut acc = StreamAccumulator::new(dispatch_at, request, fast_mode);
    let mut sse = super::sse::SseParser::new();
    let mut stream = response.bytes_stream();

    'outer: while let Some(chunk) =
        super::sse::next_sse_chunk(&mut stream, stream_read_timeout).await?
    {
        let events = sse
            .push(&chunk)
            .map_err(|e| LlmError::invalid_response(format!("SSE stream rejected: {e}")))?;
        for event in events {
            if let Err(e) = acc
                .process_event(&event.event_type, &event.data, chunk_tx)
                .await
            {
                tracing::error!(
                    event_type = %event.event_type,
                    data_len = event.data.len(),
                    "SSE event processing failed; dumping parser diagnostics"
                );
                let diagnostics = sse.diagnostics();
                tracing::error!(?diagnostics, "SSE parser diagnostics");
                return Err(e);
            }
            if acc.done {
                break 'outer;
            }
        }
    }

    // Capture diagnostics before finish() consumes the parser.
    let diagnostics = sse.diagnostics();

    // Flush any trailing event (lenient: some gateways omit final blank line)
    for event in sse.finish() {
        acc.process_event(&event.event_type, &event.data, chunk_tx)
            .await?;
    }

    acc.into_response_with_diagnostics(Some(diagnostics))
}

/// Complete using Anthropic Messages API
#[allow(clippy::too_many_arguments)]
pub async fn complete(
    spec: &ModelSpec,
    request_name: &super::models::RequestModelName,
    auth: &super::ResolvedAuth,
    base_url_override: Option<&str>,
    custom_headers: &[(String, String)],
    request_tags: &BTreeMap<String, String>,
    request: &LlmRequest,
) -> Result<LlmResponse, LlmError> {
    let base_url = resolve_anthropic_url(base_url_override);

    if let Some(telemetry) = request.telemetry.as_ref() {
        telemetry
            .attempt_capture
            .set_transport(crate::LlmTransport::HttpJson);
    }

    let client = Client::builder()
        .timeout(Duration::from_mins(5))
        .build()
        .map_err(|e| LlmError::network(format!("Failed to create HTTP client: {e}")))?;

    let fast_mode = is_fast_mode(spec, base_url_override, request);
    let thinking_binding = supports_thinking_binding(spec, base_url_override);
    let native_tool_changes = supports_native_tool_changes(spec, base_url_override);
    let mut anthropic_request = translate_request_with_tool_policy(
        spec,
        request,
        fast_mode,
        thinking_binding,
        native_tool_changes,
    )?;
    anthropic_request.model = request_name.as_str().to_owned();
    if !request_tags.is_empty() {
        anthropic_request.tags = Some(request_tags.clone());
    }

    let has_deferred = uses_tool_search(spec, request, native_tool_changes);

    let mut builder = client.post(&base_url);
    builder = match auth.style {
        super::AuthStyle::ApiKey => builder.header("x-api-key", &auth.credential),
        super::AuthStyle::PlainBearer => {
            builder.header("Authorization", format!("Bearer {}", auth.credential))
        }
    };
    let mut beta_tokens = anthropic_beta_tokens(has_deferred, fast_mode, thinking_binding);
    if native_tool_changes {
        beta_tokens.push(INLINE_TOOLS_BETA);
    }
    if !beta_tokens.is_empty() {
        builder = builder.header("anthropic-beta", beta_tokens.join(", "));
    }
    builder = builder
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json");
    builder = apply_source_header(builder, custom_headers);
    let response = builder.json(&anthropic_request).send().await.map_err(|e| {
        if e.is_timeout() {
            LlmError::network(format!("Request timeout: {e}"))
        } else if e.is_connect() {
            LlmError::network(format!("Connection failed: {e}"))
        } else {
            LlmError::network(format!("Request failed: {e}"))
        }
    })?;

    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .text()
        .await
        .map_err(|e| LlmError::network(format!("Failed to read response: {e}")))?;

    if !status.is_success() {
        return Err(anthropic_http_error(status.as_u16(), &headers, &body));
    }

    let response_value: serde_json::Value = serde_json::from_str(&body).map_err(|e| {
        LlmError::invalid_response(format!(
            "Failed to parse Anthropic response JSON ({e}); response body withheld"
        ))
    })?;
    let dropped = count_dropped_thinking_blocks(&response_value);
    if dropped > 0 {
        tracing::debug!(
            dropped_thinking_blocks = dropped,
            "Anthropic dropped preserved-thinking blocks"
        );
    }
    let anthropic_response: AnthropicResponse =
        serde_json::from_value(response_value).map_err(|e| {
            LlmError::invalid_response(format!(
                "Failed to parse Anthropic response JSON ({e}); response body withheld"
            ))
        })?;

    normalize_response_with_diagnostics(anthropic_response, None, fast_mode)
}

#[cfg(test)]
fn translate_request(
    spec: &super::ModelSpec,
    request: &LlmRequest,
    fast_mode: bool,
    thinking_binding: bool,
) -> Result<AnthropicRequest, LlmError> {
    translate_request_with_tool_policy(spec, request, fast_mode, thinking_binding, false)
}

fn translate_request_with_tool_policy(
    spec: &super::ModelSpec,
    request: &LlmRequest,
    fast_mode: bool,
    thinking_binding: bool,
    native_tool_changes: bool,
) -> Result<AnthropicRequest, LlmError> {
    let mut system: Vec<AnthropicSystemBlock> = request
        .system
        .iter()
        .map(|s| AnthropicSystemBlock {
            r#type: "text".to_string(),
            text: s.text.clone(),
            cache_control: if s.cache {
                Some(CacheControl {
                    r#type: "ephemeral".to_string(),
                })
            } else {
                None
            },
        })
        .collect();

    let mut messages: Vec<AnthropicMessage> =
        request.messages.iter().map(translate_message).collect();
    if let Some(payload) = &request.provider_replay {
        apply_provider_replay(&request.messages, &mut messages, payload)?;
    }

    let declarations = anthropic_declarations(request, native_tool_changes);
    let has_deferred = uses_tool_search(spec, request, native_tool_changes);

    let tool_count = declarations.len();
    let mut tools: Vec<AnthropicToolEntry> = declarations
        .iter()
        .enumerate()
        .map(|(i, t)| {
            // Place cache_control on the last tool to cache the entire tools prefix.
            // If tool search is appended after, it becomes the last entry and we skip
            // caching here (tool search entry can't carry cache_control).
            let is_last = i == tool_count - 1 && !has_deferred;
            AnthropicToolEntry::Function(AnthropicFunctionTool {
                name: t.name.clone(),
                description: t.description.clone(),
                input_schema: t.input_schema.clone(),
                defer_loading: if has_deferred { t.defer_loading } else { false },
                cache_control: if is_last {
                    Some(CacheControl {
                        r#type: "ephemeral".to_string(),
                    })
                } else {
                    None
                },
            })
        })
        .collect();

    // Inject tool search tool when deferred tools exist
    if has_deferred {
        tools.push(AnthropicToolEntry::ToolSearch(AnthropicToolSearchTool {
            r#type: TOOL_SEARCH_VARIANT.to_string(),
            name: TOOL_SEARCH_NAME.to_string(),
        }));
    }

    set_history_cache_breakpoint(&mut messages);

    if native_tool_changes {
        messages = insert_tool_changes(request, messages)?;
    }
    validate_tool_search_references(declarations, &messages)?;
    if (native_tool_changes && native_policy_needs_advisory(&request.tool_availability))
        || (!native_tool_changes
            && request
                .tool_availability
                .declarations()
                .iter()
                .any(|tool| !request.tool_availability.is_callable(&tool.name)))
    {
        system.push(AnthropicSystemBlock {
            r#type: "text".into(),
            text: tool_advisory(&request.tool_availability),
            cache_control: None,
        });
        tracing::debug!("Anthropic route uses advisory tool restrictions with execution admission");
    }

    Ok(AnthropicRequest {
        model: spec.default_request_name.as_str().to_owned(),
        thinking: thinking_binding.then_some(AnthropicThinkingConfig {
            r#type: "adaptive",
            block_binding: AnthropicBlockBinding {
                prefix_mismatch_behavior: "drop_block",
            },
        }),
        max_tokens: request.max_tokens,
        system,
        messages,
        tools: if tools.is_empty() { None } else { Some(tools) },
        output_config: request
            .effective_effort
            .explicit_level()
            .map(explicit_anthropic_effort),
        // Fast mode: top-level `speed: "fast"`; Standard omits the field.
        // Independent of effort and of the beta-header composition.
        speed: if fast_mode {
            Some("fast".to_string())
        } else {
            None
        },
        stream: None,
        tags: None,
    })
}

fn set_history_cache_breakpoint(messages: &mut [AnthropicMessage]) {
    if let Some(last_user) = messages.iter_mut().rev().find(|m| m.role == "user") {
        if let Some(
            AnthropicContentBlock::Text { cache_control, .. }
            | AnthropicContentBlock::Image { cache_control, .. }
            | AnthropicContentBlock::ToolResult { cache_control, .. },
        ) = last_user.content.last_mut()
        {
            *cache_control = Some(CacheControl {
                r#type: "ephemeral".to_string(),
            });
        }
    }
}

fn validate_tool_search_references(
    declarations: &[super::types::ToolDefinition],
    messages: &[AnthropicMessage],
) -> Result<(), LlmError> {
    let mut defined: std::collections::BTreeSet<&str> = declarations
        .iter()
        .map(|definition| definition.name.as_str())
        .collect();
    for message in messages {
        for block in &message.content {
            if let AnthropicContentBlock::ToolAddition {
                tool: AnthropicChangedTool::ToolDefinition { definition },
            } = block
            {
                defined.insert(definition.name.as_str());
            }
            if let AnthropicContentBlock::ToolSearchToolResult { content, .. } = block {
                if content
                    .tool_references
                    .iter()
                    .any(|reference| !defined.contains(reference.tool_name.as_str()))
                {
                    return Err(LlmError::invalid_request(
                            "Historical Anthropic tool-search references need authentic tool definitions. Reconnect the tool catalog before resuming this conversation.",
                        ));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn native_policy_needs_advisory(availability: &ToolAvailability) -> bool {
    let mut offered: std::collections::BTreeSet<_> = availability
        .anthropic_initial_declarations()
        .iter()
        .map(|definition| definition.name.clone())
        .collect();
    for event in availability.anthropic_changes() {
        match &event.change {
            ToolChange::Addition(definition) => {
                offered.insert(definition.name.clone());
            }
            ToolChange::Removal { name } => {
                offered.remove(name);
            }
        }
    }
    &offered != availability.callable_names()
}

fn anthropic_declarations(request: &LlmRequest, native: bool) -> &[super::types::ToolDefinition] {
    if native {
        request.tool_availability.anthropic_initial_declarations()
    } else {
        request.tool_availability.declarations()
    }
}

fn uses_tool_search(spec: &ModelSpec, request: &LlmRequest, native: bool) -> bool {
    spec.supports_tool_search
        && (anthropic_declarations(request, native)
            .iter()
            .any(|definition| definition.defer_loading)
            || request.messages.iter().any(|message| {
                message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::ToolSearchToolResult { .. }))
            }))
}

pub(crate) fn tool_advisory(availability: &ToolAvailability) -> String {
    format!(
        "The currently callable client tools are: {}. Other declared tools are retained only for historical context and must not be called; execution will return an unavailable error.",
        serde_json::to_string(availability.callable_names()).expect("tool names serialize"),
    )
}

fn insert_tool_changes(
    request: &LlmRequest,
    messages: Vec<AnthropicMessage>,
) -> Result<Vec<AnthropicMessage>, LlmError> {
    let changes = request.tool_availability.anthropic_changes();
    let mut positioned = BTreeMap::<usize, Vec<AnthropicContentBlock>>::new();
    for change in changes {
        let index = request
            .messages
            .iter()
            .position(|message| {
                message.source_message_id.as_deref() == Some(change.after_message_id.as_str())
            })
            .ok_or_else(|| {
                LlmError::invalid_request(
                    "Anthropic tool-change anchor is absent from projected history",
                )
            })?;
        if messages[index].role != "user"
            || messages
                .get(index + 1)
                .is_some_and(|next| next.role != "assistant")
        {
            return Err(LlmError::invalid_request("Anthropic tool change requires a user turn followed by an assistant turn or end of input"));
        }
        let block = match &change.change {
            ToolChange::Removal { name } => AnthropicContentBlock::ToolRemoval {
                tool: AnthropicChangedTool::ToolReference { name: name.clone() },
            },
            ToolChange::Addition(definition) => AnthropicContentBlock::ToolAddition {
                tool: AnthropicChangedTool::ToolDefinition {
                    definition: AnthropicFunctionTool {
                        name: definition.name.clone(),
                        description: definition.description.clone(),
                        input_schema: definition.input_schema.clone(),
                        defer_loading: false,
                        cache_control: None,
                    },
                },
            },
        };
        positioned.entry(index).or_default().push(block);
    }
    let mut projected = Vec::with_capacity(messages.len() + positioned.len());
    for (index, message) in messages.into_iter().enumerate() {
        projected.push(message);
        if let Some(content) = positioned.remove(&index) {
            projected.push(AnthropicMessage {
                role: "system".into(),
                content,
            });
        }
    }
    Ok(projected)
}

fn apply_provider_replay(
    source_messages: &[LlmMessage],
    wire_messages: &mut [AnthropicMessage],
    payload: &phoenix_core::domain::provider_replay::AnthropicReplayPayload,
) -> Result<(), LlmError> {
    use phoenix_core::domain::provider_replay::AnthropicPrivateBlock;
    for set in &payload.response_sets {
        let index = source_messages
            .iter()
            .position(|message| message.source_message_id.as_deref() == Some(&set.owner_message_id))
            .ok_or_else(|| {
                LlmError::invalid_request(format!(
                    "active Anthropic replay owner '{}' is absent from projected history",
                    set.owner_message_id
                ))
            })?;
        let source = &source_messages[index];
        if source.role != MessageRole::Assistant || source.content != set.public_content {
            return Err(LlmError::invalid_request(format!(
                "active Anthropic replay owner '{}' was removed or rewritten",
                set.owner_message_id
            )));
        }
        let wire = &mut wire_messages[index].content;
        for block in &set.private_blocks {
            let ordinal = block.index().0;
            if ordinal > wire.len() {
                return Err(LlmError::invalid_request(format!(
                    "Anthropic replay block ordinal {ordinal} exceeds owner content length {}",
                    wire.len()
                )));
            }
            let private = match block {
                AnthropicPrivateBlock::Thinking {
                    thinking,
                    signature,
                    ..
                } => AnthropicContentBlock::Thinking {
                    thinking: thinking.clone(),
                    signature: signature.clone(),
                },
                AnthropicPrivateBlock::RedactedThinking { data, .. } => {
                    AnthropicContentBlock::RedactedThinking { data: data.clone() }
                }
            };
            wire.insert(ordinal, private);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // single-pass per-variant mapping; splitting would add indirection without clarity
pub(crate) fn translate_message(msg: &LlmMessage) -> AnthropicMessage {
    let role = match msg.role {
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
    };

    let content: Vec<AnthropicContentBlock> = msg
        .content
        .iter()
        .map(|block| match block {
            ContentBlock::Text { text } => AnthropicContentBlock::Text {
                text: text.clone(),
                cache_control: None,
            },
            ContentBlock::Image { source } => {
                let ImageSource::Base64 { media_type, data } = source;
                AnthropicContentBlock::Image {
                    source: AnthropicImageSource {
                        r#type: "base64".to_string(),
                        media_type: media_type.clone(),
                        data: data.clone(),
                    },
                    cache_control: None,
                }
            }
            ContentBlock::ToolUse { id, name, input } => AnthropicContentBlock::ToolUse {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
            },
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                images,
                is_error,
            } => {
                let wire_content = if images.is_empty() {
                    serde_json::Value::String(content.clone())
                } else {
                    let mut blocks = vec![serde_json::json!({"type": "text", "text": content})];
                    for img in images {
                        let ImageSource::Base64 { media_type, data } = img;
                        blocks.push(serde_json::json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": media_type,
                                "data": data
                            }
                        }));
                    }
                    serde_json::Value::Array(blocks)
                };
                AnthropicContentBlock::ToolResult {
                    tool_use_id: tool_use_id.clone(),
                    content: wire_content,
                    is_error: *is_error,
                    cache_control: None,
                }
            }
            // Server-handled blocks: round-trip back to their Anthropic wire types.
            ContentBlock::ServerToolUse { id, name, input } => {
                AnthropicContentBlock::ServerToolUse {
                    id: id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                }
            }
            ContentBlock::ToolSearchToolResult {
                tool_use_id,
                content,
            } => AnthropicContentBlock::ToolSearchToolResult {
                tool_use_id: tool_use_id.clone(),
                content: content.clone(),
            },
            ContentBlock::WebSearchToolResult {
                tool_use_id,
                content,
            } => AnthropicContentBlock::WebSearchToolResult {
                tool_use_id: tool_use_id.clone(),
                content: content.clone(),
            },
            ContentBlock::WebFetchToolResult {
                tool_use_id,
                content,
            } => AnthropicContentBlock::WebFetchToolResult {
                tool_use_id: tool_use_id.clone(),
                content: content.clone(),
            },
            ContentBlock::CodeExecutionToolResult {
                tool_use_id,
                content,
            } => AnthropicContentBlock::CodeExecutionToolResult {
                tool_use_id: tool_use_id.clone(),
                content: content.clone(),
            },
            ContentBlock::BashCodeExecutionToolResult {
                tool_use_id,
                content,
            } => AnthropicContentBlock::BashCodeExecutionToolResult {
                tool_use_id: tool_use_id.clone(),
                content: content.clone(),
            },
            ContentBlock::TextEditorCodeExecutionToolResult {
                tool_use_id,
                content,
            } => AnthropicContentBlock::TextEditorCodeExecutionToolResult {
                tool_use_id: tool_use_id.clone(),
                content: content.clone(),
            },
            ContentBlock::McpToolUse {
                id,
                name,
                server_name,
                input,
            } => AnthropicContentBlock::McpToolUse {
                id: id.clone(),
                name: name.clone(),
                server_name: server_name.clone(),
                input: input.clone(),
            },
            ContentBlock::McpToolResult {
                tool_use_id,
                is_error,
                content,
            } => AnthropicContentBlock::McpToolResult {
                tool_use_id: tool_use_id.clone(),
                is_error: *is_error,
                content: content.clone(),
            },
        })
        .collect();

    AnthropicMessage {
        role: role.to_string(),
        content,
    }
}

#[allow(clippy::too_many_lines)] // single-pass per-variant mapping; splitting would add indirection without clarity
#[cfg(test)]
pub(crate) fn normalize_response(resp: AnthropicResponse) -> Result<LlmResponse, LlmError> {
    normalize_response_with_diagnostics(resp, None, false)
}

#[allow(clippy::too_many_lines)]
fn normalize_response_with_diagnostics(
    resp: AnthropicResponse,
    sse_diagnostics: Option<super::sse::SseDiagnostics>,
    expected_fast: bool,
) -> Result<LlmResponse, LlmError> {
    // Validate the echoed effective speed for both streaming and non-streaming
    // success. A present-but-unknown value is a contract violation, not success.
    validate_usage_speed(resp.usage.speed.as_deref(), expected_fast)?;

    let mut content = Vec::new();
    let mut private_blocks = Vec::new();
    let response_identity = AnthropicResponseIdentity {
        response_id: resp.id,
        model: resp.model,
    };

    for (index, block) in resp.content.into_iter().enumerate() {
        match block {
            AnthropicContentBlock::Text { text, .. } => {
                if !text.is_empty() {
                    content.push(ContentBlock::Text { text });
                }
            }
            AnthropicContentBlock::ToolUse { id, name, input } => {
                content.push(ContentBlock::ToolUse { id, name, input });
            }
            AnthropicContentBlock::Thinking {
                thinking,
                signature,
            } => {
                if signature.is_empty() {
                    return Err(LlmError::invalid_response(
                        "Anthropic thinking block omitted its signature",
                    ));
                }
                private_blocks.push(AnthropicPrivateBlock::Thinking {
                    index: ContentIndex(index),
                    thinking,
                    signature,
                });
            }
            AnthropicContentBlock::RedactedThinking { data } => {
                if data.is_empty() {
                    return Err(LlmError::invalid_response(
                        "Anthropic redacted thinking block omitted its data",
                    ));
                }
                private_blocks.push(AnthropicPrivateBlock::RedactedThinking {
                    index: ContentIndex(index),
                    data,
                });
            }
            AnthropicContentBlock::Image { .. } => {
                return Err(LlmError::invalid_response(
                    "Unexpected image block in Anthropic response",
                ));
            }
            AnthropicContentBlock::ToolResult { .. } => {
                return Err(LlmError::invalid_response(
                    "Unexpected tool_result block in Anthropic response",
                ));
            }
            // Server-handled blocks: preserved in history for multi-turn correctness.
            AnthropicContentBlock::ServerToolUse { id, name, input } => {
                tracing::debug!(name = %name, "Server tool use in response");
                content.push(ContentBlock::ServerToolUse { id, name, input });
            }
            AnthropicContentBlock::ToolSearchToolResult {
                tool_use_id,
                content: c,
            } => {
                tracing::debug!("Tool search result in response");
                content.push(ContentBlock::ToolSearchToolResult {
                    tool_use_id,
                    content: c,
                });
            }
            AnthropicContentBlock::WebSearchToolResult {
                tool_use_id,
                content: c,
            } => {
                tracing::debug!("Web search tool result in response");
                content.push(ContentBlock::WebSearchToolResult {
                    tool_use_id,
                    content: c,
                });
            }
            AnthropicContentBlock::WebFetchToolResult {
                tool_use_id,
                content: c,
            } => {
                tracing::debug!("Web fetch tool result in response");
                content.push(ContentBlock::WebFetchToolResult {
                    tool_use_id,
                    content: c,
                });
            }
            AnthropicContentBlock::CodeExecutionToolResult {
                tool_use_id,
                content: c,
            } => {
                tracing::debug!("Code execution tool result in response");
                content.push(ContentBlock::CodeExecutionToolResult {
                    tool_use_id,
                    content: c,
                });
            }
            AnthropicContentBlock::BashCodeExecutionToolResult {
                tool_use_id,
                content: c,
            } => {
                tracing::debug!("Bash code execution tool result in response");
                content.push(ContentBlock::BashCodeExecutionToolResult {
                    tool_use_id,
                    content: c,
                });
            }
            AnthropicContentBlock::TextEditorCodeExecutionToolResult {
                tool_use_id,
                content: c,
            } => {
                tracing::debug!("Text editor code execution tool result in response");
                content.push(ContentBlock::TextEditorCodeExecutionToolResult {
                    tool_use_id,
                    content: c,
                });
            }
            AnthropicContentBlock::McpToolUse {
                id,
                name,
                server_name,
                input,
            } => {
                tracing::debug!(name = %name, server = %server_name, "MCP tool use in response");
                content.push(ContentBlock::McpToolUse {
                    id,
                    name,
                    server_name,
                    input,
                });
            }
            AnthropicContentBlock::McpToolResult {
                tool_use_id,
                is_error,
                content: c,
            } => {
                tracing::debug!("MCP tool result in response");
                content.push(ContentBlock::McpToolResult {
                    tool_use_id,
                    is_error,
                    content: c,
                });
            }
            AnthropicContentBlock::Unknown => {
                // Anthropic added a new block type we don't know about.
                // Log loudly -- this needs a code update.
                tracing::error!(
                    "Unknown Anthropic content block type encountered. \
                     This likely means a new server tool type was added to the API. \
                     Update AnthropicContentBlock enum to handle it."
                );
            }
            AnthropicContentBlock::ToolAddition { .. }
            | AnthropicContentBlock::ToolRemoval { .. } => {
                return Err(LlmError::invalid_response(
                    "Anthropic returned request-only tool-change blocks",
                ));
            }
        }
    }

    if resp.stop_reason.as_deref() == Some("refusal") {
        let category = resp
            .stop_details
            .as_ref()
            .and_then(|details| details.category.as_deref());
        let message = category.map_or_else(
            || "Anthropic refused the request under its safety policy.".to_string(),
            |category| {
                format!("Anthropic refused the request under its safety policy ({category}).")
            },
        );
        return Err(LlmError::prompt_rejected(message));
    }

    // stop_reason=max_tokens is a budget-limited stop (REQ-LLM-006c): the model
    // reached the request's output-token budget. Terminal for auto-retry, user
    // resumable, distinct from context_window_exceeded and from a retryable
    // fault. Checked before any partial tool_use is parsed into a tool call, so
    // a truncated tool call is discarded and never dispatched; already-streamed
    // visible text stays in the ephemeral client buffer. The assembled
    // streaming response carries the same stop_reason, so a max_tokens stream is
    // governed here rather than by the SSE-error discard path.
    if resp.stop_reason.as_deref() == Some("max_tokens") {
        return Err(LlmError::output_tokens_exhausted(
            "Anthropic stopped at its output token budget before finishing",
        ));
    }

    let end_turn = resp.stop_reason.as_deref() == Some("end_turn");

    // Check if content has any client-actionable blocks. Server blocks
    // (ServerToolUse, ToolSearchToolResult, etc.) are preserved in content
    // for history fidelity but don't satisfy the "non-empty" guard -- a
    // response with only server blocks and stop_reason="tool_use" would
    // leave the state machine with nothing to execute.
    let has_client_content = content
        .iter()
        .any(|b| matches!(b, ContentBlock::Text { .. } | ContentBlock::ToolUse { .. }));

    // Empty content with end_turn is valid and documented Anthropic behavior:
    // the model completed a tool call loop with nothing further to say.
    // Let it through as content: [] -- the state machine handles this by
    // transitioning to Idle without persisting an empty agent message.
    //
    // Empty content WITHOUT end_turn is genuinely unexpected — most likely a
    // gateway issue (e.g. the exe.dev gateway rejecting an unsupported beta
    // header and returning an empty stream). Treat as a retryable server error
    // and emit SSE diagnostics to distinguish gateway bugs from client bugs.
    if !has_client_content && !end_turn {
        if sse_diagnostics.is_none() {
            tracing::warn!(
                stop_reason = ?resp.stop_reason,
                output_tokens = resp.usage.output_tokens,
                "Anthropic returned empty content without end_turn"
            );
        } else {
            tracing::error!(
                stop_reason = ?resp.stop_reason,
                output_tokens = resp.usage.output_tokens,
                "Anthropic returned empty content without end_turn; SSE diagnostics follow"
            );
            tracing::error!(?sse_diagnostics, "Anthropic SSE ended without content");
        }
        return Err(LlmError::server_error(format!(
            "Anthropic returned empty response (no content or tool calls, stop_reason={:?}, output_tokens={})",
            resp.stop_reason, resp.usage.output_tokens
        )));
    }

    if content.is_empty() {
        tracing::debug!(
            stop_reason = ?resp.stop_reason,
            output_tokens = resp.usage.output_tokens,
            "Anthropic end_turn with empty content -- model has nothing to say"
        );
    }

    let has_tool_use = content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolUse { .. }));
    let provider_replay = if has_tool_use && !private_blocks.is_empty() {
        Some(ProviderReplayUpdate::Anthropic(
            AnthropicResponseSet::with_public_content(
                response_identity,
                content.clone(),
                private_blocks,
            )
            .map_err(|error| LlmError::invalid_response(error.to_string()))?,
        ))
    } else if has_tool_use {
        None
    } else {
        Some(ProviderReplayUpdate::Clear)
    };

    let mut response = LlmResponse::non_streaming(
        content,
        end_turn,
        Usage {
            input_tokens: resp.usage.input_tokens,
            output_tokens: resp.usage.output_tokens,
            reasoning_tokens: None,
            cache_creation_tokens: resp.usage.cache_creation_input_tokens.unwrap_or(0),
            cache_read_tokens: resp.usage.cache_read_input_tokens.unwrap_or(0),
        },
    );
    response.usage_observation = UsageObservation {
        input_total: resp.usage.cache_creation_input_tokens.is_some()
            && resp.usage.cache_read_input_tokens.is_some(),
        output: true,
        cache_write: resp.usage.cache_creation_input_tokens.is_some(),
        cache_read: resp.usage.cache_read_input_tokens.is_some(),
    };
    response.provider_replay = provider_replay;
    Ok(response)
}

fn explicit_anthropic_effort(effort: ModelEffort) -> AnthropicOutputConfig {
    AnthropicOutputConfig { effort }
}

// Anthropic API types

#[derive(Debug, Serialize)]
struct AnthropicRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<AnthropicThinkingConfig>,
    model: String,
    max_tokens: u32,
    system: Vec<AnthropicSystemBlock>,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<AnthropicToolEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<AnthropicOutputConfig>,
    /// Anthropic Fast mode selector. `Some("fast")` on a Fast request; omitted
    /// for Standard. Direct provider APIs reject unknown fields, so this is set
    /// only on the official route (gated upstream).
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
    /// Free-form metadata forwarded to the gateway/proxy in front of the
    /// model. Phoenix does not interpret these — they're a pass-through
    /// channel for request-scoped instructions a proxy may consume (e.g.
    /// routing, telemetry, compliance flags). Direct provider APIs reject
    /// unknown top-level fields, so this is set only when a gateway is
    /// configured; the field is omitted from the wire when empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Serialize)]
struct AnthropicThinkingConfig {
    r#type: &'static str,
    block_binding: AnthropicBlockBinding,
}

#[derive(Debug, Serialize)]
struct AnthropicBlockBinding {
    prefix_mismatch_behavior: &'static str,
}

#[derive(Debug, Serialize)]
struct AnthropicOutputConfig {
    effort: ModelEffort,
}

#[derive(Debug, Serialize)]
struct AnthropicSystemBlock {
    r#type: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CacheControl {
    r#type: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct AnthropicMessage {
    pub(crate) role: String,
    pub(crate) content: Vec<AnthropicContentBlock>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum AnthropicContentBlock {
    ToolAddition {
        tool: AnthropicChangedTool,
    },
    ToolRemoval {
        tool: AnthropicChangedTool,
    },
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    Image {
        source: AnthropicImageSource,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        /// String for text-only results; array of content blocks when images are present.
        content: serde_json::Value,
        #[serde(default)]
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    RedactedThinking {
        data: String,
    },
    /// Server-side tool invocation (tool search, web search, code execution).
    /// Handled by Anthropic -- Phoenix preserves these for multi-turn history.
    ServerToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolSearchToolResult {
        tool_use_id: String,
        content: super::types::ToolSearchResultContent,
    },
    WebSearchToolResult {
        tool_use_id: String,
        content: serde_json::Value,
    },
    WebFetchToolResult {
        tool_use_id: String,
        content: serde_json::Value,
    },
    CodeExecutionToolResult {
        tool_use_id: String,
        content: serde_json::Value,
    },
    BashCodeExecutionToolResult {
        tool_use_id: String,
        content: serde_json::Value,
    },
    TextEditorCodeExecutionToolResult {
        tool_use_id: String,
        content: serde_json::Value,
    },
    McpToolUse {
        id: String,
        name: String,
        server_name: String,
        input: serde_json::Value,
    },
    McpToolResult {
        tool_use_id: String,
        #[serde(default)]
        is_error: bool,
        content: serde_json::Value,
    },
    /// Catch-all for truly unknown block types. Triggers a loud error in
    /// `normalize_response` -- this means the API added something we need to handle.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct AnthropicImageSource {
    pub(crate) r#type: String,
    pub(crate) media_type: String,
    pub(crate) data: String,
}

const TOOL_SEARCH_VARIANT: &str = "tool_search_tool_regex_20251119";
const TOOL_SEARCH_NAME: &str = "tool_search_tool_regex";

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum AnthropicToolEntry {
    Function(AnthropicFunctionTool),
    ToolSearch(AnthropicToolSearchTool),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct AnthropicFunctionTool {
    name: String,
    description: String,
    input_schema: serde_json::Value,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    defer_loading: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum AnthropicChangedTool {
    ToolReference { name: String },
    ToolDefinition { definition: AnthropicFunctionTool },
}

#[derive(Debug, Serialize)]
struct AnthropicToolSearchTool {
    r#type: String,
    name: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct AnthropicResponse {
    pub(crate) id: String,
    pub(crate) model: String,
    pub(crate) content: Vec<AnthropicContentBlock>,
    pub(crate) stop_reason: Option<String>,
    #[serde(default)]
    pub(crate) stop_details: Option<AnthropicStopDetails>,
    pub(crate) usage: AnthropicUsage,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct AnthropicStopDetails {
    #[serde(default)]
    pub(crate) category: Option<String>,
}

#[derive(Debug, Deserialize)]
#[allow(clippy::struct_field_names)] // matches Anthropic API
pub(crate) struct AnthropicUsage {
    pub(crate) input_tokens: u64,
    pub(crate) output_tokens: u64,
    pub(crate) cache_creation_input_tokens: Option<u64>,
    pub(crate) cache_read_input_tokens: Option<u64>,
    /// Effective request speed echoed by Anthropic (`"standard"` | `"fast"`).
    /// Observational only: the pricing authority is Phoenix's persisted
    /// per-turn effective request speed, not this field. Absent on models and
    /// routes that do not report it.
    #[serde(default)]
    pub(crate) speed: Option<String>,
}

/// Validate an Anthropic `usage.speed` value. `None` is allowed (field absent).
/// A present value must be one of the documented tokens; anything else is a
/// contract violation and rejected so a malformed response cannot be silently
/// treated as success.
fn validate_usage_speed(speed: Option<&str>, expected_fast: bool) -> Result<(), LlmError> {
    match (expected_fast, speed) {
        (true, Some("fast")) | (false, None | Some("standard")) => Ok(()),
        (_, Some("standard" | "fast")) | (true, None) => Err(LlmError::invalid_response(format!(
            "Anthropic response usage.speed {speed:?} disagrees with requested {} speed",
            if expected_fast { "fast" } else { "standard" }
        ))),
        (_, Some(other)) => Err(LlmError::invalid_response(format!(
            "Anthropic response reported unknown usage.speed {other:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headers::has_custom_source_header;
    use crate::models::{ModelBackend, ModelSpec};
    use crate::types::{LlmRequest, PromptCacheKey, ToolDefinition};

    #[test]
    fn generic_anthropic_invalid_request_allows_manual_recovery() {
        let error = parse_anthropic_sse_error(&serde_json::json!({
            "error": {
                "type": "invalid_request_error",
                "message": "unsupported request parameter"
            }
        }));

        assert_eq!(error.kind, crate::LlmErrorKind::InvalidRequest);
        assert!(!error.kind.is_auto_retryable());
        assert!(error.kind.is_user_resumable());
    }

    fn test_spec(supports_tool_search: bool) -> ModelSpec {
        ModelSpec {
            id: "test-model".into(),
            default_request_name: "test-model-api".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "test".into(),
            context_window: 200_000,
            max_output_tokens: 64_000,
            recommended: false,
            supports_tool_search,
            source: crate::models::ModelSource::BuiltIn,
            effort_capabilities: crate::models::EffortCapabilities::unknown(),
            service_tier_capabilities: crate::models::ServiceTierCapabilities::Unsupported,
        }
    }

    fn test_request_with_tools() -> LlmRequest {
        LlmRequest {
            system: vec![],
            messages: vec![],
            provider_replay: None,
            output_replay: vec![],
            tool_availability: ToolAvailability::all(vec![
                ToolDefinition {
                    name: "bash".into(),
                    description: "Run a bash command".into(),
                    input_schema: serde_json::json!({"type": "object"}),
                    defer_loading: false,
                },
                ToolDefinition {
                    name: "mcp_tool".into(),
                    description: "An MCP tool".into(),
                    input_schema: serde_json::json!({"type": "object"}),
                    defer_loading: true,
                },
            ]),
            max_tokens: 16_384,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::EffectiveServiceTier::Standard,
            telemetry: None,
            cache_key: PromptCacheKey::ephemeral(),
        }
    }

    fn test_request() -> LlmRequest {
        LlmRequest {
            system: vec![],
            messages: vec![],
            provider_replay: None,
            output_replay: vec![],
            tool_availability: ToolAvailability::all(vec![]),
            max_tokens: 16_384,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::EffectiveServiceTier::Standard,
            telemetry: None,
            cache_key: PromptCacheKey::ephemeral(),
        }
    }

    #[test]
    fn counting_declines_unsupported_image_and_document_sources() {
        for kind in ["image", "document"] {
            for source in ["url", "file"] {
                assert!(!count_sources_supported(
                    &serde_json::json!({"messages":[{"content":[{"type":kind,"source":{"type":source}}]}]})
                ));
            }
            assert!(count_sources_supported(
                &serde_json::json!({"messages":[{"content":[{"type":kind,"source":{"type":"base64","data":"AA=="}}]}]})
            ));
        }
    }

    #[tokio::test]
    async fn counting_declines_whole_native_server_tool_request() {
        let request = test_request_with_tools();
        let auth = super::super::ResolvedAuth {
            credential: "unused-test".into(),
            style: super::super::AuthStyle::ApiKey,
        };
        let count = count_input(&test_spec(true), &"test-wire".into(), &auth, &[], &request)
            .await
            .unwrap();
        assert_eq!(count, None);
    }

    fn tool_policy_request() -> LlmRequest {
        let mut request = test_request_with_tools();
        request.messages = vec![LlmMessage {
            source_message_id: Some("user-policy-anchor".into()),
            role: MessageRole::User,
            content: vec![ContentBlock::text("Continue")],
        }];
        request
    }

    #[test]
    fn native_tool_changes_require_known_model_and_official_route() {
        let mut spec = test_spec(true);
        spec.id = "claude-opus-5-5".into();
        assert!(supports_native_tool_changes(&spec, None));
        assert!(supports_native_tool_changes(
            &spec,
            Some(OFFICIAL_ANTHROPIC_URL)
        ));
        assert!(!supports_native_tool_changes(
            &spec,
            Some("https://proxy.example/v1/messages")
        ));
        spec.id = "claude-sonnet-5-5".into();
        assert!(supports_native_tool_changes(&spec, None));
        spec.id = "claude-sonnet-5".into();
        assert!(!supports_native_tool_changes(&spec, None));
    }

    #[test]
    fn native_withdrawal_keeps_prefix_and_replays_original_position() {
        use phoenix_core::domain::tool_availability::PositionedToolChange;
        let spec = test_spec(true);
        let mut request = tool_policy_request();
        let initial = request.tool_availability.declarations().to_vec();
        request.tool_availability = ToolAvailability::new(
            initial.clone(),
            std::collections::BTreeSet::from(["bash".into()]),
        )
        .unwrap()
        .with_anthropic_context(
            initial,
            vec![PositionedToolChange {
                after_message_id: "user-policy-anchor".into(),
                change: ToolChange::Removal {
                    name: "mcp_tool".into(),
                },
            }],
        )
        .unwrap();
        let wire = serde_json::to_value(
            translate_request_with_tool_policy(&spec, &request, false, false, true).unwrap(),
        )
        .unwrap();
        assert_eq!(wire["tools"][1]["name"], "mcp_tool");
        assert_eq!(
            wire["messages"][1],
            serde_json::json!({
                "role": "system", "content": [{"type": "tool_removal", "tool": {"type": "tool_reference", "name": "mcp_tool"}}]
            })
        );
        request.messages.push(LlmMessage {
            source_message_id: Some("following-assistant".into()),
            role: MessageRole::Assistant,
            content: vec![ContentBlock::text("OK")],
        });
        request.messages.push(LlmMessage {
            source_message_id: Some("following-user".into()),
            role: MessageRole::User,
            content: vec![ContentBlock::text("Next")],
        });
        let next = serde_json::to_value(
            translate_request_with_tool_policy(&spec, &request, false, false, true).unwrap(),
        )
        .unwrap();
        assert_eq!(next["messages"][1], wire["messages"][1]);
        assert_eq!(next["messages"][2]["role"], "assistant");
        assert!(next.get("tool_choice").is_none());
        let retry = serde_json::to_value(
            translate_request_with_tool_policy(&spec, &request, false, false, true).unwrap(),
        )
        .unwrap();
        assert_eq!(next, retry);
    }

    #[test]
    fn native_schema_change_is_inline_and_keeps_initial_definition() {
        use phoenix_core::domain::tool_availability::PositionedToolChange;
        let spec = test_spec(true);
        let mut request = tool_policy_request();
        let initial = request.tool_availability.declarations().to_vec();
        let mut updated = initial.clone();
        updated[0].input_schema = serde_json::json!({"type":"object","required":["command"]});
        request.tool_availability = ToolAvailability::all(updated.clone())
            .with_anthropic_context(
                initial.clone(),
                vec![PositionedToolChange {
                    after_message_id: "user-policy-anchor".into(),
                    change: ToolChange::Addition(updated[0].clone()),
                }],
            )
            .unwrap();
        let wire = serde_json::to_value(
            translate_request_with_tool_policy(&spec, &request, false, false, true).unwrap(),
        )
        .unwrap();
        assert_eq!(wire["tools"][0]["input_schema"], initial[0].input_schema);
        assert_eq!(
            wire["messages"][1]["content"][0]["tool"]["type"],
            "tool_definition"
        );
        assert_eq!(
            wire["messages"][1]["content"][0]["tool"]["definition"]["input_schema"],
            updated[0].input_schema
        );
        let advisory = serde_json::to_value(
            translate_request_with_tool_policy(&spec, &request, false, false, false).unwrap(),
        )
        .unwrap();
        assert_eq!(
            advisory["tools"][0]["input_schema"],
            updated[0].input_schema
        );
        assert_eq!(advisory["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn unavailable_call_and_search_reference_survive_private_replay() {
        use phoenix_core::domain::llm_types::{ToolReference, ToolSearchResultContent};
        use phoenix_core::domain::provider_replay::AnthropicReplayPayload;
        use phoenix_core::domain::tool_availability::PositionedToolChange;
        let spec = test_spec(true);
        let mut request = tool_policy_request();
        let public = vec![
            ContentBlock::ServerToolUse {
                id: "srvtoolu_search".into(),
                name: TOOL_SEARCH_NAME.into(),
                input: serde_json::json!({"query":"mcp_tool"}),
            },
            ContentBlock::ToolSearchToolResult {
                tool_use_id: "srvtoolu_search".into(),
                content: ToolSearchResultContent {
                    r#type: "tool_search_tool_search_result".into(),
                    tool_references: vec![ToolReference {
                        r#type: "tool_reference".into(),
                        tool_name: "mcp_tool".into(),
                    }],
                    error_code: None,
                },
            },
            ContentBlock::ToolUse {
                id: "toolu_failed".into(),
                name: "mcp_tool".into(),
                input: serde_json::json!({}),
            },
        ];
        request.messages.push(LlmMessage {
            source_message_id: Some("owner".into()),
            role: MessageRole::Assistant,
            content: public.clone(),
        });
        request.messages.push(LlmMessage {
            source_message_id: Some("failed-result".into()),
            role: MessageRole::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "toolu_failed".into(),
                content: "Session expired".into(),
                images: vec![],
                is_error: true,
            }],
        });
        request.provider_replay = Some(
            AnthropicReplayPayload::new(vec![AnthropicResponseSet::with_public_content(
                AnthropicResponseIdentity {
                    response_id: "provider-response".into(),
                    model: "claude-opus-5-5".into(),
                },
                public,
                vec![AnthropicPrivateBlock::Thinking {
                    index: ContentIndex(0),
                    thinking: "private".into(),
                    signature: "signed".into(),
                }],
            )
            .unwrap()
            .with_owner_message_id("owner".into())])
            .unwrap(),
        );
        let initial = request.tool_availability.declarations().to_vec();
        request.tool_availability = ToolAvailability::new(
            initial.clone(),
            std::collections::BTreeSet::from(["bash".into()]),
        )
        .unwrap()
        .with_anthropic_context(
            initial,
            vec![PositionedToolChange {
                after_message_id: "failed-result".into(),
                change: ToolChange::Removal {
                    name: "mcp_tool".into(),
                },
            }],
        )
        .unwrap();
        for native in [true, false] {
            let wire = serde_json::to_value(
                translate_request_with_tool_policy(&spec, &request, false, true, native).unwrap(),
            )
            .unwrap();
            assert_eq!(wire["messages"][1]["content"][0]["signature"], "signed");
            assert_eq!(
                wire["messages"][1]["content"][2]["content"]["tool_references"][0]["tool_name"],
                "mcp_tool"
            );
            assert_eq!(wire["messages"][1]["content"][3]["name"], "mcp_tool");
            assert_eq!(
                wire["messages"][2]["content"][0]["tool_use_id"],
                "toolu_failed"
            );
            assert_eq!(wire["messages"][2]["content"][0]["is_error"], true);
            if !native {
                assert_eq!(wire["messages"].as_array().unwrap().len(), 3);
                assert!(wire["system"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("historical context"));
            }
        }
    }

    #[test]
    fn missing_or_illegal_native_anchor_is_not_relocated() {
        use phoenix_core::domain::tool_availability::PositionedToolChange;
        let spec = test_spec(true);
        for anchor in ["missing", "user-policy-anchor"] {
            let mut request = tool_policy_request();
            request.messages.push(LlmMessage {
                source_message_id: Some("next-user".into()),
                role: MessageRole::User,
                content: vec![ContentBlock::text("Next")],
            });
            let initial = request.tool_availability.declarations().to_vec();
            request.tool_availability = request
                .tool_availability
                .with_anthropic_context(
                    initial,
                    vec![PositionedToolChange {
                        after_message_id: anchor.into(),
                        change: ToolChange::Removal {
                            name: "bash".into(),
                        },
                    }],
                )
                .unwrap();
            let error = translate_request_with_tool_policy(&spec, &request, false, false, true)
                .unwrap_err();
            assert_eq!(error.kind, crate::LlmErrorKind::InvalidRequest);
        }
    }

    #[test]
    fn legacy_missing_tool_search_schema_requires_catalog_reconnection() {
        use phoenix_core::domain::llm_types::{ToolReference, ToolSearchResultContent};
        let spec = test_spec(true);
        let mut request = tool_policy_request();
        request.tool_availability = ToolAvailability::all(vec![]);
        request.messages.push(LlmMessage {
            source_message_id: Some("private-message-id".into()),
            role: MessageRole::Assistant,
            content: vec![ContentBlock::ToolSearchToolResult {
                tool_use_id: "private-search-id".into(),
                content: ToolSearchResultContent {
                    r#type: "tool_search_tool_search_result".into(),
                    tool_references: vec![ToolReference {
                        r#type: "tool_reference".into(),
                        tool_name: "private-tool-name".into(),
                    }],
                    error_code: None,
                },
            }],
        });
        let before = request.messages[1].content.clone();
        for native in [true, false] {
            let error = translate_request_with_tool_policy(&spec, &request, false, false, native)
                .unwrap_err();
            assert_eq!(error.kind, crate::LlmErrorKind::InvalidRequest);
            assert!(error.message.contains("Reconnect the tool catalog"));
            assert!(!error.message.contains("private-"));
            assert!(error.message.len() < 200);
            assert_eq!(request.messages[1].content, before);
        }
    }

    #[test]
    fn historical_search_references_require_definition_before_the_reference() {
        use phoenix_core::domain::llm_types::{ToolReference, ToolSearchResultContent};
        use phoenix_core::domain::tool_availability::PositionedToolChange;
        let spec = test_spec(true);
        for anchor in ["user-policy-anchor", "result-after-search"] {
            let mut request = tool_policy_request();
            let declarations = request.tool_availability.declarations().to_vec();
            request.messages.push(LlmMessage {
                source_message_id: Some("search-owner".into()),
                role: MessageRole::Assistant,
                content: vec![ContentBlock::ToolSearchToolResult {
                    tool_use_id: "srvtoolu_search".into(),
                    content: ToolSearchResultContent {
                        r#type: "tool_search_tool_search_result".into(),
                        tool_references: vec![ToolReference {
                            r#type: "tool_reference".into(),
                            tool_name: "mcp_tool".into(),
                        }],
                        error_code: None,
                    },
                }],
            });
            request.messages.push(LlmMessage {
                source_message_id: Some("result-after-search".into()),
                role: MessageRole::User,
                content: vec![ContentBlock::text("Next")],
            });
            request.tool_availability = ToolAvailability::all(declarations.clone())
                .with_anthropic_context(
                    vec![declarations[0].clone()],
                    vec![PositionedToolChange {
                        after_message_id: anchor.into(),
                        change: ToolChange::Addition(declarations[1].clone()),
                    }],
                )
                .unwrap();
            let result = translate_request_with_tool_policy(&spec, &request, false, false, true);
            assert_eq!(result.is_ok(), anchor == "user-policy-anchor");
            assert!(
                translate_request_with_tool_policy(&spec, &request, false, false, false).is_ok()
            );
        }
    }

    #[test]
    fn historical_search_keeps_server_declaration_with_nondeferred_catalog() {
        use phoenix_core::domain::llm_types::ToolSearchResultContent;
        let spec = test_spec(true);
        let mut request = tool_policy_request();
        let declarations: Vec<_> = request
            .tool_availability
            .declarations()
            .iter()
            .cloned()
            .map(|mut definition| {
                definition.defer_loading = false;
                definition
            })
            .collect();
        request.tool_availability = ToolAvailability::all(declarations);
        request.messages.push(LlmMessage {
            source_message_id: Some("old-search".into()),
            role: MessageRole::Assistant,
            content: vec![ContentBlock::ToolSearchToolResult {
                tool_use_id: "srvtoolu_search".into(),
                content: ToolSearchResultContent {
                    r#type: "tool_search_tool_result_error".into(),
                    tool_references: vec![],
                    error_code: Some("too_many_requests".into()),
                },
            }],
        });
        for native in [true, false] {
            assert!(uses_tool_search(&spec, &request, native));
            let wire = serde_json::to_value(
                translate_request_with_tool_policy(&spec, &request, false, false, native).unwrap(),
            )
            .unwrap();
            assert_eq!(wire["tools"][2]["type"], TOOL_SEARCH_VARIANT);
        }
    }

    #[test]
    fn paused_tail_uses_advisory_until_a_user_turn_can_anchor_change() {
        let spec = test_spec(true);
        let mut request = tool_policy_request();
        let initial = request.tool_availability.declarations().to_vec();
        request.tool_availability =
            ToolAvailability::new(initial, std::collections::BTreeSet::from(["bash".into()]))
                .unwrap();
        request.messages.push(LlmMessage {
            source_message_id: Some("paused-owner".into()),
            role: MessageRole::Assistant,
            content: vec![ContentBlock::ToolSearchToolResult {
                tool_use_id: "srvtoolu_pause".into(),
                content: super::super::types::ToolSearchResultContent {
                    r#type: "tool_search_tool_result_error".into(),
                    tool_references: vec![],
                    error_code: Some("too_many_requests".into()),
                },
            }],
        });
        let wire = serde_json::to_value(
            translate_request_with_tool_policy(&spec, &request, false, true, true).unwrap(),
        )
        .unwrap();
        assert_eq!(wire["messages"].as_array().unwrap().len(), 2);
        assert_eq!(wire["messages"][1]["role"], "assistant");
        assert!(wire["system"][0]["text"]
            .as_str()
            .unwrap()
            .contains("must not be called"));
    }

    #[test]
    fn fresh_anthropic_context_uses_retained_policy_without_old_native_events() {
        let spec = test_spec(true);
        let mut request = tool_policy_request();
        let declarations = request.tool_availability.declarations().to_vec();
        request.tool_availability = ToolAvailability::new(
            declarations,
            std::collections::BTreeSet::from(["bash".into()]),
        )
        .unwrap();
        let wire = serde_json::to_value(
            translate_request_with_tool_policy(&spec, &request, false, false, true).unwrap(),
        )
        .unwrap();
        assert_eq!(wire["tools"].as_array().unwrap().len(), 3);
        assert_eq!(wire["messages"].as_array().unwrap().len(), 1);
        assert!(wire["system"][0]["text"]
            .as_str()
            .unwrap()
            .contains("must not be called"));
    }

    #[test]
    fn explicit_effort_serializes_and_native_default_omits_output_config() {
        let spec = test_spec(false);
        let mut request = test_request_with_tools();

        let native =
            serde_json::to_value(translate_request(&spec, &request, false, true).unwrap()).unwrap();
        assert!(native.get("output_config").is_none());
        assert_eq!(native["max_tokens"], 16_384);

        request.effective_effort =
            phoenix_core::domain::llm_types::EffectiveEffort::native_known(ModelEffort::High);
        let native_known =
            serde_json::to_value(translate_request(&spec, &request, false, true).unwrap()).unwrap();
        assert!(native_known.get("output_config").is_none());

        request.effective_effort =
            phoenix_core::domain::llm_types::EffectiveEffort::explicit(ModelEffort::Xhigh);
        request.max_tokens = 16_384;
        let explicit =
            serde_json::to_value(translate_request(&spec, &request, false, true).unwrap()).unwrap();
        assert_eq!(explicit["output_config"]["effort"], "xhigh");
        assert_eq!(explicit["max_tokens"], 16_384);
    }

    #[test]
    fn fast_mode_request_shape_and_beta_tokens_are_independent() {
        let spec = test_spec(true);
        let standard = serde_json::to_value(
            translate_request(&spec, &test_request_with_tools(), false, true).unwrap(),
        )
        .unwrap();
        assert!(standard.get("speed").is_none());
        assert_eq!(
            anthropic_beta_tokens(true, false, false),
            vec![ADVANCED_TOOL_USE_BETA]
        );

        let fast = serde_json::to_value(
            translate_request(&spec, &test_request_with_tools(), true, true).unwrap(),
        )
        .unwrap();
        assert_eq!(fast["speed"], "fast");
        assert_eq!(
            anthropic_beta_tokens(true, true, true).join(", "),
            "advanced-tool-use-2025-11-20, fast-mode-2026-02-01, thinking-binding-controls-2026-08-01"
        );
        assert!(is_official_anthropic_route(None));
        assert!(is_official_anthropic_route(Some(OFFICIAL_ANTHROPIC_URL)));
        assert!(!is_official_anthropic_route(Some(
            "https://gateway.example/v1/messages"
        )));
    }

    #[test]
    fn current_anthropic_models_use_route_specific_binding_and_fast() {
        let sonnet = crate::models::all_models()
            .into_iter()
            .find(|spec| spec.id == "claude-sonnet-5-5")
            .unwrap();
        let opus = crate::models::all_models()
            .into_iter()
            .find(|spec| spec.id == "claude-opus-5-5")
            .unwrap();
        // A configured route reusing a retired built-in id gets no
        // built-in thinking binding or Fast mode.
        let mut old = sonnet.clone();
        old.id = "claude-sonnet-5".into();
        let fable = crate::models::all_models()
            .into_iter()
            .find(|spec| spec.id == "claude-fable-5-2")
            .unwrap();
        let haiku = crate::models::all_models()
            .into_iter()
            .find(|spec| spec.id == "claude-haiku-5-5")
            .unwrap();
        let mut request = test_request_with_tools();
        request.service_tier = phoenix_core::domain::llm_types::EffectiveServiceTier::Fast;
        for spec in [&sonnet, &opus, &old, &fable, &haiku] {
            for route in [
                None,
                Some(OFFICIAL_ANTHROPIC_URL),
                Some("https://gateway.example/v1/messages"),
            ] {
                let binding = supports_thinking_binding(spec, route);
                let fast = is_fast_mode(spec, route, &request);
                let wire =
                    serde_json::to_value(translate_request(spec, &request, fast, binding).unwrap())
                        .unwrap();
                let supported = spec.id != "claude-sonnet-5" && is_official_anthropic_route(route);
                assert_eq!(binding, supported);
                assert_eq!(
                    fast,
                    matches!(spec.id.as_str(), "claude-opus-5-5" | "claude-fable-5-2")
                        && is_official_anthropic_route(route)
                );
                assert_eq!(
                    wire.pointer("/thinking/type").and_then(|v| v.as_str()),
                    supported.then_some("adaptive")
                );
                assert_eq!(
                    wire.pointer("/thinking/block_binding/prefix_mismatch_behavior")
                        .and_then(|v| v.as_str()),
                    supported.then_some("drop_block")
                );
                assert_eq!(
                    wire.get("speed").and_then(|v| v.as_str()),
                    fast.then_some("fast")
                );
                let betas = anthropic_beta_tokens(true, fast, binding);
                assert_eq!(betas.contains(&THINKING_BINDING_BETA), supported);
                assert_eq!(betas.contains(&FAST_MODE_BETA), fast);
            }
        }
        request.service_tier = phoenix_core::domain::llm_types::EffectiveServiceTier::Standard;
        request.effective_effort =
            phoenix_core::domain::llm_types::EffectiveEffort::explicit(ModelEffort::Max);
        let wire = serde_json::to_value(translate_request(&sonnet, &request, false, true).unwrap())
            .unwrap();
        assert_eq!(wire["output_config"]["effort"], "max");
    }

    #[test]
    fn private_replay_reconstructs_three_rounds_and_rejects_rewritten_owner() {
        use phoenix_core::domain::provider_replay::{
            AnthropicPrivateBlock, AnthropicReplayPayload, AnthropicResponseIdentity,
            AnthropicResponseSet, ContentIndex,
        };
        let mut source = Vec::new();
        let mut sets = Vec::new();
        for round in 0..3 {
            let id = format!("round-{round}");
            let public = vec![ContentBlock::ToolUse {
                id: format!("tool-{round}"),
                name: "bash".into(),
                input: serde_json::json!({}),
            }];
            source.push(LlmMessage {
                source_message_id: Some(id.clone()),
                role: MessageRole::Assistant,
                content: public.clone(),
            });
            sets.push(
                AnthropicResponseSet::with_public_content(
                    AnthropicResponseIdentity {
                        response_id: format!("provider-{round}"),
                        model: "claude-opus-5-5".into(),
                    },
                    public,
                    vec![AnthropicPrivateBlock::Thinking {
                        index: ContentIndex(0),
                        thinking: String::new(),
                        signature: format!("sig-{round}"),
                    }],
                )
                .unwrap()
                .with_owner_message_id(id),
            );
        }
        let payload = AnthropicReplayPayload::new(sets).unwrap();
        let mut wire: Vec<_> = source.iter().map(translate_message).collect();
        apply_provider_replay(&source, &mut wire, &payload).unwrap();
        for (round, message) in wire.iter().enumerate() {
            assert!(matches!(
                &message.content[..],
                [AnthropicContentBlock::Thinking { signature, .. }, AnthropicContentBlock::ToolUse { .. }]
                    if signature == &format!("sig-{round}")
            ));
        }

        source[1].content = vec![ContentBlock::text("rewritten")];
        let mut wire: Vec<_> = source.iter().map(translate_message).collect();
        let error = apply_provider_replay(&source, &mut wire, &payload).unwrap_err();
        assert_eq!(error.kind, crate::LlmErrorKind::InvalidRequest);
    }

    #[test]
    fn malformed_sse_error_withholds_private_event_data() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let error = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(acc.process_event(
                "content_block_delta",
                r#"{"signature":"PRIVATE-SENTINEL"#,
                &tx,
            ))
            .unwrap_err();
        assert!(!error.message.contains("PRIVATE-SENTINEL"));
        assert!(error.message.contains("withheld"));
    }

    #[tokio::test]
    async fn custom_source_header_suppresses_default_source_header() {
        assert!(has_custom_source_header(&[(
            "source".to_string(),
            "custom-poc".to_string(),
        )]));
        assert!(has_custom_source_header(&[(
            "Source".to_string(),
            "custom-poc".to_string(),
        )]));
        assert!(!has_custom_source_header(&[(
            "x-source".to_string(),
            "custom-poc".to_string(),
        )]));
    }

    #[test]
    fn local_catalog_selection_uses_ordinary_function_schemas() {
        use phoenix_core::domain::{
            tool_availability::ToolAvailability,
            tool_discovery::{tool_search_definition, ToolDiscoveryMode},
        };
        let mut request = test_request_with_tools();
        request.tool_availability = ToolAvailability::all(vec![
            tool_search_definition(),
            phoenix_core::domain::llm_types::ToolDefinition {
                name: "fixture__found".into(),
                description: "Synthetic result".into(),
                input_schema: serde_json::json!({"type":"object"}),
                defer_loading: false,
            },
        ])
        .with_discovery(ToolDiscoveryMode::Local, vec![])
        .unwrap();
        let request = translate_request(&test_spec(true), &request, true, true).unwrap();
        let wire = serde_json::to_value(request).unwrap();
        assert_eq!(wire["tools"].as_array().unwrap().len(), 2);
        assert_eq!(wire["tools"][0]["name"], "tool_search");
        assert!(wire["tools"][0].get("type").is_none());
        assert_eq!(wire["tools"][1]["name"], "fixture__found");
        assert!(wire["tools"][1].get("defer_loading").is_none());
    }

    #[test]
    fn current_eager_policy_does_not_advertise_deferred_search_or_revoked_tools() {
        let mut request = test_request_with_tools();
        request.tool_availability = ToolAvailability::live_eager(
            request.tool_availability.declarations().to_vec(),
            ["mcp_tool".to_owned()].into_iter().collect(),
        )
        .unwrap();
        for native in [false, true] {
            let wire = translate_request(&test_spec(true), &request, native, true).unwrap();
            let json = serde_json::to_value(wire).unwrap();
            let tools = json["tools"].as_array().unwrap();
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0]["name"], "mcp_tool");
            assert!(tools[0].get("defer_loading").is_none());
        }
    }

    #[tokio::test]
    async fn test_tool_search_enabled_serialization() {
        let spec = test_spec(true);
        let request = test_request_with_tools();
        let anthropic_req = translate_request(&spec, &request, false, true).unwrap();

        assert_eq!(anthropic_req.model, "test-model-api");

        let json = serde_json::to_value(&anthropic_req).unwrap();
        let tools = json["tools"].as_array().unwrap();

        // 2 function tools + 1 tool_search entry
        assert_eq!(tools.len(), 3);

        // First tool: defer_loading=false -> field omitted
        assert_eq!(tools[0]["name"], "bash");
        assert!(
            tools[0].get("defer_loading").is_none(),
            "defer_loading should be omitted when false"
        );

        // Second tool: defer_loading=true -> field present
        assert_eq!(tools[1]["name"], "mcp_tool");
        assert_eq!(tools[1]["defer_loading"], true);

        // Third entry: tool_search with versioned type and short name
        assert_eq!(tools[2]["type"], TOOL_SEARCH_VARIANT);
        assert_eq!(tools[2]["name"], TOOL_SEARCH_NAME);
        // No extra fields beyond type and name
        assert_eq!(
            tools[2].as_object().unwrap().len(),
            2,
            "tool_search entry should only have type and name"
        );
    }

    #[tokio::test]
    async fn test_tool_search_disabled_serialization() {
        let spec = test_spec(false);
        let request = test_request_with_tools();
        let anthropic_req = translate_request(&spec, &request, false, true).unwrap();

        let json = serde_json::to_value(&anthropic_req).unwrap();
        let tools = json["tools"].as_array().unwrap();

        // No tool_search entry injected
        assert_eq!(tools.len(), 2);

        // Neither tool has defer_loading in JSON
        for tool in tools {
            assert!(
                tool.get("defer_loading").is_none(),
                "defer_loading should be omitted when tool search is disabled: {tool}"
            );
        }

        // No tool_search type present
        assert!(
            !tools
                .iter()
                .any(|t| t.get("type").and_then(|v| v.as_str()) == Some(TOOL_SEARCH_VARIANT)),
            "tool_search entry should not be present when supports_tool_search is false"
        );
    }

    #[tokio::test]
    async fn test_cache_breakpoint_lands_on_trailing_tool_result() {
        // A tool-loop request whose last user message is a single ToolResult block
        // must still receive the message-history cache breakpoint. Otherwise the
        // accumulating tool-loop tail is re-sent and re-charged at full price every
        // turn until the next user-text message resets a breakpoint.
        let spec = test_spec(false);
        let request = LlmRequest {
            system: vec![],
            messages: vec![LlmMessage {
                source_message_id: None,
                role: MessageRole::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "toolu_abc".into(),
                    content: "command output".into(),
                    images: vec![],
                    is_error: false,
                }],
            }],
            provider_replay: None,
            output_replay: vec![],
            tool_availability: ToolAvailability::all(vec![]),
            max_tokens: 16_384,
            effective_effort: phoenix_core::domain::llm_types::EffectiveEffort::native_unknown(),
            service_tier: phoenix_core::domain::llm_types::EffectiveServiceTier::Standard,
            telemetry: None,
            cache_key: PromptCacheKey::ephemeral(),
        };
        let req = translate_request(&spec, &request, false, true).unwrap();
        let json = serde_json::to_value(&req).unwrap();
        let block = &json["messages"][0]["content"][0];
        assert_eq!(block["type"], "tool_result");
        assert_eq!(
            block["cache_control"]["type"], "ephemeral",
            "trailing tool_result must carry the message-history cache breakpoint; got {block}"
        );
    }

    #[test]
    fn http_529_is_overload_regardless_of_body_and_preserves_retry_guidance() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "7".parse().unwrap());
        for body in [
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            "",
            "{malformed",
            "<html><body>upstream overloaded</body></html>",
        ] {
            let overload = anthropic_http_error(529, &headers, body);
            assert_eq!(overload.kind, crate::LlmErrorKind::ServerOverloaded);
            assert_eq!(
                overload.retry_after(),
                Some(crate::RetryAfter::WithinLimit(Duration::from_secs(7)))
            );
        }
    }

    #[test]
    fn http_overload_body_does_not_conflate_quota_or_ordinary_server_errors() {
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "7".parse().unwrap());

        let typed_overload = anthropic_http_error(
            503,
            &headers,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
        );
        assert_eq!(typed_overload.kind, crate::LlmErrorKind::ServerOverloaded);
        assert_eq!(
            typed_overload.retry_after(),
            Some(crate::RetryAfter::WithinLimit(Duration::from_secs(7)))
        );

        let quota = anthropic_http_error(
            429,
            &headers,
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"Limited"}}"#,
        );
        assert_eq!(quota.kind, crate::LlmErrorKind::RateLimit);
        assert_eq!(quota.retry_after(), None);

        for status in [500, 502, 503] {
            let ordinary = anthropic_http_error(status, &headers, "<html>proxy failure</html>");
            assert_eq!(ordinary.kind, crate::LlmErrorKind::ServerError);
            assert_eq!(ordinary.retry_after(), None);
        }
    }

    #[tokio::test]
    async fn test_streaming_error_event_overloaded_maps_to_server_overloaded() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::channel(1);
        let err = acc
            .process_event(
                "error",
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"},"request_id":"req_test"}"#,
                &chunk_tx,
            )
            .await
            .unwrap_err();

        assert_eq!(err.kind, crate::LlmErrorKind::ServerOverloaded);
        assert!(
            err.kind.is_auto_retryable(),
            "overloaded Anthropic SSE errors use the bounded overload policy"
        );
        assert_eq!(err.retry_after(), None);
        assert!(err.message.contains("overloaded"));
    }

    // --- streaming SSE accumulator robustness ---

    #[tokio::test]
    async fn streaming_assembles_text_and_usage_from_event_sequence() {
        // first generation must come from non-empty model output, not message_start/usage.
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);

        acc.process_event(
            "message_start",
            r#"{"message":{"id":"msg_stream","model":"claude-opus-5-5","usage":{"input_tokens":7}}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"text"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"text_delta","text":"Hello "}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"text_delta","text":"world"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("content_block_stop", r#"{"index":0}"#, &tx)
            .await
            .unwrap();
        acc.process_event(
            "message_delta",
            r#"{"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":11}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("message_stop", "{}", &tx).await.unwrap();

        let resp = acc.into_response_with_diagnostics(None).unwrap();
        assert_eq!(resp.content.len(), 1);
        assert!(matches!(&resp.content[0], ContentBlock::Text { text } if text == "Hello world"));
        assert!(resp.end_turn);
        assert_eq!(resp.usage.input_tokens, 7);
        assert_eq!(resp.usage.output_tokens, 11);
    }

    #[tokio::test]
    async fn capacity_usage_observation_anthropic_missing_cache_is_unknown_total() {
        for cache_present in [false, true] {
            let (tx, _rx) = tokio::sync::mpsc::channel(8);
            let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
            let mut usage = serde_json::json!({"input_tokens":0});
            if cache_present {
                usage["cache_creation_input_tokens"] = 0.into();
                usage["cache_read_input_tokens"] = 0.into();
            }
            acc.process_event(
                "message_start",
                &serde_json::json!({"message":{"id":"m","model":"claude-opus-5-5","usage":usage}})
                    .to_string(),
                &tx,
            )
            .await
            .unwrap();
            acc.process_event(
                "content_block_start",
                r#"{"index":0,"content_block":{"type":"text","text":"ok"}}"#,
                &tx,
            )
            .await
            .unwrap();
            acc.process_event("content_block_stop", r#"{"index":0}"#, &tx)
                .await
                .unwrap();
            acc.process_event(
                "message_delta",
                r#"{"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}}"#,
                &tx,
            )
            .await
            .unwrap();
            let response = acc.into_response_with_diagnostics(None).unwrap();
            assert_eq!(response.usage.context_window_used(), 0);
            assert_eq!(response.usage_observation.input_total, cache_present);
            assert_eq!(response.usage_observation.cache_read, cache_present);
            assert!(response.usage_observation.output);
        }
    }

    #[test]
    fn counts_only_content_free_dropped_thinking_transformations() {
        let event = serde_json::json!({
            "message": {
                "input_transformations": [
                    { "type": "thinking_dropped", "private": "NOT-LOGGED" },
                    { "type": "other" },
                    { "type": "thinking_dropped" }
                ]
            }
        });
        assert_eq!(count_dropped_thinking_blocks(&event), 2);
        assert_eq!(count_dropped_thinking_blocks(&event["message"]), 2);
        assert_eq!(
            count_dropped_thinking_blocks(&serde_json::json!({"delta": event["message"]})),
            2
        );
    }

    #[test]
    fn usage_speed_validation_accepts_known_and_rejects_unknown() {
        assert!(validate_usage_speed(None, false).is_ok());
        assert!(validate_usage_speed(Some("standard"), false).is_ok());
        assert!(validate_usage_speed(Some("fast"), true).is_ok());

        let err = validate_usage_speed(Some("turbo"), false).unwrap_err();
        assert!(
            matches!(err.kind, crate::LlmErrorKind::InvalidResponse),
            "unknown speed must be an invalid-response contract error, got {err:?}"
        );
    }

    #[test]
    fn nonstreaming_rejects_unknown_usage_speed() {
        let resp = AnthropicResponse {
            id: "msg_test".to_string(),
            model: "claude-opus-5-5".to_string(),
            content: vec![AnthropicContentBlock::Text {
                text: "hi".to_string(),
                cache_control: None,
            }],
            stop_reason: Some("end_turn".to_string()),
            stop_details: None,
            usage: AnthropicUsage {
                input_tokens: 1,
                output_tokens: 1,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                speed: Some("turbo".to_string()),
            },
        };
        assert!(matches!(
            normalize_response(resp).unwrap_err().kind,
            crate::LlmErrorKind::InvalidResponse
        ));
    }

    #[tokio::test]
    async fn streaming_standard_route_does_not_expect_fast_echo_from_raw_tier() {
        let mut request = test_request();
        request.service_tier = phoenix_core::domain::llm_types::EffectiveServiceTier::Fast;
        let mut acc = StreamAccumulator::new(Instant::now(), &request, false);
        acc.response_id = Some("msg_stream".into());
        acc.response_model = Some("claude-opus-5-5".into());
        acc.stop_reason = Some("end_turn".into());
        acc.speed = None;
        acc.content_blocks.push((
            0,
            AnthropicContentBlock::Text {
                text: "ok".into(),
                cache_control: None,
            },
        ));
        assert!(acc.into_response_with_diagnostics(None).is_ok());
    }

    #[tokio::test]
    async fn streaming_parses_and_validates_usage_speed() {
        let mut request = test_request();
        request.service_tier = phoenix_core::domain::llm_types::EffectiveServiceTier::Fast;
        let mut acc = StreamAccumulator::new(Instant::now(), &request, true);
        let (tx, mut _rx) = tokio::sync::mpsc::channel(8);
        acc.process_event(
            "message_start",
            r#"{"message":{"id":"msg_stream","model":"claude-opus-5-5","usage":{"input_tokens":3,"speed":"fast"}}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"text_delta","text":"hi"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("content_block_stop", r#"{"index":0}"#, &tx)
            .await
            .unwrap();
        acc.process_event(
            "message_delta",
            r#"{"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("message_stop", "{}", &tx).await.unwrap();
        assert_eq!(acc.speed.as_deref(), Some("fast"));
        // Known speed finalizes successfully.
        assert!(acc.into_response_with_diagnostics(None).is_ok());
    }

    #[tokio::test]
    async fn streaming_rejects_unknown_usage_speed_at_finalize() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        acc.process_event(
            "message_start",
            r#"{"message":{"id":"msg_stream","model":"claude-opus-5-5","usage":{"input_tokens":1,"speed":"warp"}}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"text_delta","text":"hi"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("content_block_stop", r#"{"index":0}"#, &tx)
            .await
            .unwrap();
        acc.process_event(
            "message_delta",
            r#"{"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("message_stop", "{}", &tx).await.unwrap();
        assert!(matches!(
            acc.into_response_with_diagnostics(None).unwrap_err().kind,
            crate::LlmErrorKind::InvalidResponse
        ));
    }

    #[tokio::test]
    async fn streaming_preserves_empty_thinking_signature_and_redacted_thinking() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        acc.response_id = Some("msg_stream".to_string());
        acc.response_model = Some("claude-opus-5-5".to_string());
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        acc.process_event(
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"thinking_delta","thinking":""}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"signature_delta","signature":"opaque-signature"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("content_block_stop", r#"{"index":0}"#, &tx)
            .await
            .unwrap();
        acc.process_event(
            "content_block_start",
            r#"{"index":1,"content_block":{"type":"redacted_thinking","data":"encrypted"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("content_block_stop", r#"{"index":1}"#, &tx)
            .await
            .unwrap();
        acc.process_event(
            "content_block_start",
            r#"{"index":2,"content_block":{"type":"tool_use","id":"tu1","name":"bash"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":2,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("content_block_stop", r#"{"index":2}"#, &tx)
            .await
            .unwrap();
        acc.process_event(
            "message_delta",
            r#"{"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}"#,
            &tx,
        )
        .await
        .unwrap();

        let response = acc.into_response_with_diagnostics(None).unwrap();
        assert_eq!(
            response.content.len(),
            1,
            "public response contains only tool use"
        );
        let update = response.provider_replay.expect("private replay update");
        let ProviderReplayUpdate::Anthropic(set) = update else {
            panic!("tool response must append private replay");
        };
        assert_eq!(set.private_blocks.len(), 2);
        assert_eq!(set.private_blocks[0].index().0, 0);
        assert_eq!(set.private_blocks[1].index().0, 1);
    }

    #[test]
    fn tool_use_without_new_private_blocks_retains_existing_replay() {
        let response = normalize_response(AnthropicResponse {
            id: "msg_no_thinking".into(),
            model: "claude-opus-5-5".into(),
            content: vec![AnthropicContentBlock::ToolUse {
                id: "tool-1".into(),
                name: "bash".into(),
                input: serde_json::json!({}),
            }],
            stop_reason: Some("tool_use".into()),
            stop_details: None,
            usage: AnthropicUsage {
                input_tokens: 1,
                output_tokens: 1,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                speed: None,
            },
        })
        .unwrap();
        assert!(response.provider_replay.is_none());
    }

    /// `stop_reason="max_tokens"` must classify as exhausted even when a
    /// (fully-formed, since Anthropic's `input` field is parsed JSON, not a
    /// raw string) `tool_use` block is present — the truncated call must be
    /// discarded, not dispatched.
    #[test]
    fn normalize_response_max_tokens_stop_reason_discards_tool_use() {
        let error = normalize_response(AnthropicResponse {
            id: "msg_truncated".into(),
            model: "claude-opus-5-5".into(),
            content: vec![AnthropicContentBlock::ToolUse {
                id: "tool-1".into(),
                name: "bash".into(),
                input: serde_json::json!({"cmd": "ls"}),
            }],
            stop_reason: Some("max_tokens".into()),
            stop_details: None,
            usage: AnthropicUsage {
                input_tokens: 10,
                output_tokens: 4096,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                speed: None,
            },
        })
        .unwrap_err();
        assert_eq!(error.kind, crate::LlmErrorKind::OutputTokensExhausted);
    }

    /// Streaming equivalent: a `tool_use` block that never receives
    /// `content_block_stop` (truncated mid-argument) followed by
    /// `stop_reason="max_tokens"` must classify as exhausted, not fall back
    /// to assembling a tool call from the partial/invalid JSON accumulated
    /// so far (the partial-json parser falls back to `{}` on parse failure,
    /// which would otherwise look like a legitimate empty-input tool call).
    #[tokio::test]
    async fn streaming_partial_tool_use_then_max_tokens_is_exhausted() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        acc.process_event(
            "message_start",
            r#"{"message":{"id":"msg_trunc","model":"claude-opus-5-5","usage":{"input_tokens":10}}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"tool_use","id":"tu1","name":"bash"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"input_json_delta","partial_json":"{\"cmd\":"}}"#,
            &tx,
        )
        .await
        .unwrap();
        // No content_block_stop — the block is still open when the budget runs out.
        acc.process_event(
            "message_delta",
            r#"{"delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":4096}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("message_stop", "{}", &tx).await.unwrap();

        let error = acc.into_response_with_diagnostics(None).unwrap_err();
        assert_eq!(error.kind, crate::LlmErrorKind::OutputTokensExhausted);
    }

    #[test]
    fn refusal_is_non_retryable_prompt_rejection_even_with_partial_content() {
        let error = normalize_response(AnthropicResponse {
            id: "msg_test".to_string(),
            model: "claude-opus-5-5".to_string(),
            content: vec![AnthropicContentBlock::Text {
                text: "partial".into(),
                cache_control: None,
            }],
            stop_reason: Some("refusal".into()),
            stop_details: Some(AnthropicStopDetails {
                category: Some("bio".into()),
            }),
            usage: AnthropicUsage {
                input_tokens: 1,
                output_tokens: 1,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                speed: None,
            },
        })
        .unwrap_err();
        assert_eq!(error.kind, crate::LlmErrorKind::PromptRejected);
        assert!(!error.kind.is_auto_retryable());
        assert!(error.kind.is_user_resumable());
        assert!(error.message.contains("bio"));
    }

    #[tokio::test]
    async fn streaming_telemetry_ignores_control_usage_and_terminal_events_for_first_generation() {
        let start = Instant::now();
        let mut acc = StreamAccumulator::new(start, &test_request(), false);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);

        acc.process_event(
            "message_start",
            r#"{"message":{"id":"msg_stream","model":"claude-opus-5-5","usage":{"input_tokens":7}}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("ping", "{}", &tx).await.unwrap();
        acc.process_event(
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"text"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"text_delta","text":"hi"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "message_delta",
            r#"{"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("message_stop", "{}", &tx).await.unwrap();

        let resp = acc.into_response_with_diagnostics(None).unwrap();
        assert_eq!(resp.stream_telemetry.provider_event_count, 6);
        assert_eq!(resp.stream_telemetry.generation_event_count, 1);
        assert_eq!(resp.stream_telemetry.visible_text_event_count, 1);
        assert_eq!(
            resp.stream_telemetry.dispatch_to_first_generation_event_ms,
            resp.stream_telemetry.dispatch_to_first_visible_text_ms
        );
    }

    fn assert_anthropic_batch_continuation(
        response: &LlmResponse,
        ids: &[&str],
    ) -> serde_json::Value {
        use phoenix_core::domain::provider_replay::AnthropicReplayPayload;

        assert!(!response.end_turn);
        let calls: Vec<_> = response
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                ContentBlock::Text { .. }
                | ContentBlock::Image { .. }
                | ContentBlock::ToolResult { .. }
                | ContentBlock::ServerToolUse { .. }
                | ContentBlock::ToolSearchToolResult { .. }
                | ContentBlock::WebSearchToolResult { .. }
                | ContentBlock::WebFetchToolResult { .. }
                | ContentBlock::CodeExecutionToolResult { .. }
                | ContentBlock::BashCodeExecutionToolResult { .. }
                | ContentBlock::TextEditorCodeExecutionToolResult { .. }
                | ContentBlock::McpToolUse { .. }
                | ContentBlock::McpToolResult { .. } => None,
            })
            .collect();
        assert_eq!(calls, ids);
        let mut request = test_request_with_tools();
        request.messages = vec![
            LlmMessage {
                source_message_id: Some("batch-owner".into()),
                role: MessageRole::Assistant,
                content: response.content.clone(),
            },
            LlmMessage {
                source_message_id: None,
                role: MessageRole::User,
                content: ids
                    .iter()
                    .enumerate()
                    .map(|(index, id)| ContentBlock::ToolResult {
                        tool_use_id: (*id).into(),
                        content: format!("result-{index}"),
                        is_error: index == 1,
                        images: vec![],
                    })
                    .collect(),
            },
        ];
        if let Some(ProviderReplayUpdate::Anthropic(set)) = &response.provider_replay {
            request.provider_replay = Some(
                AnthropicReplayPayload::new(vec![set
                    .clone()
                    .with_owner_message_id("batch-owner".into())])
                .unwrap(),
            );
        }
        let wire = serde_json::to_value(
            translate_request(&test_spec(false), &request, false, true).unwrap(),
        )
        .unwrap();
        let assistant = wire["messages"][0]["content"].as_array().unwrap();
        let calls: Vec<_> = assistant
            .iter()
            .filter(|block| block["type"] == "tool_use")
            .collect();
        let expected_calls: Vec<_> = response
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, name, input } => {
                    Some(serde_json::json!({"type":"tool_use","id":id,"name":name,"input":input}))
                }
                ContentBlock::Text { .. }
                | ContentBlock::Image { .. }
                | ContentBlock::ToolResult { .. }
                | ContentBlock::ServerToolUse { .. }
                | ContentBlock::ToolSearchToolResult { .. }
                | ContentBlock::WebSearchToolResult { .. }
                | ContentBlock::WebFetchToolResult { .. }
                | ContentBlock::CodeExecutionToolResult { .. }
                | ContentBlock::BashCodeExecutionToolResult { .. }
                | ContentBlock::TextEditorCodeExecutionToolResult { .. }
                | ContentBlock::McpToolUse { .. }
                | ContentBlock::McpToolResult { .. } => None,
            })
            .collect();
        assert_eq!(serde_json::json!(calls), serde_json::json!(expected_calls));
        let results = wire["messages"][1]["content"].as_array().unwrap();
        assert_eq!(results.len(), ids.len());
        for (index, (result, id)) in results.iter().zip(ids).enumerate() {
            assert_eq!(result["type"], "tool_result");
            assert_eq!(result["tool_use_id"], *id);
            assert_eq!(result["content"], format!("result-{index}"));
            assert_eq!(result["is_error"], index == 1);
        }
        wire
    }

    #[tokio::test]
    async fn streaming_assembles_tool_use_from_split_input_json() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        acc.response_id = Some("msg_stream".to_string());
        acc.response_model = Some("claude-opus-5-5".to_string());
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        for (index, id, command) in [(0, "tu1", "ls"), (1, "tu2", "pwd")] {
            let start = serde_json::json!({"index":index,"content_block":{"type":"tool_use","id":id,"name":"bash"}});
            acc.process_event("content_block_start", &start.to_string(), &tx)
                .await
                .unwrap();
            for fragment in ["{\"cmd\":".to_string(), format!("\"{command}\"}}")] {
                let delta = serde_json::json!({"index":index,"delta":{"type":"input_json_delta","partial_json":fragment}});
                acc.process_event("content_block_delta", &delta.to_string(), &tx)
                    .await
                    .unwrap();
            }
            acc.process_event(
                "content_block_stop",
                &serde_json::json!({"index":index}).to_string(),
                &tx,
            )
            .await
            .unwrap();
        }
        acc.process_event(
            "message_delta",
            r#"{"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("message_stop", "{}", &tx).await.unwrap();
        let response = acc.into_response_with_diagnostics(None).unwrap();
        assert_eq!(response.content.len(), 2);
        for (block, command) in response.content.iter().zip(["ls", "pwd"]) {
            assert!(matches!(block, ContentBlock::ToolUse { name, input, .. }
                if name == "bash" && input["cmd"] == command));
        }
        assert_anthropic_batch_continuation(&response, &["tu1", "tu2"]);
    }

    #[tokio::test]
    async fn streaming_malformed_sse_data_is_invalid_response_not_panic() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let err = acc
            .process_event("content_block_delta", "{ not json", &tx)
            .await
            .unwrap_err();
        assert!(
            err.message.contains("Failed to parse Anthropic SSE JSON")
                && err.message.contains("withheld")
                && !err.message.contains("{ not json"),
            "got: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn streaming_ping_and_unknown_events_are_ignored() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        // Keep-alive pings and forward-compatible unknown events must be no-ops,
        // not errors — the stream keeps flowing.
        acc.process_event("ping", "{}", &tx).await.unwrap();
        acc.process_event("some_future_event", r#"{"x":1}"#, &tx)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn streaming_text_delta_before_block_start_is_not_committed() {
        let mut acc = StreamAccumulator::new(Instant::now(), &test_request(), false);
        acc.response_id = Some("msg_stream".to_string());
        acc.response_model = Some("claude-opus-5-5".to_string());
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        // A delta with no preceding content_block_start has no committed block to
        // attach to; it must be dropped rather than fabricated into output.
        acc.process_event(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"text_delta","text":"ghost"}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event(
            "message_delta",
            r#"{"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}}"#,
            &tx,
        )
        .await
        .unwrap();
        acc.process_event("message_stop", "{}", &tx).await.unwrap();

        let resp = acc.into_response_with_diagnostics(None).unwrap();
        assert!(
            resp.content.is_empty(),
            "an orphan delta must not fabricate a content block: {:?}",
            resp.content
        );
    }

    #[tokio::test]
    async fn test_resolve_anthropic_url_override_takes_priority() {
        let url = resolve_anthropic_url(Some("https://ai-gateway.us1.ddbuild.io/v1/messages"));
        assert_eq!(url, "https://ai-gateway.us1.ddbuild.io/v1/messages");
    }

    #[tokio::test]
    async fn test_resolve_anthropic_url_default() {
        let url = resolve_anthropic_url(None);
        assert_eq!(url, "https://api.anthropic.com/v1/messages");
    }

    #[tokio::test]
    async fn test_request_tags_omitted_when_none() {
        let spec = test_spec(false);
        let request = test_request_with_tools();
        let req = translate_request(&spec, &request, false, true).unwrap();
        let json = serde_json::to_value(&req).unwrap();
        assert!(
            json.get("tags").is_none(),
            "tags must be omitted from the wire when not set; got {json}"
        );
    }

    #[tokio::test]
    async fn test_request_tags_serialized_when_set() {
        let spec = test_spec(false);
        let request = test_request_with_tools();
        let mut req = translate_request(&spec, &request, false, true).unwrap();
        let mut tags = std::collections::BTreeMap::new();
        tags.insert("disable_data_logging".to_string(), "true".to_string());
        tags.insert("foo".to_string(), "bar".to_string());
        req.tags = Some(tags);
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["tags"]["disable_data_logging"], "true");
        assert_eq!(json["tags"]["foo"], "bar");
    }

    #[tokio::test]
    async fn test_normalize_response_with_server_tool_use() {
        let resp = AnthropicResponse {
            id: "msg_test".to_string(),
            model: "claude-opus-5-5".to_string(),
            content: vec![
                AnthropicContentBlock::Thinking {
                    thinking: String::new(),
                    signature: "opaque-batch-signature".into(),
                },
                AnthropicContentBlock::Text {
                    text: "Here is my analysis.".to_string(),
                    cache_control: None,
                },
                AnthropicContentBlock::ServerToolUse {
                    id: "srvtoolu_abc123".to_string(),
                    name: "tool_search".to_string(),
                    input: serde_json::json!({"query": "bash"}),
                },
                AnthropicContentBlock::ToolUse {
                    id: "toolu_xyz789".to_string(),
                    name: "bash".to_string(),
                    input: serde_json::json!({"op": "run", "cmd": "ls"}),
                },
                AnthropicContentBlock::ToolUse {
                    id: "toolu_second".to_string(),
                    name: "bash".to_string(),
                    input: serde_json::json!({"op": "run", "cmd": "pwd"}),
                },
            ],
            stop_reason: Some("tool_use".to_string()),
            stop_details: None,
            usage: AnthropicUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                speed: None,
            },
        };

        let original_content = serde_json::to_value(&resp.content).unwrap();
        let result = normalize_response(resp).unwrap();
        let continuation =
            assert_anthropic_batch_continuation(&result, &["toolu_xyz789", "toolu_second"]);
        assert_eq!(continuation["messages"][0]["content"], original_content);

        assert_eq!(result.content.len(), 4);
        assert!(
            matches!(&result.content[0], ContentBlock::Text { text } if text == "Here is my analysis.")
        );
        assert!(
            matches!(&result.content[1], ContentBlock::ServerToolUse { id, name, .. } if id == "srvtoolu_abc123" && name == "tool_search")
        );
        assert!(
            matches!(&result.content[2], ContentBlock::ToolUse { id, name, .. } if id == "toolu_xyz789" && name == "bash")
        );
    }

    #[tokio::test]
    async fn test_normalize_response_known_server_blocks() {
        // tool_search_tool_result now deserializes to a real variant
        let json = r#"{"type": "tool_search_tool_result", "tool_use_id": "srvtoolu_123", "content": {"type": "tool_search_tool_search_result", "tool_references": [{"type": "tool_reference", "tool_name": "bash"}]}}"#;
        let block: AnthropicContentBlock = serde_json::from_str(json).unwrap();
        assert!(
            matches!(block, AnthropicContentBlock::ToolSearchToolResult { tool_use_id, .. } if tool_use_id == "srvtoolu_123")
        );

        // web_search_tool_result also deserializes properly
        let json2 =
            r#"{"type": "web_search_tool_result", "tool_use_id": "srvtoolu_456", "content": {}}"#;
        let block2: AnthropicContentBlock = serde_json::from_str(json2).unwrap();
        assert!(
            matches!(block2, AnthropicContentBlock::WebSearchToolResult { tool_use_id, .. } if tool_use_id == "srvtoolu_456")
        );

        // Truly unknown types still fall through to Unknown
        let json3 = r#"{"type": "some_future_block_type", "data": "whatever"}"#;
        let block3: AnthropicContentBlock = serde_json::from_str(json3).unwrap();
        assert!(matches!(block3, AnthropicContentBlock::Unknown));
    }

    #[tokio::test]
    async fn test_normalize_response_only_server_blocks_with_end_turn() {
        let resp = AnthropicResponse {
            id: "msg_test".to_string(),
            model: "claude-opus-5-5".to_string(),
            content: vec![AnthropicContentBlock::ServerToolUse {
                id: "srvtoolu_abc".to_string(),
                name: "tool_search".to_string(),
                input: serde_json::json!({}),
            }],
            stop_reason: Some("end_turn".to_string()),
            stop_details: None,
            usage: AnthropicUsage {
                input_tokens: 100,
                output_tokens: 10,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                speed: None,
            },
        };

        let result = normalize_response(resp).unwrap();

        // Server blocks are now preserved in content
        assert_eq!(result.content.len(), 1);
        assert!(matches!(
            &result.content[0],
            ContentBlock::ServerToolUse { name, .. } if name == "tool_search"
        ));
        assert!(result.end_turn);
    }

    #[tokio::test]
    async fn test_normalize_response_only_server_blocks_with_tool_use_stop_reason() {
        // Edge case: response has only ServerToolUse blocks (no regular ToolUse)
        // with stop_reason="tool_use". This should be rejected -- there's nothing
        // for the client to execute, so the state machine would be stuck.
        let resp = AnthropicResponse {
            id: "msg_test".to_string(),
            model: "claude-opus-5-5".to_string(),
            content: vec![AnthropicContentBlock::ServerToolUse {
                id: "srvtoolu_abc".to_string(),
                name: "tool_search".to_string(),
                input: serde_json::json!({}),
            }],
            stop_reason: Some("tool_use".to_string()),
            stop_details: None,
            usage: AnthropicUsage {
                input_tokens: 100,
                output_tokens: 10,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                speed: None,
            },
        };

        let result = normalize_response(resp);
        assert!(
            result.is_err(),
            "Response with only server blocks and stop_reason=tool_use should be rejected"
        );
        // Must be retryable (ServerError) not InvalidRequest -- likely a gateway issue.
        assert_eq!(
            result.unwrap_err().kind,
            crate::LlmErrorKind::ServerError,
            "Empty response without end_turn should be a retryable ServerError"
        );
    }
}

#[cfg(test)]
pub(crate) mod test_helpers {
    use super::*;

    pub(crate) fn normalize_response(
        resp: AnthropicResponse,
    ) -> Result<crate::LlmResponse, crate::LlmError> {
        super::normalize_response(resp)
    }

    pub(crate) fn translate_message(msg: &crate::types::LlmMessage) -> AnthropicMessage {
        super::translate_message(msg)
    }
}
