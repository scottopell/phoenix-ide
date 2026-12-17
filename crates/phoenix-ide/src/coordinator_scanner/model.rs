use std::{sync::Arc, time::Duration};

use phoenix_core::domain::{
    llm_types::{EffectiveEffort, EffectiveServiceTier},
    tool_availability::ToolAvailability,
};
use phoenix_llm::{
    ContentBlock, LlmMessage, LlmRequest, LlmResponse, LlmService, MessageRole, ModelEffort,
    ModelRegistry, PromptCacheKey, SystemContent,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub(super) use phoenix_db::coordinator_scanner::{
    SCAN_MAX_INPUT_BYTES as MAX_CONTENT_BYTES, SCAN_MAX_OUTPUT_BYTES as MAX_OUTPUT_BYTES,
    SCAN_MAX_OUTPUT_TOKENS as MAX_OUTPUT_TOKENS, SCAN_MODEL as MODEL,
};
pub(super) const EFFORT: ModelEffort = ModelEffort::Low;
pub(crate) const TIMEOUT: Duration =
    Duration::from_secs(phoenix_db::coordinator_scanner::SCAN_TIMEOUT_SECONDS);

pub(crate) fn eligible_service(registry: &ModelRegistry) -> Option<Arc<dyn LlmService>> {
    if !registry.is_builtin_model(MODEL) {
        return None;
    }
    first_eligible_plan(
        registry
            .plans_for_model(MODEL)
            .iter()
            .map(|plan| plan.as_str().to_owned()),
        |plan| {
            registry
                .validate_execution_route(MODEL, plan, Some(EFFORT))
                .is_ok()
                && route_allows_scan_output(registry, plan)
        },
        |plan| registry.get_execution_service(MODEL, plan),
    )
}

/// A route whose configured output cap is below the scanner's fixed output
/// budget cannot carry a scan request.
fn route_allows_scan_output(registry: &ModelRegistry, plan: &str) -> bool {
    let Ok(plan) = phoenix_llm::AccessPlanName::parse(plan) else {
        return false;
    };
    registry
        .output_token_limit_for_route(&phoenix_llm::RouteId::new(MODEL, plan))
        .is_none_or(|limit| limit >= MAX_OUTPUT_TOKENS)
}

/// First plan, in routing order, whose route serves the scanner effort and
/// whose service has an eligible identity.
pub(super) fn first_eligible_plan(
    plans: impl IntoIterator<Item = String>,
    route_supports_effort: impl Fn(&str) -> bool,
    service_for: impl Fn(&str) -> Option<Arc<dyn LlmService>>,
) -> Option<Arc<dyn LlmService>> {
    plans
        .into_iter()
        .filter(|plan| route_supports_effort(plan))
        .filter_map(|plan| service_for(&plan))
        .find(|service| eligible_identity(service.as_ref()))
}

pub(super) fn eligible_identity(service: &dyn LlmService) -> bool {
    service.model_id() == MODEL
        && service.outbound_model_name() == Some(MODEL)
        && (service.uses_codex_bridge() || service.uses_official_openai_responses())
}

pub(super) fn endpoint_hash(service: &dyn LlmService) -> [u8; 32] {
    Sha256::digest(service.continuation_route_key().as_bytes()).into()
}

pub(crate) struct BoundedRequest {
    request: LlmRequest,
    content_bytes: usize,
}

impl BoundedRequest {
    pub(super) fn new(system: &str, input: &impl Serialize) -> Result<Self, String> {
        Self::for_cache_key(system, input, "coordinator-scanner-v1")
    }

    pub(crate) fn for_cache_key(
        system: &str,
        input: &impl Serialize,
        key: &str,
    ) -> Result<Self, String> {
        let input = serde_json::to_string(input)
            .map_err(|error| format!("scanner input serialization failed: {error}"))?;
        let content_bytes = system.len().saturating_add(input.len());
        if content_bytes > MAX_CONTENT_BYTES {
            return Err(format!(
                "scanner inference content exceeds {MAX_CONTENT_BYTES} bytes: {content_bytes}"
            ));
        }
        Ok(Self {
            request: LlmRequest {
                system: vec![SystemContent::new(system)],
                messages: vec![LlmMessage {
                    source_message_id: None,
                    role: MessageRole::User,
                    content: vec![ContentBlock::text(input)],
                }],
                provider_replay: None,
                output_replay: vec![],
                tool_availability: ToolAvailability::all(vec![]),
                max_tokens: MAX_OUTPUT_TOKENS,
                effective_effort: EffectiveEffort::explicit(EFFORT),
                service_tier: EffectiveServiceTier::Standard,
                telemetry: None,
                cache_key: PromptCacheKey::stable(key),
            },
            content_bytes,
        })
    }

    pub(crate) fn request(&self) -> &LlmRequest {
        &self.request
    }

    pub(crate) fn content_bytes(&self) -> usize {
        self.content_bytes
    }
}

pub(crate) fn complete_text(response: &LlmResponse) -> Result<String, &'static str> {
    if !response.end_turn {
        return Err("scanner output is incomplete or truncated");
    }
    if !response.usage_observation.output {
        return Err("scanner output token usage is unavailable");
    }
    if response.usage.output_tokens > u64::from(MAX_OUTPUT_TOKENS) {
        return Err("scanner output exceeds the accepted reported-token bound");
    }
    let mut text = String::new();
    for block in &response.content {
        match block {
            ContentBlock::Text { text: fragment } => {
                if text.len().saturating_add(fragment.len()) > MAX_OUTPUT_BYTES {
                    return Err("scanner output exceeds the accepted UTF8-byte bound");
                }
                text.push_str(fragment);
            }
            ContentBlock::Image { .. }
            | ContentBlock::ToolUse { .. }
            | ContentBlock::ToolResult { .. }
            | ContentBlock::ServerToolUse { .. }
            | ContentBlock::ToolSearchToolResult { .. }
            | ContentBlock::WebSearchToolResult { .. }
            | ContentBlock::WebFetchToolResult { .. }
            | ContentBlock::CodeExecutionToolResult { .. }
            | ContentBlock::BashCodeExecutionToolResult { .. }
            | ContentBlock::TextEditorCodeExecutionToolResult { .. }
            | ContentBlock::McpToolUse { .. }
            | ContentBlock::McpToolResult { .. } => {
                return Err("scanner output contains a non-text or tool block");
            }
        }
    }
    if text.trim().is_empty() {
        return Err("scanner output contains no complete result");
    }
    Ok(text)
}
