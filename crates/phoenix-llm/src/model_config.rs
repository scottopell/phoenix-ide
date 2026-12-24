use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::Deserialize;

use crate::access::{
    format_llm_conflict, unconfigured_retired_model, validate_declared_access,
    warn_ignored_retired_model, RawPlan, RawRouting,
};
use crate::models::{external_model_spec_from_config, ExternalModelSpec};
use crate::{
    all_models, merge_model_specs, parse_external_models, AuthStyle, DeclaredAccess, ModelSpec,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum UserAuthHeader {
    Bearer,
    ApiKey,
}

impl From<UserAuthHeader> for AuthStyle {
    fn from(value: UserAuthHeader) -> Self {
        match value {
            UserAuthHeader::Bearer => Self::PlainBearer,
            UserAuthHeader::ApiKey => Self::ApiKey,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UserLlmConfig {
    pub api_key_helper: Option<String>,
    pub api_key_helper_ttl_ms: Option<u64>,
    pub auth_header: Option<UserAuthHeader>,
    pub default_model: Option<String>,
    pub anthropic_base_url: Option<String>,
    pub openai_base_url: Option<String>,
    pub openai_responses_base_url: Option<String>,
    pub openai_chat_completions_base_url: Option<String>,
    #[serde(default)]
    pub custom_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub request_tags: BTreeMap<String, String>,
    pub request_models: Option<BTreeMap<String, BTreeMap<String, String>>>,
}

#[derive(Debug, Default)]
pub(super) struct LoadedUserConfig {
    pub external_models: Vec<ModelSpec>,
    pub llm: Option<UserLlmConfig>,
    /// Declared access mode, validated against built-ins plus `external_models`.
    pub access: Option<DeclaredAccess>,
    pub compaction: CompactionThresholds,
}

/// Smallest context window `compaction.large_context_threshold` applies to.
const LARGE_CONTEXT_WINDOW_TOKENS: usize = 1_000_000;

/// Smallest accepted threshold. Standing instructions and tool schemas take
/// tens of thousands of tokens, so a much lower value leaves little room between compactions.
const MIN_COMPACTION_THRESHOLD_TOKENS: usize = 100_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCompaction {
    large_context_threshold: Option<usize>,
    #[serde(default)]
    models: BTreeMap<String, usize>,
}

/// Validated `[compaction]` token thresholds (REQ-LLM-020).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactionThresholds {
    large_context: Option<usize>,
    models: BTreeMap<String, usize>,
}

impl CompactionThresholds {
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn for_test_large_context(tokens: usize) -> Self {
        Self {
            large_context: Some(tokens),
            models: BTreeMap::new(),
        }
    }

    fn validate(raw: RawCompaction, catalog: &[ModelSpec]) -> Result<Self, String> {
        let check = |field: &str, tokens: usize| {
            if tokens < MIN_COMPACTION_THRESHOLD_TOKENS {
                return Err(format!(
                    "{field} must be at least {MIN_COMPACTION_THRESHOLD_TOKENS} tokens, got {tokens}"
                ));
            }
            Ok(tokens)
        };
        let large_context = raw
            .large_context_threshold
            .map(|tokens| check("compaction.large_context_threshold", tokens))
            .transpose()?;
        let mut models = BTreeMap::new();
        for (id, tokens) in raw.models {
            let tokens = check(&format!("compaction.models.\"{id}\""), tokens)?;
            if let Some(retired) = unconfigured_retired_model(catalog, &id) {
                warn_ignored_retired_model("compaction.models", retired);
                continue;
            }
            if !catalog.iter().any(|spec| spec.id == id) {
                return Err(format!("compaction.models: unknown model ID '{id}'"));
            }
            models.insert(id, tokens);
        }
        Ok(Self {
            large_context,
            models,
        })
    }

    /// The configured limit for `model_id` on a route with `context_window`.
    #[must_use]
    pub(super) fn limit_for(&self, model_id: &str, context_window: usize) -> Option<usize> {
        self.models.get(model_id).copied().or_else(|| {
            self.large_context
                .filter(|_| context_window >= LARGE_CONTEXT_WINDOW_TOKENS)
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelConfigFile {
    version: u32,
    llm: Option<UserLlmConfig>,
    models: Option<Vec<ExternalModelSpec>>,
    access: Option<BTreeMap<String, RawPlan>>,
    routing: Option<RawRouting>,
    compaction: Option<RawCompaction>,
    #[serde(rename = "agents")]
    _agents: Option<serde::de::IgnoredAny>,
    #[serde(rename = "tiers")]
    _tiers: Option<serde::de::IgnoredAny>,
    #[serde(rename = "mcp_servers")]
    _mcp_servers: Option<serde::de::IgnoredAny>,
}

fn validate_optional_nonblank(
    value: Option<String>,
    field: &str,
) -> Result<Option<String>, String> {
    value
        .map(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Err(format!("{field} must not be blank"))
            } else {
                Ok(trimmed.to_string())
            }
        })
        .transpose()
}

fn validate_llm(raw: UserLlmConfig) -> Result<UserLlmConfig, String> {
    if raw.api_key_helper_ttl_ms == Some(0) {
        return Err("llm.api_key_helper_ttl_ms must be greater than 0".to_string());
    }
    let mut custom_headers = BTreeMap::new();
    for (name, value) in raw.custom_headers {
        let name = name.trim();
        if name.is_empty() {
            return Err("llm.custom_headers keys must not be blank".to_string());
        }
        custom_headers.insert(name.to_string(), value.trim().to_string());
    }
    let mut request_tags = BTreeMap::new();
    for (key, value) in raw.request_tags {
        let key = key.trim();
        if key.is_empty() {
            return Err("llm.request_tags keys must not be blank".to_string());
        }
        request_tags.insert(key.to_string(), value.trim().to_string());
    }
    Ok(UserLlmConfig {
        api_key_helper: validate_optional_nonblank(raw.api_key_helper, "llm.api_key_helper")?,
        api_key_helper_ttl_ms: raw.api_key_helper_ttl_ms,
        auth_header: raw.auth_header,
        default_model: validate_optional_nonblank(raw.default_model, "llm.default_model")?,
        anthropic_base_url: validate_optional_nonblank(
            raw.anthropic_base_url,
            "llm.anthropic_base_url",
        )?,
        openai_base_url: validate_optional_nonblank(raw.openai_base_url, "llm.openai_base_url")?,
        openai_responses_base_url: validate_optional_nonblank(
            raw.openai_responses_base_url,
            "llm.openai_responses_base_url",
        )?,
        openai_chat_completions_base_url: validate_optional_nonblank(
            raw.openai_chat_completions_base_url,
            "llm.openai_chat_completions_base_url",
        )?,
        custom_headers,
        request_tags,
        request_models: raw.request_models,
    })
}

/// `[access]` / `[routing]` as parsed; validated once the catalog is known.
pub(super) struct RawAccessSection {
    plans: BTreeMap<String, RawPlan>,
    routing: Option<RawRouting>,
}

pub(super) struct ParsedUserConfig {
    pub models: Option<Vec<ModelSpec>>,
    pub llm: Option<UserLlmConfig>,
    pub access: Option<RawAccessSection>,
    compaction: Option<RawCompaction>,
}

/// `[llm]` fields that carry a value, for the `[access]` mixing error.
fn present_llm_fields(llm: &UserLlmConfig) -> Vec<&'static str> {
    [
        ("llm.api_key_helper", llm.api_key_helper.is_some()),
        (
            "llm.api_key_helper_ttl_ms",
            llm.api_key_helper_ttl_ms.is_some(),
        ),
        ("llm.auth_header", llm.auth_header.is_some()),
        ("llm.default_model", llm.default_model.is_some()),
        ("llm.anthropic_base_url", llm.anthropic_base_url.is_some()),
        ("llm.openai_base_url", llm.openai_base_url.is_some()),
        (
            "llm.openai_responses_base_url",
            llm.openai_responses_base_url.is_some(),
        ),
        (
            "llm.openai_chat_completions_base_url",
            llm.openai_chat_completions_base_url.is_some(),
        ),
        ("llm.custom_headers", !llm.custom_headers.is_empty()),
        ("llm.request_tags", !llm.request_tags.is_empty()),
        ("llm.request_models", llm.request_models.is_some()),
    ]
    .into_iter()
    .filter_map(|(field, present)| present.then_some(field))
    .collect()
}

fn parse_user_config(content: &str) -> Result<ParsedUserConfig, String> {
    let config: ModelConfigFile = toml::from_str(content).map_err(|error: toml::de::Error| {
        let detail: String = error.message().chars().take(240).collect();
        format!("Invalid Phoenix config: {detail}")
    })?;
    if config.version != 1 {
        return Err(format!(
            "Unsupported Phoenix config version {}; expected 1",
            config.version
        ));
    }
    let access = match (config.access, config.routing) {
        (Some(plans), routing) => {
            if let Some(llm) = config.llm.as_ref() {
                return Err(format_llm_conflict(&present_llm_fields(llm)));
            }
            Some(RawAccessSection { plans, routing })
        }
        (None, Some(_)) => {
            return Err(
                "[routing] requires [access]; declare access plans or remove [routing]".to_owned(),
            )
        }
        (None, None) => None,
    };
    let llm = config.llm.map(validate_llm).transpose()?;
    let models = config
        .models
        .map(|definitions| {
            let mut ids = HashSet::new();
            definitions
                .into_iter()
                .enumerate()
                .map(|(index, definition)| {
                    let model = external_model_spec_from_config(index, definition)?;
                    if !ids.insert(model.id.clone()) {
                        return Err(format!("Duplicate external model id '{}'", model.id));
                    }
                    Ok(model)
                })
                .collect()
        })
        .transpose()?;
    Ok(ParsedUserConfig {
        models,
        llm,
        access,
        compaction: config.compaction,
    })
}

#[cfg(test)]
fn parse_models(content: &str) -> Result<Option<Vec<ModelSpec>>, String> {
    parse_user_config(content).map(|parsed| parsed.models)
}

#[cfg(test)]
pub(super) fn load_external_models(
    path: &Path,
    environment_models: Option<&str>,
) -> Result<Vec<ModelSpec>, String> {
    load_user_config(path, environment_models).map(|loaded| loaded.external_models)
}

pub(super) fn load_user_config(
    path: &Path,
    environment_models: Option<&str>,
) -> Result<LoadedUserConfig, String> {
    let ParsedUserConfig {
        models,
        llm,
        access,
        compaction,
    } = match std::fs::read_to_string(path) {
        Ok(content) => parse_user_config(&content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(ParsedUserConfig {
            models: None,
            llm: None,
            access: None,
            compaction: None,
        }),
        Err(error) => Err(format!("Cannot read Phoenix config: {}", error.kind())),
    }
    .map_err(|error| format!("{}: {error}", path.display()))?;
    let environment_models = environment_models.filter(|raw| !raw.trim().is_empty());
    let external_models = match (models, environment_models) {
        (Some(_), Some(_)) => {
            return Err(format!(
                "{} defines models but PHOENIX_LLM_MODELS is also set; remove PHOENIX_LLM_MODELS to use TOML models",
                path.display()
            ))
        }
        (Some(models), None) => {
            tracing::info!(count = models.len(), path = %path.display(), "loaded TOML external models");
            models
        }
        (None, Some(raw)) => match parse_external_models(raw) {
            Ok(models) => {
                tracing::info!(count = models.len(), "loaded PHOENIX_LLM_MODELS additions");
                models
            }
            Err(error) => {
                tracing::warn!(error = %error, "invalid PHOENIX_LLM_MODELS; ignoring externally configured LLM models");
                Vec::new()
            }
        },
        (None, None) => Vec::new(),
    };
    if let Some(llm_cfg) = llm.as_ref() {
        tracing::info!(
            path = %path.display(),
            has_api_key_helper = llm_cfg.api_key_helper.is_some(),
            has_anthropic_base_url = llm_cfg.anthropic_base_url.is_some(),
            has_openai_base_url = llm_cfg.openai_base_url.is_some(),
            has_openai_responses_base_url = llm_cfg.openai_responses_base_url.is_some(),
            has_openai_chat_completions_base_url = llm_cfg.openai_chat_completions_base_url.is_some(),
            custom_header_count = llm_cfg.custom_headers.len(),
            request_tag_count = llm_cfg.request_tags.len(),
            "loaded TOML [llm] configuration"
        );
    }
    let access = access
        .map(|section| {
            let catalog = merge_model_specs(all_models(), &external_models);
            validate_declared_access(section.plans, section.routing, &catalog)
                .map_err(|error| format!("{}: {error}", path.display()))
        })
        .transpose()?;
    if let Some(access) = access.as_ref() {
        tracing::info!(
            path = %path.display(),
            plans = access.plans().len(),
            "loaded TOML [access] plans"
        );
    }
    let compaction = compaction
        .map(|raw| {
            let catalog = merge_model_specs(all_models(), &external_models);
            CompactionThresholds::validate(raw, &catalog)
                .map_err(|error| format!("{}: {error}", path.display()))
        })
        .transpose()?
        .unwrap_or_default();
    Ok(LoadedUserConfig {
        external_models,
        llm,
        access,
        compaction,
    })
}

#[cfg(test)]
mod tests;
