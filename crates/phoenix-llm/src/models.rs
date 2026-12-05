//! Centralized model definitions for all LLM providers
//!
use std::collections::HashSet;

use phoenix_core::domain::llm_types::{ModelEffort, ServiceTier};

/// Endpoint-specific request addressing. Never use this value to infer model capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestModelName(String);

impl RequestModelName {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for RequestModelName {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for RequestModelName {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffortCapabilities {
    Unsupported,
    Unknown,
    Supported(SupportedEffortCapabilities),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceTierCapabilities {
    Unsupported,
    Supported,
}

impl serde::Serialize for ServiceTierCapabilities {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(match self {
            Self::Unsupported => "unsupported",
            Self::Supported => "supported",
        })
    }
}

impl ServiceTierCapabilities {
    #[must_use]
    pub const fn supports(self, tier: ServiceTier) -> bool {
        matches!((self, tier), (Self::Supported, ServiceTier::Fast))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportedEffortCapabilities {
    levels: Vec<ModelEffort>,
    native_default: NativeDefault,
}

impl SupportedEffortCapabilities {
    #[must_use]
    pub fn levels(&self) -> &[ModelEffort] {
        &self.levels
    }

    #[must_use]
    pub const fn native_default(&self) -> NativeDefault {
        self.native_default
    }
}

impl serde::Serialize for EffortCapabilities {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        match self {
            Self::Unsupported => map.serialize_entry("support", "unsupported")?,
            Self::Unknown => map.serialize_entry("support", "unknown")?,
            Self::Supported(capabilities) => {
                map.serialize_entry("support", "supported")?;
                map.serialize_entry("levels", capabilities.levels())?;
                map.serialize_entry("native_default", &capabilities.native_default())?;
            }
        }
        map.end()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeDefault {
    Known(ModelEffort),
    Unknown,
}

fn effort_levels_are_unique(levels: &[ModelEffort]) -> bool {
    levels
        .iter()
        .enumerate()
        .all(|(index, level)| !levels[..index].contains(level))
}

impl EffortCapabilities {
    #[must_use]
    pub const fn unsupported() -> Self {
        Self::Unsupported
    }

    #[must_use]
    pub const fn unknown() -> Self {
        Self::Unknown
    }

    /// # Panics
    ///
    /// Panics when `levels` is empty or contains duplicates, or when a known
    /// native default is not one of the supported levels.
    #[must_use]
    pub fn supported(levels: &[ModelEffort], native_default: NativeDefault) -> Self {
        assert!(
            !levels.is_empty(),
            "supported effort levels must be non-empty"
        );
        assert!(
            effort_levels_are_unique(levels),
            "supported effort levels must be unique"
        );
        if let NativeDefault::Known(level) = native_default {
            assert!(
                levels.contains(&level),
                "native effort default must be a supported level"
            );
        }
        Self::Supported(SupportedEffortCapabilities {
            levels: levels.to_vec(),
            native_default,
        })
    }

    #[must_use]
    pub fn supported_known(levels: &[ModelEffort], native_default: ModelEffort) -> Self {
        Self::supported(levels, NativeDefault::Known(native_default))
    }

    #[must_use]
    pub fn supported_unknown(levels: &[ModelEffort]) -> Self {
        Self::supported(levels, NativeDefault::Unknown)
    }

    #[must_use]
    pub fn supports(&self, effort: ModelEffort) -> bool {
        matches!(self, Self::Supported(capabilities) if capabilities.levels().contains(&effort))
    }
}

const EFFORT_LEVELS_ANTHROPIC_BASE: &[ModelEffort] = &[
    ModelEffort::Low,
    ModelEffort::Medium,
    ModelEffort::High,
    ModelEffort::Max,
];
const EFFORT_LEVELS_ANTHROPIC_XHIGH: &[ModelEffort] = &[
    ModelEffort::Low,
    ModelEffort::Medium,
    ModelEffort::High,
    ModelEffort::Xhigh,
    ModelEffort::Max,
];
const EFFORT_LEVELS_GPT_55_PLUS: &[ModelEffort] = &[
    ModelEffort::None,
    ModelEffort::Low,
    ModelEffort::Medium,
    ModelEffort::High,
    ModelEffort::Xhigh,
    ModelEffort::Max,
];
const EFFORT_LEVELS_GPT_6_ASTRA: &[ModelEffort] = &[
    ModelEffort::Low,
    ModelEffort::Medium,
    ModelEffort::High,
    ModelEffort::Xhigh,
    ModelEffort::Max,
];
fn effort_anthropic_base() -> EffortCapabilities {
    EffortCapabilities::supported_known(EFFORT_LEVELS_ANTHROPIC_BASE, ModelEffort::High)
}

fn effort_anthropic_xhigh() -> EffortCapabilities {
    EffortCapabilities::supported_known(EFFORT_LEVELS_ANTHROPIC_XHIGH, ModelEffort::High)
}

/// Opus 5.5 shares the xhigh-capable Anthropic effort set but its native
/// default is `medium`, not `high`. It must not reuse [`effort_anthropic_xhigh`]:
/// omitting `output_config` on a no-override request has to represent the true
/// native default the model applies.
fn effort_anthropic_opus_55() -> EffortCapabilities {
    EffortCapabilities::supported_known(EFFORT_LEVELS_ANTHROPIC_XHIGH, ModelEffort::Medium)
}

fn effort_gpt_55_plus() -> EffortCapabilities {
    EffortCapabilities::supported_known(EFFORT_LEVELS_GPT_55_PLUS, ModelEffort::Medium)
}

fn effort_gpt_6_astra() -> EffortCapabilities {
    EffortCapabilities::supported_known(EFFORT_LEVELS_GPT_6_ASTRA, ModelEffort::Low)
}

fn effort_gpt_6_sol_luna_direct() -> EffortCapabilities {
    EffortCapabilities::supported_known(EFFORT_LEVELS_GPT_55_PLUS, ModelEffort::Medium)
}

fn effort_gpt_6_sol_luna_codex() -> EffortCapabilities {
    EffortCapabilities::supported_known(EFFORT_LEVELS_GPT_6_ASTRA, ModelEffort::Medium)
}

/// Per-model metadata surfaced to API consumers (the `/api/models` response and
/// the model picker). Built by [`super::ModelRegistry::available_model_info`]
/// from a [`ModelSpec`] plus the live service's effective context window.
#[derive(Debug, serde::Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub provider: String,
    pub description: String,
    pub context_window: usize,
    pub recommended: bool,
    pub effort_capabilities: EffortCapabilities,
    pub service_tier_capabilities: ServiceTierCapabilities,
    /// Plan serving the fields above (first routed plan in routing order).
    pub default_access_plan: String,
    /// Every routed plan for this model, in routing order.
    pub access_plans: Vec<ModelAccessRoute>,
}

/// Route-specific capabilities of one (model, access plan) route.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ModelAccessRoute {
    pub plan: String,
    pub context_window: usize,
    pub effort_capabilities: EffortCapabilities,
    pub service_tier_capabilities: ServiceTierCapabilities,
}

/// Backend route + wire protocol used for a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelBackend {
    /// Anthropic Messages-compatible backend.
    Anthropic,
    /// `OpenAI` Responses-compatible backend.
    OpenAIResponses,
    /// `OpenAI` Chat Completions-compatible backend.
    OpenAIChatCompletions,
    /// In-process deterministic mock backend.
    Mock,
}

impl ModelBackend {
    /// Display name surfaced in `/api/models` and usage reports.
    #[must_use]
    pub fn display_name(self) -> &'static str {
        match self {
            ModelBackend::Anthropic => "Anthropic",
            ModelBackend::OpenAIResponses | ModelBackend::OpenAIChatCompletions => "OpenAI",
            ModelBackend::Mock => "Mock",
        }
    }

    /// Lowercase backend name for compatibility headers.
    #[must_use]
    pub fn header_value(self) -> &'static str {
        match self {
            ModelBackend::Anthropic => "anthropic",
            ModelBackend::OpenAIResponses | ModelBackend::OpenAIChatCompletions => "openai",
            ModelBackend::Mock => "mock",
        }
    }

    #[must_use]
    pub fn default_family(self) -> &'static str {
        match self {
            Self::Anthropic => "Anthropic",
            Self::OpenAIResponses | Self::OpenAIChatCompletions => "OpenAI",
            Self::Mock => "Mock",
        }
    }

    pub(crate) fn api_format(self) -> ApiFormat {
        match self {
            ModelBackend::Anthropic | ModelBackend::Mock => ApiFormat::Anthropic,
            ModelBackend::OpenAIResponses => ApiFormat::OpenAIResponses,
            ModelBackend::OpenAIChatCompletions => ApiFormat::OpenAIChatCompletions,
        }
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExternalBackend {
    #[serde(rename = "anthropic", alias = "anthropic_messages")]
    Anthropic,
    #[serde(rename = "openai_responses")]
    OpenAIResponses,
    #[serde(rename = "openai_chat_completions")]
    OpenAIChatCompletions,
}

impl From<ExternalBackend> for ModelBackend {
    fn from(value: ExternalBackend) -> Self {
        match value {
            ExternalBackend::Anthropic => ModelBackend::Anthropic,
            ExternalBackend::OpenAIResponses => ModelBackend::OpenAIResponses,
            ExternalBackend::OpenAIChatCompletions => ModelBackend::OpenAIChatCompletions,
        }
    }
}

/// API format / wire protocol
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiFormat {
    /// Anthropic Messages API
    Anthropic,
    /// `OpenAI` Responses API
    OpenAIResponses,
    /// `OpenAI` Chat Completions API
    OpenAIChatCompletions,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ExternalModelSpec {
    id: String,
    api_name: Option<String>,
    backend: ExternalBackend,
    family: Option<String>,
    description: String,
    context_window: usize,
    /// REQ-LLM-004f: required. Phoenix sends the model's declared output
    /// maximum as the resolved request budget; a model that cannot declare
    /// one cannot be registered rather than being defaulted.
    max_output_tokens: u32,
    recommended: bool,
    supports_tool_search: bool,
    effort_capabilities: Option<ExternalEffortCapabilities>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "support", deny_unknown_fields)]
enum ExternalEffortCapabilities {
    Unsupported {},
    Unknown {},
    Supported {
        levels: Vec<ModelEffort>,
        native_default: Option<ModelEffort>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelSource {
    BuiltIn,
    External,
}

/// Model specification with metadata
#[derive(Debug, Clone)]
pub struct ModelSpec {
    /// User-facing model ID (e.g., "claude-4.5-opus")
    pub id: String,
    /// Default endpoint request spelling. `api_name` in external model config sets this.
    pub default_request_name: RequestModelName,
    /// Backend route + wire protocol for this model.
    pub backend: ModelBackend,
    /// User-facing provider family.
    pub family: String,
    /// Human-readable description
    pub description: String,
    /// Platform-API context window ceiling. **Not** route-aware — the codex
    /// bridge clamps this lower for every `OpenAI` model. Use
    /// [`Self::context_window_for`] to get the value that actually applies to
    /// a specific routed service. `pub(super)` so siblings inside this crate
    /// (which know whether they're on a bridge route) can still read it
    /// directly when needed; external callers must go through the method.
    pub(super) context_window: usize,
    /// Declared output-token maximum for this route (REQ-LLM-004f): the
    /// single resolved budget Phoenix sends and reserves for every request.
    /// There is no Phoenix-internal fallback for a missing value — built-in
    /// specs declare a verified maximum and external registration rejects a
    /// model that omits one.
    pub(super) max_output_tokens: u32,
    /// Recommended for most users (shown by default in UI)
    pub recommended: bool,
    /// Whether this model supports Anthropic's tool search feature
    pub supports_tool_search: bool,
    /// Where this model definition came from. External `OpenAI`-compatible
    /// specs bypass the Codex bridge because their endpoint is operator-configured,
    /// not `ChatGPT`'s backend.
    pub source: ModelSource,
    /// Route-aware effort capabilities. Built-in specs describe the native
    /// provider defaults, while external specs carry validated optional metadata
    /// when an operator knows the target route's support. When absent on an
    /// external model, Phoenix represents that absence honestly instead of
    /// fabricating unsupported/optional/native.
    pub effort_capabilities: EffortCapabilities,
    /// Route-aware Responses API fast-mode capability.
    pub service_tier_capabilities: ServiceTierCapabilities,
}

impl ModelSpec {
    /// Effective context window for this model when reached via `service`.
    /// The single point where the "codex bridge caps at 272K regardless of
    /// platform-API ceiling" rule lives. Every consumer that needs a real
    /// ceiling goes through here — the raw `context_window` field is
    /// `pub(super)` so external code can't accidentally read the unclamped
    /// value.
    pub fn context_window_for(&self, service: &dyn crate::LlmService) -> usize {
        if service.uses_codex_bridge() {
            crate::CODEX_BRIDGE_CONTEXT_WINDOW
        } else {
            self.context_window
        }
    }

    #[must_use]
    pub const fn output_token_limit(&self) -> u32 {
        self.max_output_tokens
    }

    #[must_use]
    pub fn effort_capabilities_for(&self, service: &dyn crate::LlmService) -> EffortCapabilities {
        if matches!(self.id.as_str(), "gpt-6-sol" | "gpt-6-luna") {
            if service.uses_codex_bridge() {
                effort_gpt_6_sol_luna_codex()
            } else {
                effort_gpt_6_sol_luna_direct()
            }
        } else {
            self.effort_capabilities.clone()
        }
    }

    #[must_use]
    pub fn service_tier_capabilities_for(
        &self,
        service: &dyn crate::LlmService,
    ) -> ServiceTierCapabilities {
        let openai_fast = service.uses_codex_bridge()
            || (matches!(
                self.id.as_str(),
                "gpt-6.2-astra"
                    | "gpt-6.2-sol"
                    | "gpt-6.1-terra"
                    | "gpt-6-astra"
                    | "gpt-6.1-sol"
                    | "gpt-6-sol"
                    | "gpt-6-luna"
            ) && service.uses_official_openai_responses());
        // Anthropic Fast mode is exposed on the official direct Claude API only. A compatible/proxy base URL or a cloud route
        // must not advertise it, so gate on the official-Anthropic route.
        let anthropic_fast = self.backend == ModelBackend::Anthropic
            && matches!(self.id.as_str(), "claude-opus-5-5" | "claude-fable-5-2")
            && service.uses_official_anthropic();
        if openai_fast || anthropic_fast {
            self.service_tier_capabilities
        } else {
            ServiceTierCapabilities::Unsupported
        }
    }
}

/// Parse additional model specs from the `PHOENIX_LLM_MODELS` inline JSON format.
///
/// `api_name` defaults to `id`, so compatible backend aliases can be trialled
/// without duplicating the same identifier in config.
///
/// # Errors
/// Returns valid model specs. Invalid entries are logged and skipped so one bad
/// item does not suppress the rest of the configured external models.
pub fn parse_external_models(raw: &str) -> Result<Vec<ModelSpec>, String> {
    let specs: Vec<serde_json::Value> =
        serde_json::from_str(raw).map_err(|_| "invalid JSON for PHOENIX_LLM_MODELS".to_string())?;

    let mut parsed = Vec::new();
    for (index, value) in specs.into_iter().enumerate() {
        match parse_external_model_entry(index, value) {
            Ok(spec) => parsed.push(spec),
            Err(error) => {
                tracing::warn!(error = %error, "ignoring invalid PHOENIX_LLM_MODELS entry");
            }
        }
    }
    Ok(parsed)
}

fn parse_external_model_entry(index: usize, value: serde_json::Value) -> Result<ModelSpec, String> {
    let model_id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("<missing id>")
        .to_owned();
    let spec = serde_json::from_value::<ExternalModelSpec>(value).map_err(|error| {
        format!("model '{model_id}' at index {index} has invalid shape: {error}")
    })?;
    external_model_spec_from_config(index, spec)
}

fn validate_external_effort_capabilities(
    spec: &ExternalModelSpec,
) -> Result<EffortCapabilities, String> {
    let Some(caps) = spec.effort_capabilities.as_ref() else {
        return Ok(EffortCapabilities::unknown());
    };
    match caps {
        ExternalEffortCapabilities::Unsupported {} => Ok(EffortCapabilities::unsupported()),
        ExternalEffortCapabilities::Unknown {} => Ok(EffortCapabilities::unknown()),
        ExternalEffortCapabilities::Supported {
            levels,
            native_default,
        } => {
            if levels.is_empty() {
                return Err(format!(
                    "model '{}' must declare at least one supported effort level",
                    spec.id
                ));
            }
            if !effort_levels_are_unique(levels) {
                return Err(format!(
                    "model '{}' must not declare duplicate supported effort levels",
                    spec.id
                ));
            }
            if matches!(spec.backend, ExternalBackend::Anthropic)
                && levels
                    .iter()
                    .any(|level| matches!(level, ModelEffort::None | ModelEffort::Minimal))
            {
                return Err(format!(
                    "model '{}' declares an Anthropic-invalid effort level",
                    spec.id
                ));
            }
            let native_default = match native_default {
                Some(level) => {
                    if !levels.contains(level) {
                        return Err(format!(
                            "model '{}' effort native_default must be included in supported levels",
                            spec.id
                        ));
                    }
                    NativeDefault::Known(*level)
                }
                None => NativeDefault::Unknown,
            };
            Ok(EffortCapabilities::supported(levels, native_default))
        }
    }
}

pub(super) fn external_model_spec_from_config(
    index: usize,
    spec: ExternalModelSpec,
) -> Result<ModelSpec, String> {
    let id = spec.id.trim().to_string();
    if id.is_empty() {
        return Err(format!("model at index {index} has an empty id"));
    }
    let api_name = spec
        .api_name
        .as_ref()
        .map_or_else(|| id.clone(), |name| name.trim().to_string());
    if api_name.is_empty() {
        return Err(format!("model '{id}' has an empty api_name"));
    }
    let description = spec.description.trim().to_string();
    if description.is_empty() {
        return Err(format!("model '{id}' has an empty description"));
    }
    if spec.context_window == 0 {
        return Err(format!("model '{id}' has invalid context_window 0"));
    }
    let effort_capabilities = validate_external_effort_capabilities(&spec)?;
    let backend: ModelBackend = spec.backend.into();
    let family = match spec.family {
        Some(value) if value.trim().is_empty() => {
            return Err(format!("model '{id}' has an empty family"));
        }
        Some(value) => value.trim().to_string(),
        None => backend.default_family().to_string(),
    };
    // REQ-LLM-004f: the declared output maximum is the one resolved request
    // budget; there is no Phoenix-internal fallback to invent one for a model
    // that omits it, so a missing or invalid declaration is rejected here
    // rather than silently defaulted.
    if spec.max_output_tokens == 0
        || usize::try_from(spec.max_output_tokens).unwrap_or(usize::MAX) >= spec.context_window
    {
        return Err(format!(
            "model '{id}' has invalid max_output_tokens {} for context_window {}",
            spec.max_output_tokens, spec.context_window
        ));
    }
    Ok(ModelSpec {
        id,
        default_request_name: api_name.into(),
        backend,
        family,
        description,
        context_window: spec.context_window,
        max_output_tokens: spec.max_output_tokens,
        recommended: spec.recommended,
        supports_tool_search: spec.supports_tool_search,
        source: ModelSource::External,
        effort_capabilities,
        service_tier_capabilities: ServiceTierCapabilities::Unsupported,
    })
}

/// Merge built-in models with externally configured additions.
///
/// Duplicate IDs are rejected: the first definition wins, which preserves the
/// built-in model contract and prevents silent overrides from config.
#[must_use]
pub fn merge_model_specs(mut builtins: Vec<ModelSpec>, external: &[ModelSpec]) -> Vec<ModelSpec> {
    let mut ids: HashSet<String> = builtins.iter().map(|spec| spec.id.clone()).collect();
    for spec in external {
        if !ids.insert(spec.id.clone()) {
            tracing::warn!(
                model_id = %spec.id,
                "external model duplicate id ignored; built-in or earlier configured model kept"
            );
            continue;
        }
        builtins.push(spec.clone());
    }
    builtins
}

/// Get all available model specifications
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn all_models() -> Vec<ModelSpec> {
    vec![
        // Anthropic models
        // Note: 4.6+ models use stable (non-dated) API IDs; id matches api_name for correct lookup.
        // Anthropic 4.6+ models have 1M-token context windows natively as of
        // their 2026-03-13 GA. The `context-1m-2025-08-07` beta header was
        // retired April 30, 2026 and is no longer required (or accepted on
        // older models). See migration 009 for legacy `-1m` id rewrite.
        ModelSpec {
            id: "claude-fable-5-2".into(),
            default_request_name: "claude-fable-5-2".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Fable 5.2 (frontier reasoning, adaptive thinking)".into(),
            context_window: 1_000_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_anthropic_xhigh(),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "claude-opus-5-5".into(),
            default_request_name: "claude-opus-5-5".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Opus 5.5 (most capable, adaptive thinking)".into(),
            context_window: 1_000_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_anthropic_opus_55(),
            // Fast mode is available only on the official direct Claude API
            // route; `service_tier_capabilities_for` gates this per route so a
            // compatible/proxy base URL is not falsely advertised as Fast.
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "claude-opus-4-8".into(),
            default_request_name: "claude-opus-4-8".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Opus 4.8 (most capable, slower)".into(),
            context_window: 1_000_000,
            // Anthropic Messages API documented output ceiling for current-generation models.
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_anthropic_xhigh(),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "claude-opus-4-7".into(),
            default_request_name: "claude-opus-4-7".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Opus 4.7 (legacy)".into(),
            context_window: 1_000_000,
            // Anthropic Messages API documented output ceiling for this legacy generation.
            max_output_tokens: 128_000,
            recommended: false,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_anthropic_xhigh(),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "claude-opus-4-6".into(),
            default_request_name: "claude-opus-4-6".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Opus 4.6 (legacy)".into(),
            context_window: 1_000_000,
            // Anthropic Messages API documented output ceiling for this legacy generation.
            max_output_tokens: 128_000,
            recommended: false,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_anthropic_base(),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "claude-sonnet-5-5".into(),
            default_request_name: "claude-sonnet-5-5".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Sonnet 5.5 (balanced performance, adaptive thinking)".into(),
            context_window: 1_000_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_anthropic_xhigh(),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "claude-sonnet-5".into(),
            default_request_name: "claude-sonnet-5".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Sonnet 5 (balanced performance)".into(),
            context_window: 1_000_000,
            // Anthropic Messages API documented output ceiling for current-generation models.
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_anthropic_xhigh(),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "claude-sonnet-4-6".into(),
            default_request_name: "claude-sonnet-4-6".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Sonnet 4.6 (legacy)".into(),
            context_window: 1_000_000,
            // Anthropic Messages API documented output ceiling for this legacy generation.
            max_output_tokens: 128_000,
            recommended: false,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_anthropic_base(),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "claude-haiku-5-5".into(),
            default_request_name: "claude-haiku-5-5".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Haiku 5.5 (fast, efficient, adaptive thinking)".into(),
            context_window: 1_000_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: true,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_known(
                EFFORT_LEVELS_ANTHROPIC_XHIGH,
                ModelEffort::Medium,
            ),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "claude-haiku-4-5".into(),
            default_request_name: "claude-haiku-4-5-20251001".into(),
            backend: ModelBackend::Anthropic,
            family: "Anthropic".into(),
            description: "Claude Haiku 4.5 (fast, efficient)".into(),
            context_window: 200_000,
            // Anthropic Messages API documented output ceiling for the Haiku line.
            max_output_tokens: 64_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::unsupported(),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "google/gemini-4-neon".into(),
            default_request_name: "google/gemini-4-neon".into(),
            backend: ModelBackend::OpenAIChatCompletions,
            family: "Google".into(),
            description: "Gemini 4 Neon (frontier coding and reasoning)".into(),
            context_window: 1_048_576,
            max_output_tokens: 65_536,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_unknown(&[
                ModelEffort::Low,
                ModelEffort::Medium,
                ModelEffort::High,
            ]),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "google/gemini-4-hydrogen".into(),
            default_request_name: "google/gemini-4-hydrogen".into(),
            backend: ModelBackend::OpenAIChatCompletions,
            family: "Google".into(),
            description: "Gemini 4 Hydrogen (fast, efficient agentic work)".into(),
            context_window: 1_048_576,
            max_output_tokens: 65_536,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_unknown(&[
                ModelEffort::Low,
                ModelEffort::Medium,
                ModelEffort::High,
            ]),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "google/gemini-4-carbon".into(),
            default_request_name: "google/gemini-4-carbon".into(),
            backend: ModelBackend::OpenAIChatCompletions,
            family: "Google".into(),
            description: "Gemini 4 Carbon (most capable Gemini reasoning)".into(),
            context_window: 1_048_576,
            max_output_tokens: 65_536,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_unknown(&[
                ModelEffort::Low,
                ModelEffort::Medium,
                ModelEffort::High,
            ]),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "google/gemini-4-argon".into(),
            default_request_name: "google/gemini-4-argon".into(),
            backend: ModelBackend::OpenAIChatCompletions,
            family: "Google".into(),
            description: "Gemini 4 Argon (efficient frontier reasoning)".into(),
            context_window: 1_048_576,
            max_output_tokens: 65_536,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_unknown(&[
                ModelEffort::Low,
                ModelEffort::Medium,
                ModelEffort::High,
            ]),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        ModelSpec {
            id: "google/gemini-3.8-flash".into(),
            default_request_name: "google/gemini-3.8-flash".into(),
            backend: ModelBackend::OpenAIChatCompletions,
            family: "Google".into(),
            description: "Gemini 3.8 Flash (fast, low-latency agentic work)".into(),
            context_window: 1_048_576,
            max_output_tokens: 65_536,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_unknown(&[
                ModelEffort::Low,
                ModelEffort::Medium,
                ModelEffort::High,
            ]),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
        // OpenAI models
        // Context windows here are the platform-API ceilings. The codex bridge
        // caps every built-in OpenAI Responses model at 272K regardless — that
        // override is applied at registration time in `registry.rs` when the
        // bridge path is selected, so this spec's value reaches the runtime
        // only for direct/provider-compatible routes.
        ModelSpec {
            id: "gpt-6.2-astra".into(),
            default_request_name: "gpt-6.2-astra".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-6.2 Astra (most capable)".into(),
            context_window: 1_050_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_unknown(EFFORT_LEVELS_GPT_6_ASTRA),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-6.2-sol".into(),
            default_request_name: "gpt-6.2-sol".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-6.2 Sol (balanced speed and intelligence)".into(),
            context_window: 1_050_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_unknown(EFFORT_LEVELS_GPT_6_ASTRA),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-6.1-terra".into(),
            default_request_name: "gpt-6.1-terra".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-6.1 Terra (visual reasoning, fast and efficient)".into(),
            context_window: 1_050_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_gpt_6_sol_luna_direct(),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-6-astra".into(),
            default_request_name: "gpt-6-astra".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-6 Astra (most capable)".into(),
            context_window: 1_050_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_gpt_6_astra(),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-6.1-sol".into(),
            default_request_name: "gpt-6.1-sol".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-6.1 Sol (balanced speed and intelligence)".into(),
            context_window: 1_050_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::supported_known(
                EFFORT_LEVELS_GPT_6_ASTRA,
                ModelEffort::Medium,
            ),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-6-sol".into(),
            default_request_name: "gpt-6-sol".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-6 Sol (workhorse)".into(),
            context_window: 1_050_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_gpt_6_sol_luna_direct(),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-6-luna".into(),
            default_request_name: "gpt-6-luna".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-6 Luna (fast, affordable)".into(),
            context_window: 1_050_000,
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_gpt_6_sol_luna_direct(),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-5.6-sol".into(),
            default_request_name: "gpt-5.6-sol".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-5.6 Sol (frontier)".into(),
            context_window: 1_000_000,
            // OpenAI Responses API documented output ceiling across the current catalog.
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_gpt_55_plus(),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-5.6-luna".into(),
            default_request_name: "gpt-5.6-luna".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-5.6 Luna (frontier)".into(),
            context_window: 1_000_000,
            // OpenAI Responses API documented output ceiling across the current catalog.
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_gpt_55_plus(),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        ModelSpec {
            id: "gpt-5.6-terra".into(),
            default_request_name: "gpt-5.6-terra".into(),
            backend: ModelBackend::OpenAIResponses,
            family: "OpenAI".into(),
            description: "GPT-5.6 Terra (frontier)".into(),
            context_window: 1_000_000,
            // OpenAI Responses API documented output ceiling across the current catalog.
            max_output_tokens: 128_000,
            recommended: true,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: effort_gpt_55_plus(),
            service_tier_capabilities: ServiceTierCapabilities::Supported,
        },
        // Mock model for frontend development without API keys
        ModelSpec {
            id: "mock".into(),
            default_request_name: "mock".into(),
            backend: ModelBackend::Mock,
            family: "Mock".into(),
            description: "Mock (lorem ipsum for UI dev)".into(),
            context_window: 200_000,
            // Not a real provider ceiling; generous synthetic value for UI dev.
            max_output_tokens: 128_000,
            recommended: false,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: EffortCapabilities::unknown(),
            service_tier_capabilities: ServiceTierCapabilities::Unsupported,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "supported effort levels must be unique")]
    fn supported_effort_capabilities_reject_duplicate_levels() {
        let _ = EffortCapabilities::supported_unknown(&[ModelEffort::Low, ModelEffort::Low]);
    }

    #[test]
    fn catalog_output_maxima_are_explicit_and_fit_context() {
        for model in all_models() {
            let expected = if model.id == "claude-haiku-4-5" {
                64_000
            } else if model.backend == ModelBackend::OpenAIChatCompletions {
                65_536
            } else {
                128_000
            };
            assert_eq!(model.output_token_limit(), expected, "{}", model.id);
            assert!(usize::try_from(expected).unwrap() < model.context_window);
        }
    }

    #[test]
    fn external_glm_declares_its_full_output_budget_without_effort_metadata() {
        let models = parse_external_models(r#"[{"id":"glm-5-3","backend":"openai_chat_completions","description":"GLM","context_window":1048576,"max_output_tokens":131072,"recommended":true,"supports_tool_search":false}]"#).unwrap();
        assert_eq!(models[0].output_token_limit(), 131_072);
        assert_eq!(models[0].effort_capabilities, EffortCapabilities::Unknown);
    }

    #[test]
    fn parses_external_model_with_api_name_defaulting_to_id() {
        let models = parse_external_models(
            r#"[{"id":"baseten/moonshotai/Kimi-K2.6","backend":"anthropic","description":"Baseten Kimi K2.6 open-weight POC","context_window":262000,"max_output_tokens":32768,"recommended":false,"supports_tool_search":false}]"#,
        )
        .expect("external model config should parse");

        assert_eq!(models.len(), 1);
        let model = &models[0];
        assert_eq!(model.id, "baseten/moonshotai/Kimi-K2.6");
        assert_eq!(model.default_request_name.as_str(), model.id);
        assert_eq!(model.backend, ModelBackend::Anthropic);
        assert_eq!(model.backend.api_format(), ApiFormat::Anthropic);
        assert_eq!(model.context_window, 262_000);
        assert!(!model.supports_tool_search);
    }

    #[test]
    fn parses_documented_openai_external_names() {
        let models = parse_external_models(
            r#"[{"id":"openai-compatible/model","backend":"openai_responses","description":"OpenAI-compatible POC","context_window":128000,"max_output_tokens":32768,"recommended":false,"supports_tool_search":false}]"#,
        )
        .expect("documented OpenAI config values should parse");

        assert_eq!(models[0].backend, ModelBackend::OpenAIResponses);
        assert_eq!(models[0].backend.api_format(), ApiFormat::OpenAIResponses);
    }

    #[test]
    fn built_in_effort_capabilities_match_model_contracts() {
        let models = all_models();
        let by_id = |id: &str| {
            models
                .iter()
                .find(|model| model.id == id)
                .unwrap_or_else(|| panic!("missing built-in model {id}"))
        };

        let opus_55 = by_id("claude-opus-5-5");
        assert_eq!(opus_55.default_request_name.as_str(), "claude-opus-5-5");
        assert_eq!(opus_55.context_window, 1_000_000);
        assert_eq!(opus_55.output_token_limit(), 128_000);
        assert_eq!(opus_55.effort_capabilities, effort_anthropic_opus_55());
        assert!(opus_55.recommended);
        assert_eq!(
            opus_55.service_tier_capabilities,
            ServiceTierCapabilities::Supported
        );

        let sonnet_55 = by_id("claude-sonnet-5-5");
        assert_eq!(sonnet_55.default_request_name.as_str(), "claude-sonnet-5-5");
        assert_eq!(sonnet_55.context_window, 1_000_000);
        assert_eq!(sonnet_55.output_token_limit(), 128_000);
        assert_eq!(sonnet_55.effort_capabilities, effort_anthropic_xhigh());
        assert!(sonnet_55.recommended);
        assert_eq!(
            sonnet_55.service_tier_capabilities,
            ServiceTierCapabilities::Unsupported
        );

        assert_eq!(
            by_id("claude-sonnet-5").effort_capabilities,
            effort_anthropic_xhigh()
        );
        assert_eq!(
            by_id("claude-sonnet-4-6").effort_capabilities,
            effort_anthropic_base()
        );
        assert_eq!(
            by_id("claude-haiku-4-5").effort_capabilities,
            EffortCapabilities::Unsupported
        );
        assert_eq!(
            by_id("gpt-6-astra").effort_capabilities,
            effort_gpt_6_astra()
        );
        assert_eq!(by_id("gpt-6-astra").context_window, 1_050_000);
        assert_eq!(by_id("gpt-6-astra").output_token_limit(), 128_000);
        assert!(by_id("gpt-6-astra")
            .effort_capabilities
            .supports(ModelEffort::Max));
        assert!(!by_id("gpt-6-astra")
            .effort_capabilities
            .supports(ModelEffort::None));
        for id in ["gpt-6-sol", "gpt-6-luna"] {
            let model = by_id(id);
            assert_eq!(model.context_window, 1_050_000);
            assert_eq!(model.output_token_limit(), 128_000);
            assert_eq!(model.effort_capabilities, effort_gpt_6_sol_luna_direct());
            assert!(model.effort_capabilities.supports(ModelEffort::None));
            assert_eq!(
                model.service_tier_capabilities,
                ServiceTierCapabilities::Supported
            );
        }
        assert_eq!(
            by_id("gpt-5.6-sol").effort_capabilities,
            effort_gpt_55_plus()
        );
        assert!(by_id("gpt-5.6-sol")
            .effort_capabilities
            .supports(ModelEffort::Max));
        let openai_builtins = models
            .iter()
            .filter(|model| {
                model.backend == ModelBackend::OpenAIResponses
                    && model.source == ModelSource::BuiltIn
            })
            .map(|model| model.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            openai_builtins,
            std::collections::BTreeSet::from([
                "gpt-5.6-luna",
                "gpt-5.6-sol",
                "gpt-5.6-terra",
                "gpt-6.1-sol",
                "gpt-6.1-terra",
                "gpt-6.2-astra",
                "gpt-6.2-sol",
                "gpt-6-astra",
                "gpt-6-luna",
                "gpt-6-sol",
            ])
        );
    }

    #[test]
    fn flagship_additions_have_verified_capabilities() {
        let models = all_models();
        for (id, context, effort, fast) in [
            (
                "gpt-6.2-astra",
                1_050_000,
                EffortCapabilities::supported_unknown(EFFORT_LEVELS_GPT_6_ASTRA),
                ServiceTierCapabilities::Supported,
            ),
            (
                "gpt-6.2-sol",
                1_050_000,
                EffortCapabilities::supported_unknown(EFFORT_LEVELS_GPT_6_ASTRA),
                ServiceTierCapabilities::Supported,
            ),
            (
                "gpt-6.1-terra",
                1_050_000,
                effort_gpt_6_sol_luna_direct(),
                ServiceTierCapabilities::Supported,
            ),
            (
                "claude-fable-5-2",
                1_000_000,
                effort_anthropic_xhigh(),
                ServiceTierCapabilities::Supported,
            ),
            (
                "claude-haiku-5-5",
                1_000_000,
                EffortCapabilities::supported_known(
                    EFFORT_LEVELS_ANTHROPIC_XHIGH,
                    ModelEffort::Medium,
                ),
                ServiceTierCapabilities::Unsupported,
            ),
        ] {
            let model = models.iter().find(|model| model.id == id).unwrap();
            assert_eq!(model.default_request_name.as_str(), id);
            assert_eq!(model.context_window, context, "{id}");
            assert_eq!(model.output_token_limit(), 128_000, "{id}");
            assert_eq!(model.effort_capabilities, effort, "{id}");
            assert_eq!(model.service_tier_capabilities, fast, "{id}");
            assert!(model.recommended);
            assert!(model.effort_capabilities.supports(ModelEffort::Max));
            assert_eq!(
                model.effort_capabilities.supports(ModelEffort::None),
                id == "gpt-6.1-terra"
            );
        }
    }

    #[test]
    fn gpt_61_sol_model_contract() {
        let sol_61 = all_models()
            .into_iter()
            .find(|model| model.id == "gpt-6.1-sol")
            .unwrap();
        assert_eq!(sol_61.default_request_name.as_str(), "gpt-6.1-sol");
        assert_eq!(sol_61.context_window, 1_050_000);
        assert_eq!(sol_61.output_token_limit(), 128_000);
        assert_eq!(
            sol_61.effort_capabilities,
            EffortCapabilities::supported_known(EFFORT_LEVELS_GPT_6_ASTRA, ModelEffort::Medium)
        );
        assert!(!sol_61.effort_capabilities.supports(ModelEffort::None));
        assert_eq!(
            sol_61.service_tier_capabilities,
            ServiceTierCapabilities::Supported
        );
    }

    #[test]
    fn external_effort_metadata_distinguishes_unknown_unsupported_and_supported() {
        let models = parse_external_models(
            r#"[
                {"id":"absent","backend":"openai_responses","description":"Absent metadata","context_window":128000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false},
                {"id":"unsupported","backend":"anthropic","description":"Unsupported","context_window":128000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"unsupported"}},
                {"id":"known-levels","backend":"openai_responses","description":"Known levels","context_window":128000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"supported","levels":["low","high"]}}
            ]"#,
        )
        .expect("external models parse");

        assert_eq!(models[0].effort_capabilities, EffortCapabilities::Unknown);
        assert_eq!(
            models[1].effort_capabilities,
            EffortCapabilities::Unsupported
        );
        assert_eq!(
            models[2].effort_capabilities,
            EffortCapabilities::supported_unknown(&[ModelEffort::Low, ModelEffort::High])
        );
    }

    #[test]
    fn external_model_output_tokens_must_be_below_context_window() {
        // REQ-LLM-004f: there is no xhigh/max-specific output-capacity policy
        // any more; the only remaining rule is the general sanity check that
        // the declared output maximum fits under the context window.
        let models = parse_external_models(
            r#"[{"id":"small","backend":"openai_responses","description":"Small","context_window":50000,"max_output_tokens":50000,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"supported","levels":["xhigh"]}}]"#,
        )
        .expect("top-level external model array parses");
        assert!(models.is_empty());

        let models = parse_external_models(
            r#"[{"id":"large","backend":"openai_responses","description":"Large","context_window":128000,"max_output_tokens":64000,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"supported","levels":["xhigh"]}}]"#,
        )
        .expect("top-level external model array parses");
        assert_eq!(models.len(), 1);
    }

    #[test]
    fn missing_output_limit_diagnostic_names_the_model_and_field() {
        let error = parse_external_model_entry(
            3,
            serde_json::json!({
                "id": "legacy-glm", "backend": "openai_chat_completions",
                "description": "Legacy entry", "context_window": 1_048_576,
                "recommended": false, "supports_tool_search": false,
            }),
        )
        .unwrap_err();
        assert!(error.contains("legacy-glm"), "{error}");
        assert!(error.contains("max_output_tokens"), "{error}");
        assert!(error.contains("missing field"), "{error}");
    }

    #[test]
    fn external_model_missing_max_output_tokens_is_rejected() {
        // REQ-LLM-004f: Phoenix never invents a fallback output budget, so an
        // external model config that omits the declared maximum is rejected
        // at registration rather than silently defaulted.
        let models = parse_external_models(
            r#"[{"id":"no-output-cap","backend":"openai_responses","description":"Missing cap","context_window":128000,"recommended":false,"supports_tool_search":false}]"#,
        )
        .expect("top-level external model array parses");
        assert!(models.is_empty());
    }

    #[test]
    fn anthropic_external_models_reject_non_native_effort_levels() {
        let models = parse_external_models(
            r#"[{"id":"bad-anthropic","backend":"anthropic","description":"Bad","context_window":128000,"max_output_tokens":32768,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"supported","levels":["none","high"]}}]"#,
        )
        .expect("top-level external model array parses");
        assert!(models.is_empty());
    }

    #[test]
    fn external_native_default_must_be_supported() {
        let models = parse_external_models(
            r#"[{"id":"bad","backend":"openai_responses","description":"Bad metadata","context_window":128000,"max_output_tokens":32768,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"supported","levels":["low"],"native_default":"high"}}]"#,
        )
        .expect("top-level external model array parses");

        assert!(models.is_empty());
    }

    #[test]
    fn duplicate_external_effort_levels_reject_only_the_invalid_model() {
        let models = parse_external_models(
            r#"[
                {"id":"duplicate","backend":"openai_responses","description":"Duplicate metadata","context_window":128000,"max_output_tokens":32768,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"supported","levels":["low","low"]}},
                {"id":"valid","backend":"openai_responses","description":"Valid metadata","context_window":128000,"max_output_tokens":32768,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"supported","levels":["low","high"],"native_default":"high"}}
            ]"#,
        )
        .expect("top-level external model array parses");

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "valid");
        assert_eq!(
            models[0].effort_capabilities,
            EffortCapabilities::supported_known(
                &[ModelEffort::Low, ModelEffort::High],
                ModelEffort::High,
            )
        );
    }

    #[test]
    fn parses_chat_backend_with_independent_family_and_output_cap() {
        let models = parse_external_models(
            r#"[{"id":"example/chat-model","api_name":"provider/example/chat-model","backend":"openai_chat_completions","family":"Example AI","description":"Compatible chat model","context_window":128000,"max_output_tokens":8192,"recommended":false,"supports_tool_search":false}]"#,
        )
        .expect("chat model config should parse");

        let model = &models[0];
        assert_eq!(model.backend, ModelBackend::OpenAIChatCompletions);
        assert_eq!(model.backend.api_format(), ApiFormat::OpenAIChatCompletions);
        assert_eq!(model.family, "Example AI");
        assert_eq!(
            model.default_request_name.as_str(),
            "provider/example/chat-model"
        );
        assert_eq!(model.output_token_limit(), 8_192);
    }

    #[test]
    fn rejects_empty_family_and_output_cap_outside_context_window() {
        for raw in [
            r#"[{"id":"bad-family","backend":"openai_chat_completions","family":" ","description":"Bad","context_window":128000,"max_output_tokens":32768,"recommended":false,"supports_tool_search":false}]"#,
            r#"[{"id":"bad-output","backend":"openai_chat_completions","description":"Bad","context_window":8192,"max_output_tokens":8192,"recommended":false,"supports_tool_search":false}]"#,
        ] {
            assert!(parse_external_models(raw).unwrap().is_empty());
        }
    }

    #[test]
    fn skips_unknown_external_backend_entry() {
        let models = parse_external_models(
            r#"[{"id":"bad-openai","backend":"not-a-backend","description":"Bad backend","context_window":128000,"max_output_tokens":32768,"recommended":false,"supports_tool_search":false}]"#,
        )
        .expect("array syntax should parse even when an entry is invalid");

        assert!(models.is_empty());
    }

    #[test]
    fn skips_invalid_external_context_window_entry() {
        let models = parse_external_models(
            r#"[{"id":"bad","backend":"anthropic","description":"Bad","context_window":0,"recommended":false,"supports_tool_search":false}]"#,
        )
        .expect("array syntax should parse even when an entry is invalid");

        assert!(models.is_empty());
    }

    #[test]
    fn bad_external_models_json_is_rejected() {
        let err = parse_external_models("not json")
            .expect_err("top-level invalid JSON should still reject the config");

        assert_eq!(err, "invalid JSON for PHOENIX_LLM_MODELS");
    }

    #[test]
    fn duplicate_external_ids_do_not_override_builtins() {
        let external = parse_external_models(
            r#"[{"id":"claude-sonnet-4-6","api_name":"other-wire-name","backend":"anthropic","description":"Override attempt","context_window":123,"max_output_tokens":64,"recommended":false,"supports_tool_search":false}]"#,
        )
        .unwrap();

        let merged = merge_model_specs(all_models(), &external);
        let sonnet = merged
            .iter()
            .find(|spec| spec.id == "claude-sonnet-4-6")
            .unwrap();

        assert_ne!(sonnet.default_request_name.as_str(), "other-wire-name");
        assert_ne!(sonnet.context_window, 123);
    }
}
