//! Model registry for managing available LLM providers

use super::access::{AccessPlanName, DeclaredAccess};
use super::codex_credential::AccountBoundCodexCredential;
use super::models::RequestModelName;
use super::{
    all_models, codex_credential, discover_models, merge_model_specs, CodexCredential,
    DiscoveredModels, DiscoveryConfig, LlmService, LlmServiceImpl, LlmTransport, LoggingService,
    ModelBackend, ModelInfo, ModelSource,
};
use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

/// A credential source that produces a string on demand.
/// Implementations range from static strings to cached command execution.
#[async_trait::async_trait]
pub trait CredentialSource: Send + Sync + std::fmt::Debug {
    /// Fetch the current credential if available. Returns immediately (non-blocking).
    /// Returns `None` if the credential is not yet available (helper still running,
    /// no credential configured, etc.).
    async fn get(&self) -> Option<String>;
    /// Whether a recovery mechanism is actively running to obtain the credential.
    /// When `get()` returns `None` and this returns `true`, the caller should wait
    /// rather than treat it as a terminal failure.
    async fn is_recovering(&self) -> bool {
        false
    }
    /// Invalidate any cached value (e.g. after a 401).
    /// Returns `true` if there was a cached value to invalidate (i.e. a retry is worthwhile).
    async fn invalidate(&self) -> bool;
    /// Optional source-specific hint to surface on auth failures, used by
    /// `LlmAuth::resolve()` to enrich the generic "credential unavailable"
    /// message with actionable recovery guidance (e.g. "sign in with Codex from Phoenix").
    /// Returns `None` to fall back to the generic message. Default-impl `None`
    /// keeps existing implementations unchanged.
    async fn last_error_hint(&self) -> Option<String> {
        None
    }
}

/// A static credential string that never changes.
pub struct StaticCredential(String);

impl StaticCredential {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl std::fmt::Debug for StaticCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticCredential")
            .field("value", &"[redacted]")
            .finish()
    }
}

#[async_trait::async_trait]
impl CredentialSource for StaticCredential {
    async fn get(&self) -> Option<String> {
        Some(self.0.clone())
    }
    async fn invalidate(&self) -> bool {
        false // Static credentials can't be invalidated — retry won't help
    }
}

/// How an LLM credential should be sent in HTTP headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthStyle {
    /// `x-api-key: <credential>` (standard API keys)
    ApiKey,
    /// `Authorization: Bearer <credential>`.
    /// Used for service-to-service auth (e.g. Datadog AI Gateway with ddtool JWT).
    PlainBearer,
}

/// LLM authentication: a credential source paired with a header style.
pub struct LlmAuth {
    source: Arc<dyn CredentialSource>,
    style: AuthStyle,
}

impl LlmAuth {
    pub fn new(source: Arc<dyn CredentialSource>, style: AuthStyle) -> Self {
        Self { source, style }
    }

    /// Resolve the credential for use in request headers.
    ///
    /// # Errors
    /// Returns an auth [`super::LlmError`] when the credential source yields
    /// no credential (missing API key, unavailable helper, or an in-progress
    /// recovery the caller should wait on).
    pub async fn resolve(&self) -> Result<ResolvedAuth, super::LlmError> {
        if let Some(credential) = self.source.get().await {
            return Ok(ResolvedAuth {
                credential,
                style: self.style,
            });
        }
        let recovering = self.source.is_recovering().await;
        // Prefer the source's own hint (e.g. "sign in with Codex from Phoenix") over the
        // generic message; fall back to the recovery / generic text.
        let message = if let Some(hint) = self.source.last_error_hint().await {
            hint
        } else if recovering {
            "Waiting for authentication — complete the sign-in flow to continue".to_string()
        } else {
            "Credential unavailable — check API key or LLM_API_KEY_HELPER".to_string()
        };
        let mut err = super::LlmError::auth(message);
        err.recovery_in_progress = recovering;
        Err(err)
    }

    /// Invalidate any cached credential (e.g. after a 401).
    pub async fn invalidate(&self) -> bool {
        self.source.invalidate().await
    }

    #[cfg(test)]
    pub(crate) const fn style(&self) -> AuthStyle {
        self.style
    }
}

impl std::fmt::Debug for LlmAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmAuth")
            .field("style", &self.style)
            .field("source", &"[redacted]")
            .finish()
    }
}

impl Clone for LlmAuth {
    fn clone(&self) -> Self {
        Self {
            source: Arc::clone(&self.source),
            style: self.style,
        }
    }
}

/// Credential resolved for use in HTTP headers.
pub struct ResolvedAuth {
    pub credential: String,
    pub style: AuthStyle,
}

/// A `HashMap<String, V>` that rejects duplicate keys at deserialization time
/// instead of silently keeping only the last occurrence. `serde_json`'s
/// default `HashMap` support calls `insert` unconditionally per entry, so a
/// duplicate key (legal in JSON, ambiguous in practice) would otherwise erase
/// an earlier entry — including one that was invalid — before validation
/// ever saw it.
struct NoDupMap<V>(HashMap<String, V>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for NoDupMap<V> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct NoDupVisitor<V>(PhantomData<V>);

        impl<'de, V: Deserialize<'de>> Visitor<'de> for NoDupVisitor<V> {
            type Value = HashMap<String, V>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object with unique keys")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut out = HashMap::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((key, value)) = map.next_entry::<String, V>()? {
                    if out.insert(key.clone(), value).is_some() {
                        return Err(serde::de::Error::custom(format!("duplicate key '{key}'")));
                    }
                }
                Ok(out)
            }
        }

        deserializer
            .deserialize_map(NoDupVisitor(PhantomData))
            .map(NoDupMap)
    }
}

/// Exact route -> canonical model ID -> request spelling, validated at startup.
#[derive(Debug, Clone, Default)]
pub struct RequestModelOverrides(HashMap<ModelBackend, HashMap<String, RequestModelName>>);

impl RequestModelOverrides {
    /// Validation is purely a function of the configured catalog and
    /// declared backend — it does not know which route is actually in use.
    /// Codex auth being active never changes whether an entry is *valid*;
    /// it only changes whether [`Self::resolve`] applies it (native Codex
    /// built-ins always use their own default spelling, so a map entry for
    /// one is accepted but stays dormant).
    fn parse(raw: &str, specs: &[super::ModelSpec]) -> Result<Self, String> {
        let routes: NoDupMap<NoDupMap<String>> =
            serde_json::from_str(raw).map_err(|error| format!("invalid JSON map: {error}"))?;
        Self::from_entries(
            routes
                .0
                .into_iter()
                .map(|(route, names)| (route, names.0.into_iter().collect())),
            specs,
        )
    }

    fn from_entries<I>(routes: I, specs: &[super::ModelSpec]) -> Result<Self, String>
    where
        I: IntoIterator<Item = (String, Vec<(String, String)>)>,
    {
        let mut overrides = HashMap::new();
        for (route, names) in routes {
            let backend = match route.as_str() {
                "anthropic" => ModelBackend::Anthropic,
                "openai_responses" => ModelBackend::OpenAIResponses,
                "openai_chat_completions" => ModelBackend::OpenAIChatCompletions,
                _ => return Err(format!("unknown route '{route}'")),
            };
            let mut mapped = HashMap::new();
            for (id, name) in names {
                let spec = specs
                    .iter()
                    .find(|spec| spec.id == id)
                    .ok_or_else(|| format!("unknown model ID '{id}' on route '{route}'"))?;
                if spec.backend != backend {
                    return Err(format!(
                        "model '{id}' has a different backend from route '{route}'"
                    ));
                }
                if name.trim().is_empty() {
                    return Err(format!("blank request name for '{id}' on route '{route}'"));
                }
                mapped.insert(id, RequestModelName::from(name));
            }
            overrides.insert(backend, mapped);
        }
        Ok(Self(overrides))
    }

    fn resolve(&self, spec: &super::ModelSpec, use_codex_auth: bool) -> RequestModelName {
        if use_codex_auth
            && spec.backend == ModelBackend::OpenAIResponses
            && spec.source == ModelSource::BuiltIn
        {
            return spec.default_request_name.clone();
        }
        self.0
            .get(&spec.backend)
            .and_then(|names| names.get(&spec.id))
            .cloned()
            .unwrap_or_else(|| spec.default_request_name.clone())
    }

    fn len(&self) -> usize {
        self.0.values().map(HashMap::len).sum()
    }
}

/// Configuration for LLM providers
pub struct LlmConfig {
    pub anthropic_api_key: Option<String>,
    pub openai_api_key: Option<String>,
    /// Default model ID
    pub default_model: Option<String>,
    /// Interactive credential helper. Implements `CredentialSource` for LLM auth
    /// and streams interactive output (OIDC flows) to the UI panel.
    pub credential_helper: Option<Arc<crate::CredentialHelper>>,
    /// Direct URL override for the Anthropic endpoint.
    pub anthropic_base_url: Option<String>,
    /// Legacy direct URL override for an `OpenAI` endpoint. Prefer the
    /// API-format-specific fields below so Responses and Chat Completions do not
    /// share incompatible endpoint contracts.
    pub openai_base_url: Option<String>,
    /// Direct URL override for the `OpenAI` Responses endpoint.
    pub openai_responses_base_url: Option<String>,
    /// Direct URL override for the `OpenAI` Chat Completions endpoint.
    pub openai_chat_completions_base_url: Option<String>,
    /// Extra headers to inject on every LLM request (newline-separated "key: value").
    /// Parsed from `LLM_CUSTOM_HEADERS` env var. No provider header is inferred.
    pub custom_headers: Vec<(String, String)>,
    /// Free-form metadata pairs forwarded as a top-level `tags` object on
    /// every outbound LLM request routed through a base URL override. Parsed from
    /// `LLM_REQUEST_TAGS` env var as comma-separated `key=value` pairs.
    /// Phoenix doesn't interpret these — they're a pass-through channel for
    /// whatever proxy sits in front of the model.
    pub request_tags: std::collections::BTreeMap<String, String>,
    /// How credential helper output should be sent in HTTP headers.
    /// Parsed from `LLM_AUTH_HEADER` env var at startup.
    pub auth_style: AuthStyle,
    /// Additional model specs loaded from user TOML or `PHOENIX_LLM_MODELS` JSON.
    /// These are additive only; duplicate IDs are ignored when merged with
    /// built-ins.
    pub external_models: Vec<super::ModelSpec>,
    pub request_models: RequestModelOverrides,
    /// User has signed into the native `ChatGPT` bridge.
    /// When true, `OpenAI` models route through the bridge; when true but
    /// `codex_credential` is `None` (load failed), `OpenAI` models are
    /// unavailable rather than silently falling back to `OPENAI_API_KEY`.
    pub use_codex_auth: bool,
    /// When populated, `OpenAI` models are routed through the
    /// `ChatGPT` backend (`https://chatgpt.com/backend-api/codex`) using
    /// Phoenix's native OAuth credential.
    /// `Anthropic` and `Mock` providers are unaffected.
    pub codex_credential: Option<Arc<CodexCredential>>,
    /// Filesystem path of Phoenix's native Codex credential.
    /// `None` whenever `codex_credential` is `None`. Surfaced so the login
    /// preflight can answer "do you need to restart after signing in?": if
    /// the loaded path equals the path the in-app login writes to, the mtime
    /// watch picks up new tokens; otherwise a restart is required.
    pub codex_credential_path: Option<std::path::PathBuf>,
    /// Filesystem environment this config resolved its paths from. Retained so
    /// a runtime credential reload ([`ModelRegistry::reload_codex_credential`])
    /// re-resolves the active auth path against the same authority instead of
    /// re-reading `$HOME`.
    pub runtime_env: Arc<PhoenixRuntimeEnvironment>,
    /// Declared `[access]` / `[routing]`. `None` is legacy mode: the fields
    /// above are the only routing source.
    pub access: Option<super::DeclaredAccess>,
    /// Declared provider plans' startup-resolved credentials.
    pub plan_credentials: BTreeMap<AccessPlanName, PlanCredential>,
}

impl std::fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmConfig")
            .field(
                "anthropic_api_key",
                &self.anthropic_api_key.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "openai_api_key",
                &self.openai_api_key.as_ref().map(|_| "[redacted]"),
            )
            .field("default_model", &self.default_model)
            .field("credential_helper", &self.credential_helper.is_some())
            .field("anthropic_base_url", &self.anthropic_base_url)
            .field("openai_base_url", &self.openai_base_url)
            .field("openai_responses_base_url", &self.openai_responses_base_url)
            .field(
                "openai_chat_completions_base_url",
                &self.openai_chat_completions_base_url,
            )
            .field("custom_headers", &self.custom_headers)
            .field("request_tags", &self.request_tags)
            .field("auth_style", &self.auth_style)
            .field("external_models", &self.external_models.len())
            .field("request_models", &self.request_models.len())
            .field("use_codex_auth", &self.use_codex_auth)
            .field("codex_credential", &self.codex_credential.is_some())
            .field("codex_credential_path", &self.codex_credential_path)
            .field("runtime_env", &self.runtime_env)
            .field("access", &self.access)
            .field("plan_credentials", &self.plan_credentials)
            .finish()
    }
}

impl Clone for LlmConfig {
    fn clone(&self) -> Self {
        Self {
            anthropic_api_key: self.anthropic_api_key.clone(),
            openai_api_key: self.openai_api_key.clone(),
            default_model: self.default_model.clone(),
            credential_helper: self.credential_helper.as_ref().map(Arc::clone),
            anthropic_base_url: self.anthropic_base_url.clone(),
            openai_base_url: self.openai_base_url.clone(),
            openai_responses_base_url: self.openai_responses_base_url.clone(),
            openai_chat_completions_base_url: self.openai_chat_completions_base_url.clone(),
            custom_headers: self.custom_headers.clone(),
            request_tags: self.request_tags.clone(),
            auth_style: self.auth_style,
            external_models: self.external_models.clone(),
            request_models: self.request_models.clone(),
            use_codex_auth: self.use_codex_auth,
            codex_credential: self.codex_credential.as_ref().map(Arc::clone),
            codex_credential_path: self.codex_credential_path.clone(),
            runtime_env: self.runtime_env.clone(),
            access: self.access.clone(),
            plan_credentials: self.plan_credentials.clone(),
        }
    }
}

impl Default for LlmConfig {
    fn default() -> Self {
        Self {
            anthropic_api_key: None,
            openai_api_key: None,
            default_model: None,
            credential_helper: None,
            anthropic_base_url: None,
            openai_base_url: None,
            openai_responses_base_url: None,
            openai_chat_completions_base_url: None,
            custom_headers: Vec::new(),
            request_tags: std::collections::BTreeMap::new(),
            auth_style: AuthStyle::ApiKey,
            external_models: Vec::new(),
            request_models: RequestModelOverrides::default(),
            use_codex_auth: false,
            codex_credential: None,
            codex_credential_path: None,
            runtime_env: Arc::new(PhoenixRuntimeEnvironment::detect()),
            access: None,
            plan_credentials: BTreeMap::new(),
        }
    }
}

impl LlmConfig {
    /// # Panics
    ///
    /// Panics if the user model configuration is invalid or conflicts with
    /// `PHOENIX_LLM_MODELS`, or if `PHOENIX_LLM_REQUEST_MODELS` fails to parse or
    /// validate (unknown route/model, backend mismatch, blank name, or
    /// duplicate keys). The map is rejected atomically before any
    /// request can use it, so a malformed override must fail startup rather
    /// than silently fall back to defaults. Also panics when `[access]` is
    /// declared while a legacy routing environment variable is set.
    #[allow(clippy::too_many_lines)]
    pub fn from_env(runtime_env: Arc<PhoenixRuntimeEnvironment>) -> Self {
        let user_config_path = phoenix_agents::config_path_for(&runtime_env)
            .unwrap_or_else(|error| panic!("Cannot locate Phoenix config: {error}"));
        let user_config = super::model_config::load_user_config(
            &user_config_path,
            std::env::var("PHOENIX_LLM_MODELS").ok().as_deref(),
        )
        .unwrap_or_else(|error| panic!("Cannot load Phoenix config: {error}"));
        let external_models = user_config.external_models;
        let toml_llm = user_config.llm.unwrap_or_default();
        let access = user_config.access;
        if access.is_some() {
            let conflicts = crate::access::legacy_env_conflicts(|name| std::env::var(name).ok());
            assert!(
                conflicts.is_empty(),
                "{}: {}",
                user_config_path.display(),
                crate::access::format_legacy_env_conflicts(&conflicts)
            );
        }

        let helper_command = std::env::var("LLM_API_KEY_HELPER")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or(toml_llm.api_key_helper);
        let credential_helper = helper_command.map(|command| {
            let ttl_ms = std::env::var("LLM_API_KEY_HELPER_TTL_MS")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .or(toml_llm.api_key_helper_ttl_ms)
                .unwrap_or(2 * 60 * 60 * 1000); // default 2 hours
            crate::CredentialHelper::new(command, Duration::from_millis(ttl_ms))
        });

        let anthropic_base_url =
            endpoint_env_or_toml("ANTHROPIC_BASE_URL", toml_llm.anthropic_base_url);
        let openai_base_url = endpoint_env_or_toml("OPENAI_BASE_URL", toml_llm.openai_base_url);
        let openai_responses_base_url = endpoint_env_or_toml(
            "OPENAI_RESPONSES_BASE_URL",
            toml_llm.openai_responses_base_url,
        )
        .or_else(|| legacy_openai_base_url_for_responses(openai_base_url.as_deref()));
        let openai_chat_completions_base_url = endpoint_env_or_toml(
            "OPENAI_CHAT_COMPLETIONS_BASE_URL",
            toml_llm.openai_chat_completions_base_url,
        )
        .or_else(|| legacy_openai_base_url_for_chat(openai_base_url.as_deref()));

        // Parse newline-separated "key: value" pairs (supports real newlines and literal \n)
        let custom_headers = std::env::var("LLM_CUSTOM_HEADERS")
            .ok()
            .filter(|raw| !raw.trim().is_empty())
            .map(|raw| {
                raw.replace("\\n", "\n")
                    .lines()
                    .filter_map(|line| {
                        let line = line.trim();
                        let (k, v) = line.split_once(':')?;
                        Some((k.trim().to_string(), v.trim().to_string()))
                    })
                    .collect()
            })
            .unwrap_or_else(|| toml_llm.custom_headers.into_iter().collect());

        let request_tags = std::env::var("LLM_REQUEST_TAGS")
            .ok()
            .filter(|raw| !raw.trim().is_empty())
            .as_deref()
            .map(parse_request_tags)
            .unwrap_or(toml_llm.request_tags);

        // Resolve Phoenix's native ChatGPT credential at startup.
        let active_auth_path = codex_credential::resolve_active_auth_path(&runtime_env);
        let (codex_credential, codex_credential_path) = match active_auth_path.as_ref() {
            Some(path) => match CodexCredential::load(path.clone()) {
                Ok((cred, account_id)) => {
                    tracing::info!(
                        path = %path.display(),
                        account_id = account_id.as_deref().unwrap_or("<none>"),
                        "ChatGPT bridge active — routing OpenAI models via ChatGPT backend"
                    );
                    (Some(cred), Some(path.clone()))
                }
                Err(e) => {
                    tracing::warn!(error = %e, path = %path.display(),
                        "ChatGPT auth file present but failed to load; OpenAI models unavailable");
                    (None, None)
                }
            },
            None => (None, None),
        };
        let use_codex_auth = active_auth_path.is_some();
        let all_specs = merge_model_specs(all_models(), &external_models);
        // Validate [llm.request_models] eagerly on initialization even when overridden by env (REQ-LLM-003d).
        let toml_request_models = toml_llm
            .request_models
            .map(|routes| {
                RequestModelOverrides::from_entries(
                    routes
                        .into_iter()
                        .map(|(route, names)| (route, names.into_iter().collect())),
                    &all_specs,
                )
                .unwrap_or_else(|error| {
                    panic!(
                        "{}: llm.request_models: {error}",
                        user_config_path.display()
                    )
                })
            })
            .unwrap_or_default();
        let request_models = match std::env::var("PHOENIX_LLM_REQUEST_MODELS")
            .ok()
            .filter(|raw| !raw.trim().is_empty())
        {
            Some(raw) => RequestModelOverrides::parse(&raw, &all_specs)
                .unwrap_or_else(|error| panic!("PHOENIX_LLM_REQUEST_MODELS: {error}")),
            None => toml_request_models,
        };
        if request_models.len() > 0 {
            tracing::info!(
                count = request_models.len(),
                "validated request model overrides"
            );
        }

        let auth_style = match std::env::var("LLM_AUTH_HEADER")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            Some(v) if v.eq_ignore_ascii_case("bearer") => AuthStyle::PlainBearer,
            Some(_) => AuthStyle::ApiKey,
            None => toml_llm.auth_header.map_or(AuthStyle::ApiKey, Into::into),
        };

        Self {
            anthropic_api_key: std::env::var("ANTHROPIC_API_KEY").ok(),
            openai_api_key: std::env::var("OPENAI_API_KEY").ok(),
            default_model: std::env::var("DEFAULT_MODEL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .or(toml_llm.default_model)
                .or_else(|| {
                    access
                        .as_ref()
                        .and_then(|access| access.routing().default_model())
                        .map(str::to_owned)
                }),
            credential_helper,
            anthropic_base_url,
            openai_base_url,
            openai_responses_base_url,
            openai_chat_completions_base_url,
            custom_headers,
            request_tags,
            auth_style,
            external_models,
            request_models,
            use_codex_auth,
            codex_credential,
            codex_credential_path,
            runtime_env,
            plan_credentials: access.as_ref().map_or_else(BTreeMap::new, |access| {
                resolve_plan_credentials(access, |name| std::env::var(name).ok())
            }),
            access,
        }
    }
}

fn discovery_auth_headers(
    backend: ModelBackend,
    helper_token: Option<&str>,
    static_key: Option<&str>,
    auth_style: AuthStyle,
) -> Option<Vec<(String, String)>> {
    let helper_token = helper_token.filter(|value| !value.is_empty());
    let static_key = static_key.filter(|value| !value.is_empty());
    let (credential, _from_helper) = helper_token
        .map(|token| (token, true))
        .or_else(|| static_key.map(|key| (key, false)))?;
    let headers = match backend {
        ModelBackend::Anthropic => match auth_style {
            AuthStyle::ApiKey => vec![("x-api-key".to_string(), credential.to_string())],
            AuthStyle::PlainBearer => {
                vec![("Authorization".to_string(), format!("Bearer {credential}"))]
            }
        },
        ModelBackend::OpenAIResponses | ModelBackend::OpenAIChatCompletions => {
            vec![("Authorization".to_string(), format!("Bearer {credential}"))]
        }
        ModelBackend::Mock => return None,
    };
    Some(headers)
}

fn endpoint_env_or_toml(name: &str, toml_value: Option<String>) -> Option<String> {
    let url = std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or(toml_value);
    if let Some(value) = url.as_deref() {
        warn_if_endpoint_url_has_no_path(name, value);
    }
    url
}

/// Validate a shared Phoenix user `config.toml` file (agents, tiers, external
/// models, `[llm]`, `[llm.request_models]`, `[access]` and `[routing]` against
/// the effective model catalog, and in access mode every worker `connection`
/// against the declared plans) without starting the server. Environment-variable
/// presence is not checked.
///
/// # Errors
/// Returns a path-specific diagnostic when the file cannot be read, fails TOML
/// schema validation, or contains unknown/mismatched `[llm.request_models]`.
pub fn validate_user_config_file(
    path: &std::path::Path,
    environment_models: Option<&str>,
) -> Result<(), String> {
    let content = std::fs::read_to_string(path).map_err(|error| {
        format!(
            "{}: Cannot read Phoenix config: {}",
            path.display(),
            error.kind()
        )
    })?;
    let workers = phoenix_agents::parse_config(&content)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let user_config = super::model_config::load_user_config(path, environment_models)?;
    if let Some(access) = user_config.access.as_ref() {
        validate_worker_connections(&workers, access)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    if let Some(routes) = user_config.llm.and_then(|llm| llm.request_models) {
        let all_specs = merge_model_specs(all_models(), &user_config.external_models);
        RequestModelOverrides::from_entries(
            routes
                .into_iter()
                .map(|(route, names)| (route, names.into_iter().collect())),
            &all_specs,
        )
        .map_err(|error| format!("{}: llm.request_models: {error}", path.display()))?;
    }
    Ok(())
}

/// In declared access mode every `[agents.*]` / `[tiers.*]` candidate
/// `connection` must name a declared plan or `mock`.
fn validate_worker_connections(
    workers: &phoenix_agents::AgentConfig,
    access: &super::DeclaredAccess,
) -> Result<(), String> {
    let agents = workers.agents.iter().filter_map(|agent| {
        agent
            .execution
            .as_ref()
            .map(|candidates| (format!("agents.{}", agent.name), candidates))
    });
    let tiers = workers
        .tiers
        .iter()
        .map(|(name, candidates)| (format!("tiers.{name}"), candidates));
    for (field, candidates) in agents.chain(tiers) {
        for (index, candidate) in candidates.iter().enumerate() {
            if !access.accepts_connection(&candidate.connection) {
                let declared: Vec<&str> = access
                    .plans()
                    .keys()
                    .map(super::AccessPlanName::as_str)
                    .collect();
                return Err(format!(
                    "{field}.execution[{index}].connection: '{}' is not a declared access plan (declared: {}; or 'mock')",
                    candidate.connection.chars().take(80).flat_map(char::escape_default).collect::<String>(),
                    declared.join(", ")
                ));
            }
        }
    }
    Ok(())
}

fn legacy_openai_base_url_for_responses(url: Option<&str>) -> Option<String> {
    let url = url?;
    if url.contains("/chat/completions") {
        None
    } else {
        Some(url.to_string())
    }
}

fn legacy_openai_base_url_for_chat(url: Option<&str>) -> Option<String> {
    let url = url?;
    url.contains("/chat/completions").then(|| url.to_string())
}

fn openai_config_is_chat_only(config: &LlmConfig) -> bool {
    config.openai_responses_base_url.is_none()
        && (config.openai_chat_completions_base_url.is_some()
            || config
                .openai_base_url
                .as_deref()
                .is_some_and(|url| url.contains("/chat/completions")))
}

pub(crate) fn warn_if_endpoint_url_has_no_path(name: &str, url: &str) {
    let without_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let has_path = without_scheme
        .split_once('/')
        .is_some_and(|(_, path)| !path.trim_matches('/').is_empty());
    if !has_path {
        tracing::warn!(
            env_var = name,
            "LLM base URL override has no path; Phoenix uses endpoint URLs as-is and will not append a provider path"
        );
    }
}

/// Parse the `LLM_REQUEST_TAGS` env-var format: comma-separated `key=value`
/// pairs. Whitespace around keys/values is trimmed. Empty pairs and pairs
/// without `=` are skipped. Empty keys are skipped (a value with no key has
/// nothing useful to forward).
fn parse_request_tags(raw: &str) -> std::collections::BTreeMap<String, String> {
    raw.split(',')
        .filter_map(|pair| {
            let pair = pair.trim();
            if pair.is_empty() {
                return None;
            }
            let (k, v) = pair.split_once('=')?;
            let k = k.trim();
            if k.is_empty() {
                return None;
            }
            Some((k.to_string(), v.trim().to_string()))
        })
        .collect()
}

fn infer_provider_display_from_model_id(model_id: &str) -> String {
    if model_id.starts_with("claude-") {
        "Anthropic".to_string()
    } else if model_id.starts_with("gpt-") {
        "OpenAI".to_string()
    } else {
        "Unknown".to_string()
    }
}

/// Derive a provider-compatible models URL from an exact request endpoint.
fn derive_models_url(base_url: &str) -> Option<String> {
    let path = base_url
        .split('?')
        .next()
        .unwrap_or(base_url)
        .trim_end_matches('/');
    let scheme_end = path.find("://").map_or(0, |idx| idx + 3);
    let endpoint_start = if let Some(prefix) = path.strip_suffix("/chat/completions") {
        prefix.len() + 1
    } else {
        path.rfind('/')? + 1
    };
    if endpoint_start <= scheme_end {
        return None;
    }
    #[allow(clippy::string_slice)]
    Some(format!("{}models", &path[..endpoint_start]))
}

const fn codex_bridge_transport() -> LlmTransport {
    LlmTransport::Websocket
}

/// A model and its registered connection, with route-specific effort support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionRoute {
    pub model: String,
    pub connection: String,
    pub supported_efforts: super::EffortCapabilities,
}

/// Registry of available LLM models.
///
/// Most state is frozen at construction. The Codex/ChatGPT bridge bits are
/// interior-mutable (RwLock-protected) so [`Self::reload_codex_credential`]
/// can swap the `OpenAI` bridge services in atomically after an in-app login —
/// no Phoenix restart needed. Reads of the bridged services go through the
/// same `services` map readers already use; the lock gates a per-OpenAI-model
/// rebuild on the write side only.
/// One (model, access plan) execution route.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RouteId {
    pub model: String,
    pub plan: AccessPlanName,
}

impl RouteId {
    #[must_use]
    pub fn new(model: impl Into<String>, plan: AccessPlanName) -> Self {
        Self {
            model: model.into(),
            plan,
        }
    }
}

#[derive(Clone)]
struct Route {
    service: Arc<dyn LlmService>,
    output_cap: Option<NonZeroU32>,
}

type RouteMap = BTreeMap<RouteId, Route>;
type BuiltRoutes = Vec<(super::ModelSpec, Arc<dyn LlmService>)>;

/// Startup-resolved credential of a declared provider plan.
#[derive(Clone)]
pub enum PlanCredential {
    /// Environment key read once at startup; `None` when unset or blank.
    EnvKey(Option<String>),
    Helper(Arc<crate::CredentialHelper>),
}

impl std::fmt::Debug for PlanCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EnvKey(key) => write!(
                f,
                "EnvKey({})",
                if key.is_some() { "<set>" } else { "<unset>" }
            ),
            Self::Helper(_) => f.write_str("Helper(..)"),
        }
    }
}

/// How a plan authenticates, for status reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessPlanAuthKind {
    CodexOauth,
    Env,
    Helper,
    Mock,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AccessPlanStatus {
    pub name: AccessPlanName,
    pub auth_kind: AccessPlanAuthKind,
    pub unavailable_reason: Option<String>,
}

/// Resolve declared provider plan credentials: env keys read once (trimmed,
/// blank = unset); helpers deduplicated by `(command, ttl_ms)`.
#[must_use]
pub fn resolve_plan_credentials(
    access: &DeclaredAccess,
    env: impl Fn(&str) -> Option<String>,
) -> BTreeMap<AccessPlanName, PlanCredential> {
    let mut helpers: HashMap<(String, u64), Arc<crate::CredentialHelper>> = HashMap::new();
    let mut out = BTreeMap::new();
    for plan in access.plans().values() {
        let super::access::PlanRoute::Provider(route) = plan.route() else {
            continue;
        };
        let credential = match route.auth() {
            super::access::ProviderAuth::Env { var, .. } => PlanCredential::EnvKey(
                env(var)
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty()),
            ),
            super::access::ProviderAuth::Helper {
                command, ttl_ms, ..
            } => {
                let helper = helpers
                    .entry((command.clone(), ttl_ms.get()))
                    .or_insert_with(|| {
                        crate::CredentialHelper::new(
                            command.clone(),
                            Duration::from_millis(ttl_ms.get()),
                        )
                    });
                PlanCredential::Helper(Arc::clone(helper))
            }
        };
        out.insert(plan.name().clone(), credential);
    }
    out
}

/// Legacy-mode synthesized plan order.
const LEGACY_PLAN_ORDER: [&str; 5] = [
    "codex",
    "anthropic",
    "openai_responses",
    "openai_chat_completions",
    "mock",
];

pub struct ModelRegistry {
    routes: std::sync::RwLock<RouteMap>,
    specs: std::sync::RwLock<HashMap<String, super::ModelSpec>>,
    default_model: std::sync::RwLock<String>,
    /// Whether the Codex/ChatGPT credential was loaded into the registry at
    /// process startup. **Frozen** at construction time and **not updated**
    /// when [`Self::reload_codex_credential`] runs — this is "was the bridge
    /// active when the process booted?", deliberately distinct from the
    /// current state. Diagnostic only; the preflight handler computes
    /// `restart_required_after_login` from the *current* loaded path
    /// (via [`Self::current_codex_loaded_path`]) instead.
    #[allow(dead_code)]
    pub codex_bridge_loaded_at_startup: bool,
    /// Path the **currently-loaded** credential was constructed from. `None`
    /// when no credential is active. Updated by `reload_codex_credential`
    /// in lockstep with the `OpenAI` bridge services.
    current_codex_loaded_path: std::sync::RwLock<Option<std::path::PathBuf>>,
    current_codex_credential: std::sync::RwLock<Option<Arc<CodexCredential>>>,
    codex_reload: tokio::sync::Mutex<()>,
    unavailable_plans: std::sync::RwLock<BTreeMap<AccessPlanName, String>>,
    /// Config template kept for rebuilding bridge services on reload. The
    /// `codex_credential` / `codex_credential_path` fields are ignored on
    /// reload — we always re-resolve those from the filesystem.
    config: Arc<LlmConfig>,
}

#[must_use]
pub fn legacy_model_replacement(model_id: &str) -> Option<&'static str> {
    match model_id {
        "gpt-5.4-mini" => Some("gpt-5.6-luna"),
        "gpt-5.3-codex" | "gpt-5.4" | "gpt-5.5" => Some("gpt-5.6-sol"),
        _ => None,
    }
}

impl ModelRegistry {
    /// Create a registry for testing purposes that declares the `test-model`
    /// route's spec but wires no service.
    ///
    /// The spec supplies the explicit output-token maximum (REQ-LLM-004f) that
    /// runtime fixtures resolve through this registry. There is no
    /// Phoenix-internal fallback for a missing declared budget, so without the
    /// spec every manager-path fixture resolving `test-model` would error.
    ///
    /// No service is registered: the registry stays behaviourally empty (no
    /// live execution route), matching its historical shape, while still
    /// declaring the authoritative budget.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn new_empty() -> Self {
        let mut specs: HashMap<String, super::ModelSpec> = HashMap::new();
        specs.insert("test-model".to_string(), Self::test_model_spec());
        Self {
            routes: std::sync::RwLock::new(BTreeMap::new()),
            specs: std::sync::RwLock::new(specs),
            default_model: std::sync::RwLock::new("test-model".to_string()),
            codex_bridge_loaded_at_startup: false,
            current_codex_loaded_path: std::sync::RwLock::new(None),
            current_codex_credential: std::sync::RwLock::new(None),
            codex_reload: tokio::sync::Mutex::new(()),
            unavailable_plans: std::sync::RwLock::new(BTreeMap::new()),
            config: Arc::new(LlmConfig::default()),
        }
    }

    /// Spec for the `test-model` route used by `new_empty`. Declares a
    /// 131072-token output ceiling so budget resolution has an authoritative
    /// value; the context window is irrelevant without a wired service and
    /// resolves to the deployment default.
    #[cfg(any(test, feature = "test-support"))]
    fn test_model_spec() -> super::ModelSpec {
        super::ModelSpec {
            id: "test-model".into(),
            default_request_name: "test-model".into(),
            backend: ModelBackend::Mock,
            family: "Test".into(),
            description: "In-process mock model for tests".into(),
            context_window: 1_000_000,
            max_output_tokens: 131_072,
            recommended: false,
            supports_tool_search: false,
            source: ModelSource::BuiltIn,
            effort_capabilities: super::EffortCapabilities::Unknown,
            service_tier_capabilities: crate::models::ServiceTierCapabilities::Unsupported,
        }
    }

    #[must_use]
    pub fn new(config: &LlmConfig) -> Self {
        Self::new_with_codex_catalog(config, None)
    }

    fn new_with_codex_catalog(config: &LlmConfig, codex_catalog: Option<&HashSet<String>>) -> Self {
        if let Some(access) = config.access.as_ref() {
            return Self::new_declared(config, access);
        }
        let mut routes = RouteMap::new();
        let mut specs: HashMap<String, super::ModelSpec> = HashMap::new();

        for spec in Self::model_specs(config) {
            if let Some(service) =
                Self::try_create_model_with_codex_catalog(&spec, config, codex_catalog)
            {
                let (id, route) = Self::legacy_route(&spec, service);
                routes.insert(id, route);
                specs.insert(spec.id.clone(), spec);
            }
        }

        Self::from_parts(config, routes, specs)
    }

    fn new_declared(config: &LlmConfig, access: &DeclaredAccess) -> Self {
        let mut routes = RouteMap::new();
        let mut specs: HashMap<String, super::ModelSpec> = HashMap::new();
        let mut unavailable: BTreeMap<AccessPlanName, String> = BTreeMap::new();
        let catalog = Self::model_specs(config);
        for plan in access.plans().values() {
            let built = match plan.route() {
                super::access::PlanRoute::CodexOauth => {
                    Self::declared_codex_routes(config, plan, &catalog)
                }
                super::access::PlanRoute::Provider(route) => {
                    Self::declared_provider_routes(config, plan, route, &catalog)
                }
            };
            match built {
                Ok(built) => {
                    for (spec, service) in built {
                        let output_cap = plan.max_output_caps().get(&spec.id).copied();
                        routes.insert(
                            RouteId::new(spec.id.clone(), plan.name().clone()),
                            Route {
                                service,
                                output_cap,
                            },
                        );
                        specs.insert(spec.id.clone(), spec);
                    }
                }
                Err(reason) => {
                    tracing::warn!(plan = %plan.name(), %reason, "access plan unavailable");
                    unavailable.insert(plan.name().clone(), reason);
                }
            }
        }
        if let Some(spec) = catalog
            .iter()
            .find(|spec| spec.backend == ModelBackend::Mock)
        {
            if let Some(service) = Self::try_create_model_with_codex_catalog(spec, config, None) {
                routes.insert(
                    RouteId::new(spec.id.clone(), AccessPlanName::mock()),
                    Route {
                        service,
                        output_cap: None,
                    },
                );
                specs.insert(spec.id.clone(), spec.clone());
            }
        }
        let registry = Self::from_parts(config, routes, specs);
        *registry
            .unavailable_plans
            .write()
            .expect("unavailable lock poisoned") = unavailable;
        registry
    }

    fn declared_codex_routes(
        config: &LlmConfig,
        plan: &super::access::DeclaredPlan,
        catalog: &[super::ModelSpec],
    ) -> Result<BuiltRoutes, String> {
        let cred = config
            .codex_credential
            .as_ref()
            .ok_or_else(|| "no Codex/ChatGPT credential is loaded".to_owned())?;
        let bound = cred
            .account_id()
            .and_then(|account_id| AccountBoundCodexCredential::new(Arc::clone(cred), account_id))
            .ok_or_else(|| "Codex account ID is unavailable".to_owned())?;
        let bound = Arc::new(bound);
        Ok(catalog
            .iter()
            .filter(|spec| plan.statically_serves(spec))
            .map(|spec| {
                (
                    spec.clone(),
                    Self::codex_service(
                        spec,
                        &bound,
                        plan_headers(plan),
                        Some(plan.name().clone()),
                    ),
                )
            })
            .collect())
    }

    fn declared_provider_routes(
        config: &LlmConfig,
        plan: &super::access::DeclaredPlan,
        route: &super::access::ProviderRoute,
        catalog: &[super::ModelSpec],
    ) -> Result<BuiltRoutes, String> {
        let style = AuthStyle::from(route.auth().header());
        let source: Arc<dyn CredentialSource> =
            match (route.auth(), config.plan_credentials.get(plan.name())) {
                (
                    super::access::ProviderAuth::Env { .. },
                    Some(PlanCredential::EnvKey(Some(key))),
                ) => Arc::new(StaticCredential::new(key.clone())),
                (super::access::ProviderAuth::Env { var, .. }, _) => {
                    return Err(format!("environment variable {var} is not set"));
                }
                (
                    super::access::ProviderAuth::Helper { .. },
                    Some(PlanCredential::Helper(helper)),
                ) => Arc::clone(helper) as Arc<dyn CredentialSource>,
                (super::access::ProviderAuth::Helper { .. }, _) => {
                    return Err("credential helper was not initialised".to_owned());
                }
            };
        let mut out = Vec::new();
        for spec in catalog.iter().filter(|spec| plan.statically_serves(spec)) {
            let Some(protocol) = super::access::Protocol::from_backend(spec.backend) else {
                continue;
            };
            let Some(endpoint) = route.endpoints().get(protocol) else {
                continue;
            };
            let official = match spec.backend {
                ModelBackend::Anthropic => {
                    super::anthropic::is_official_anthropic_route(Some(endpoint))
                }
                ModelBackend::OpenAIResponses => {
                    super::openai::is_official_responses_route(Some(endpoint))
                }
                ModelBackend::OpenAIChatCompletions => {
                    super::openai::is_official_chat_completions_route(Some(endpoint))
                }
                ModelBackend::Mock => false,
            };
            if spec.backend == ModelBackend::OpenAIChatCompletions
                && spec.source == ModelSource::BuiltIn
                && official
            {
                tracing::debug!(model = %spec.id, plan = %plan.name(), "skipping built-in gateway model on the official Chat Completions endpoint");
                continue;
            }
            let base = (!official).then(|| endpoint.to_owned());
            let (anthropic, responses, chat) = match spec.backend {
                ModelBackend::Anthropic => (base, None, None),
                ModelBackend::OpenAIResponses => (None, base, None),
                ModelBackend::OpenAIChatCompletions | ModelBackend::Mock => (None, None, base),
            };
            let service = LlmServiceImpl::new(
                spec.clone(),
                LlmAuth::new(Arc::clone(&source), style),
                anthropic,
                responses,
                chat,
                plan_headers(plan),
                route.request_tags().clone(),
            )
            .with_request_name(plan.request_name(spec))
            .with_declared_access_plan(plan.name().clone());
            let service: Arc<dyn LlmService> = Arc::new(LoggingService::new(
                Arc::new(service),
                spec.backend.header_value(),
                crate::LlmTransport::HttpSse,
            ));
            out.push((spec.clone(), service));
        }
        Ok(out)
    }

    /// Status of every plan, in default routing order.
    ///
    /// # Panics
    /// Panics if a registry lock is poisoned.
    #[must_use]
    pub fn plan_statuses(&self) -> Vec<AccessPlanStatus> {
        let routes = self.routes.read().expect("routes lock poisoned");
        let unavailable = self
            .unavailable_plans
            .read()
            .expect("unavailable lock poisoned");
        let mut out = Vec::new();
        match self.config.access.as_ref() {
            Some(access) => {
                for name in access.routing().default_order() {
                    let Some(plan) = access.plan(name.as_str()) else {
                        continue;
                    };
                    let auth_kind = match plan.route() {
                        super::access::PlanRoute::CodexOauth => AccessPlanAuthKind::CodexOauth,
                        super::access::PlanRoute::Provider(route) => match route.auth() {
                            super::access::ProviderAuth::Env { .. } => AccessPlanAuthKind::Env,
                            super::access::ProviderAuth::Helper { .. } => {
                                AccessPlanAuthKind::Helper
                            }
                        },
                    };
                    let reason = unavailable.get(name).cloned().or_else(|| {
                        (!routes.keys().any(|id| &id.plan == name))
                            .then(|| "no catalog model is served by this plan".to_owned())
                    });
                    out.push(AccessPlanStatus {
                        name: name.clone(),
                        auth_kind,
                        unavailable_reason: reason,
                    });
                }
            }
            None => {
                for name in LEGACY_PLAN_ORDER {
                    let name = AccessPlanName::parse(name).expect("legacy plan name");
                    if name.is_mock() || !routes.keys().any(|id| id.plan == name) {
                        continue;
                    }
                    let auth_kind = match name.as_str() {
                        "codex" => AccessPlanAuthKind::CodexOauth,
                        _ if self.config.credential_helper.is_some() => AccessPlanAuthKind::Helper,
                        _ => AccessPlanAuthKind::Env,
                    };
                    out.push(AccessPlanStatus {
                        name,
                        auth_kind,
                        unavailable_reason: None,
                    });
                }
            }
        }
        if routes.keys().any(|id| id.plan.is_mock()) {
            out.push(AccessPlanStatus {
                name: AccessPlanName::mock(),
                auth_kind: AccessPlanAuthKind::Mock,
                unavailable_reason: None,
            });
        }
        out
    }

    /// Credential helper used by `plan`, if any.
    #[must_use]
    pub fn credential_helper_for_plan(&self, plan: &str) -> Option<Arc<crate::CredentialHelper>> {
        self.credential_helpers()
            .into_iter()
            .find(|(name, _)| name.as_str() == plan)
            .map(|(_, helper)| helper)
    }

    /// Every (plan, helper) pair. A shared helper appears once per plan.
    #[must_use]
    pub fn credential_helpers(&self) -> Vec<(AccessPlanName, Arc<crate::CredentialHelper>)> {
        if self.config.access.is_some() {
            return self
                .config
                .plan_credentials
                .iter()
                .filter_map(|(name, credential)| match credential {
                    PlanCredential::Helper(helper) => Some((name.clone(), Arc::clone(helper))),
                    PlanCredential::EnvKey(_) => None,
                })
                .collect();
        }
        let Some(helper) = self.config.credential_helper.as_ref() else {
            return Vec::new();
        };
        self.plan_statuses()
            .into_iter()
            .filter(|status| status.auth_kind == AccessPlanAuthKind::Helper)
            .map(|status| (status.name, Arc::clone(helper)))
            .collect()
    }

    /// Each distinct helper once, with the plans that use it.
    #[must_use]
    pub fn unique_credential_helpers(
        &self,
    ) -> Vec<(Arc<crate::CredentialHelper>, Vec<AccessPlanName>)> {
        let mut out: Vec<(Arc<crate::CredentialHelper>, Vec<AccessPlanName>)> = Vec::new();
        for (name, helper) in self.credential_helpers() {
            if let Some((_, names)) = out.iter_mut().find(|(seen, _)| Arc::ptr_eq(seen, &helper)) {
                names.push(name);
            } else {
                out.push((helper, vec![name]));
            }
        }
        out
    }

    fn legacy_route(spec: &super::ModelSpec, service: Arc<dyn LlmService>) -> (RouteId, Route) {
        let plan = AccessPlanName::parse(&Self::execution_connection(spec, service.as_ref()))
            .expect("legacy connection names are valid plan names");
        (
            RouteId::new(spec.id.clone(), plan),
            Route {
                service,
                output_cap: None,
            },
        )
    }

    fn from_parts(
        config: &LlmConfig,
        routes: RouteMap,
        specs: HashMap<String, super::ModelSpec>,
    ) -> Self {
        let default_model = Self::pick_default_model(&routes, config);
        Self {
            routes: std::sync::RwLock::new(routes),
            specs: std::sync::RwLock::new(specs),
            default_model: std::sync::RwLock::new(default_model),
            codex_bridge_loaded_at_startup: config.codex_credential.is_some(),
            current_codex_loaded_path: std::sync::RwLock::new(config.codex_credential_path.clone()),
            current_codex_credential: std::sync::RwLock::new(config.codex_credential.clone()),
            codex_reload: tokio::sync::Mutex::new(()),
            unavailable_plans: std::sync::RwLock::new(BTreeMap::new()),
            config: Arc::new(config.clone()),
        }
    }

    /// Pick the default model from available services.
    fn pick_default_model(routes: &RouteMap, config: &LlmConfig) -> String {
        const PREFERRED: &[&str] = &[
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "claude-sonnet-4-5",
            "gpt-6-astra",
            "gpt-6-sol",
            "gpt-6-luna",
            "gpt-5.6-sol",
            "gpt-5.6-luna",
            "gpt-5.6-terra",
            "mock",
        ];
        let has = |id: &str| routes.keys().any(|route| route.model == id);
        // Honor `DEFAULT_MODEL` only if it actually got registered. A
        // configured default that points at e.g. an OpenAI model when codex
        // auth failed would otherwise pin the registry's default to an
        // unavailable id, breaking every code path that calls `default()`.
        if let Some(ref configured) = config.default_model {
            if has(configured) {
                return configured.clone();
            }
            tracing::warn!(
                requested = %configured,
                "DEFAULT_MODEL is configured but not available; falling back to a registered model"
            );
        }
        PREFERRED
            .iter()
            .find(|id| has(id))
            .map(|id| (*id).to_string())
            .or_else(|| routes.keys().next().map(|route| route.model.clone()))
            .unwrap_or_else(|| "claude-sonnet-5".to_string())
    }

    /// Create registry with model discovery using credential-helper auth and base URL overrides.
    ///
    /// Discovery validates which configured models are available at direct model-listing
    /// endpoints derived from `ANTHROPIC_BASE_URL` / `OPENAI_BASE_URL`. Falls back
    /// to the configured model list if discovery is unavailable or unhelpful.
    pub async fn new_with_discovery(config: &LlmConfig) -> Self {
        if config.access.is_some() {
            return Self::new_with_codex_catalog(config, None);
        }
        let Some(discovery) = Self::build_discovery_config(config).await else {
            let codex_catalog = Self::discover_codex_catalog(config).await;
            return Self::new_with_codex_catalog(config, codex_catalog.as_ref());
        };

        tracing::info!("Discovering models from configured base URL endpoints");
        let discovered = discover_models(&discovery).await;

        if !discovered.any_listed() {
            tracing::warn!(
                "Model discovery returned no models, falling back to configured model list"
            );
            let codex_catalog = Self::discover_codex_catalog(config).await;
            return Self::new_with_codex_catalog(config, codex_catalog.as_ref());
        }

        tracing::info!("Discovered {} models", discovered.len());

        let codex_catalog = Self::discover_codex_catalog(config).await;
        let configured_specs = Self::model_specs(config);
        let fallback_backends =
            Self::discovery_fallback_backends(&configured_specs, &discovered, config);

        let mut routes = RouteMap::new();
        let mut specs: HashMap<String, super::ModelSpec> = HashMap::new();

        for spec in configured_specs {
            let uses_codex_bridge = config.use_codex_auth
                && spec.backend == ModelBackend::OpenAIResponses
                && spec.source == ModelSource::BuiltIn;
            let listed_backend_match = discovered.was_listed(spec.backend)
                && Self::spec_matches_discovered_model(&spec, &discovered, config);
            let should_filter = !uses_codex_bridge
                && discovered.was_listed(spec.backend)
                && !fallback_backends.contains(&spec.backend);
            if should_filter && !listed_backend_match {
                continue;
            }
            if let Some(service) =
                Self::try_create_model_with_codex_catalog(&spec, config, codex_catalog.as_ref())
            {
                let (id, route) = Self::legacy_route(&spec, service);
                routes.insert(id, route);
                specs.insert(spec.id.clone(), spec);
            }
        }

        if routes.is_empty() {
            tracing::warn!(
                discovered = discovered.len(),
                "No configured known models found in discovery; falling back to configured model list"
            );
            return Self::new_with_codex_catalog(config, codex_catalog.as_ref());
        }

        tracing::info!("Registered {} discovered configured models", specs.len());

        Self::from_parts(config, routes, specs)
    }

    /// Return built-in model specs plus valid external additions from config.
    fn model_specs(config: &LlmConfig) -> Vec<super::ModelSpec> {
        merge_model_specs(all_models(), &config.external_models)
    }

    fn discovery_fallback_backends(
        specs: &[super::ModelSpec],
        discovered: &DiscoveredModels,
        config: &LlmConfig,
    ) -> HashSet<ModelBackend> {
        [
            ModelBackend::Anthropic,
            ModelBackend::OpenAIResponses,
            ModelBackend::OpenAIChatCompletions,
        ]
        .into_iter()
        .filter(|backend| {
            discovered.was_listed(*backend)
                && !specs.iter().any(|spec| {
                    spec.backend == *backend
                        && Self::spec_matches_discovered_model(spec, discovered, config)
                })
        })
        .collect()
    }

    fn spec_matches_discovered_model(
        spec: &super::ModelSpec,
        discovered: &DiscoveredModels,
        config: &LlmConfig,
    ) -> bool {
        let name = config.request_models.resolve(spec, config.use_codex_auth);
        crate::access::listing_id_matches(
            discovered.ids_for_backend(spec.backend),
            spec,
            &name,
            spec.backend,
        )
    }

    /// Build a `DiscoveryConfig` from credential-helper auth and base URL overrides.
    ///
    /// Returns `None` when no model-listing URL can be derived or no helper
    /// credential is already cached. It never starts or waits for the helper;
    /// interactive auth must happen after the server is serving the auth UI.
    async fn build_discovery_config(config: &LlmConfig) -> Option<DiscoveryConfig> {
        let anthropic_models_url = config
            .anthropic_base_url
            .as_deref()
            .and_then(derive_models_url);
        let openai_responses_models_url = config
            .openai_responses_base_url
            .as_deref()
            .and_then(derive_models_url);
        let openai_chat_completions_models_url = config
            .openai_chat_completions_base_url
            .as_deref()
            .and_then(derive_models_url);
        if anthropic_models_url.is_none()
            && openai_responses_models_url.is_none()
            && openai_chat_completions_models_url.is_none()
        {
            return None;
        }

        let helper_token = match config.credential_helper.as_ref() {
            Some(helper) => helper.cached_credential().await,
            None => None,
        };
        let auth_style = config.auth_style;
        let anthropic_auth_headers = if anthropic_models_url.is_some() {
            discovery_auth_headers(
                ModelBackend::Anthropic,
                helper_token.as_deref(),
                config.anthropic_api_key.as_deref(),
                auth_style,
            )
        } else {
            None
        };
        let openai_responses_auth_headers = if openai_responses_models_url.is_some() {
            discovery_auth_headers(
                ModelBackend::OpenAIResponses,
                helper_token.as_deref(),
                config.openai_api_key.as_deref(),
                auth_style,
            )
        } else {
            None
        };
        let openai_chat_completions_auth_headers = if openai_chat_completions_models_url.is_some() {
            discovery_auth_headers(
                ModelBackend::OpenAIChatCompletions,
                helper_token.as_deref(),
                config.openai_api_key.as_deref(),
                auth_style,
            )
        } else {
            None
        };
        if anthropic_auth_headers.is_none()
            && openai_responses_auth_headers.is_none()
            && openai_chat_completions_auth_headers.is_none()
        {
            return None;
        }

        Some(DiscoveryConfig {
            anthropic_models_url: anthropic_auth_headers.as_ref().and(anthropic_models_url),
            openai_responses_models_url: openai_responses_auth_headers
                .as_ref()
                .and(openai_responses_models_url),
            openai_chat_completions_models_url: openai_chat_completions_auth_headers
                .as_ref()
                .and(openai_chat_completions_models_url),
            anthropic_auth_headers: anthropic_auth_headers.unwrap_or_default(),
            openai_responses_auth_headers: openai_responses_auth_headers.unwrap_or_default(),
            openai_chat_completions_auth_headers: openai_chat_completions_auth_headers
                .unwrap_or_default(),
            custom_headers: config.custom_headers.clone(),
        })
    }

    async fn fetch_codex_catalog(
        credential: &Arc<CodexCredential>,
    ) -> Option<(Option<HashSet<String>>, (String, Option<String>))> {
        let mut identity = credential.get_with_account_id().await?;
        if identity.1.is_none() {
            tracing::warn!("Codex account ID is unavailable; withholding account-scoped models");
            return Some((None, identity));
        }
        match crate::discover_codex_models(&identity.0, identity.1.as_deref()).await {
            Ok(models) => Some((Some(models), identity)),
            Err(error) if error.status() == Some(reqwest::StatusCode::UNAUTHORIZED) => {
                if !credential.invalidate().await {
                    tracing::warn!(%error, "Codex model discovery rejected uncached credential");
                    return Some((None, identity));
                }
                identity = credential.get_with_account_id().await?;
                if identity.1.is_none() {
                    tracing::warn!("Refreshed Codex credential has no account ID; withholding account-scoped models");
                    return Some((None, identity));
                }
                match crate::discover_codex_models(&identity.0, identity.1.as_deref()).await {
                    Ok(models) => Some((Some(models), identity)),
                    Err(error) => {
                        tracing::warn!(%error, "Codex model discovery failed after credential refresh");
                        Some((None, identity))
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Codex model discovery failed");
                Some((None, identity))
            }
        }
    }

    async fn discover_codex_catalog(config: &LlmConfig) -> Option<HashSet<String>> {
        let credential = config.codex_credential.as_ref()?;
        if !config.use_codex_auth {
            return None;
        }
        Self::fetch_codex_catalog(credential)
            .await
            .and_then(|(models, _)| models)
    }

    fn is_codex_bridge_model(spec: &super::ModelSpec) -> bool {
        spec.backend == ModelBackend::OpenAIResponses && spec.source == ModelSource::BuiltIn
    }

    fn observe_codex_catalog(spec: &super::ModelSpec, catalog: Option<&HashSet<String>>) {
        if catalog.is_some_and(|models| !models.contains(spec.default_request_name.as_str())) {
            tracing::debug!(
                model = %spec.id,
                "supported Codex model absent from advisory provider catalog"
            );
        }
    }

    /// Try to create a model service, validating prerequisites.
    fn try_create_model_with_codex_catalog(
        spec: &super::ModelSpec,
        config: &LlmConfig,
        codex_catalog: Option<&HashSet<String>>,
    ) -> Option<Arc<dyn LlmService>> {
        // Mock provider: opt-in only via PHOENIX_ENABLE_MOCK_MODEL=1
        if spec.backend == ModelBackend::Mock {
            let enabled = std::env::var("PHOENIX_ENABLE_MOCK_MODEL").is_ok_and(|v| v == "1");
            if !enabled {
                return None;
            }
            let service: Arc<dyn LlmService> = Arc::new(super::mock::MockLlmService);
            return Some(Arc::new(LoggingService::new(
                service,
                "mock",
                crate::LlmTransport::InProcess,
            )));
        }

        // ChatGPT bridge: when the user has signalled intent to use the
        // bridge — either by logging in via Phoenix's `/codex/login` flow
        // (which writes ~/.phoenix-ide/codex-auth.json) or by setting
        // models route through the ChatGPT backend. If intent was signalled
        // but the credential failed to load, OpenAI models are unavailable
        // rather than silently falling through to OPENAI_API_KEY (which
        // would bill the wrong account).
        if config.use_codex_auth
            && spec.backend == ModelBackend::OpenAIResponses
            && spec.source == ModelSource::BuiltIn
        {
            Self::observe_codex_catalog(spec, codex_catalog);
            let cred = config.codex_credential.as_ref()?;
            let bound_cred = cred.account_id().and_then(|account_id| {
                AccountBoundCodexCredential::new(Arc::clone(cred), account_id)
            });
            let Some(bound_cred) = bound_cred else {
                tracing::warn!(
                    "Codex account ID is unavailable; withholding account-scoped models"
                );
                return None;
            };
            return Some(Self::codex_service(
                spec,
                &Arc::new(bound_cred),
                config.custom_headers.clone(),
                None,
            ));
        }

        Self::try_create_model_with_standard_auth(spec, config)
    }

    fn codex_service(
        spec: &super::ModelSpec,
        bound_cred: &Arc<AccountBoundCodexCredential>,
        headers: Vec<(String, String)>,
        declared_plan: Option<AccessPlanName>,
    ) -> Arc<dyn LlmService> {
        let auth = LlmAuth::new(
            Arc::clone(bound_cred) as Arc<dyn CredentialSource>,
            AuthStyle::PlainBearer,
        );
        let mut service = LlmServiceImpl::new_with_codex_backend(
            spec.clone(),
            auth,
            headers,
            Arc::clone(bound_cred),
        );
        if let Some(plan) = declared_plan {
            service = service.with_declared_access_plan(plan);
        }
        Arc::new(LoggingService::new(
            Arc::new(service),
            "openai",
            codex_bridge_transport(),
        ))
    }

    fn try_create_model_with_standard_auth(
        spec: &super::ModelSpec,
        config: &LlmConfig,
    ) -> Option<Arc<dyn LlmService>> {
        if spec.backend == ModelBackend::OpenAIChatCompletions
            && spec.source == ModelSource::BuiltIn
            && config
                .openai_chat_completions_base_url
                .as_deref()
                .is_none_or(|url| url == "https://api.openai.com/v1/chat/completions")
        {
            tracing::debug!(model = %spec.id, "skipping built-in gateway model without a Chat Completions endpoint");
            return None;
        }

        if spec.backend == ModelBackend::OpenAIResponses && openai_config_is_chat_only(config) {
            tracing::debug!(
                model = %spec.id,
                "skipping OpenAI Responses model because only a Chat Completions endpoint is configured"
            );
            return None;
        }

        let auth = if let Some(ref helper) = config.credential_helper {
            // credential_helper takes highest priority — dynamic credential for all providers
            LlmAuth::new(
                Arc::clone(helper) as Arc<dyn CredentialSource>,
                config.auth_style,
            )
        } else {
            // Direct mode: require real credentials per backend
            match spec.backend {
                ModelBackend::Anthropic => {
                    let key = config
                        .anthropic_api_key
                        .as_deref()
                        .filter(|k| !k.is_empty())?;
                    let style = if config.anthropic_base_url.is_some() {
                        config.auth_style
                    } else {
                        AuthStyle::ApiKey
                    };
                    LlmAuth::new(Arc::new(StaticCredential::new(key)), style)
                }
                ModelBackend::OpenAIResponses => {
                    let key = config.openai_api_key.as_deref().filter(|k| !k.is_empty())?;
                    let style = if config.openai_responses_base_url.is_some() {
                        config.auth_style
                    } else {
                        AuthStyle::ApiKey
                    };
                    LlmAuth::new(Arc::new(StaticCredential::new(key)), style)
                }
                ModelBackend::OpenAIChatCompletions => {
                    let key = config.openai_api_key.as_deref().filter(|k| !k.is_empty())?;
                    let style = if config.openai_chat_completions_base_url.is_some() {
                        config.auth_style
                    } else {
                        AuthStyle::ApiKey
                    };
                    LlmAuth::new(Arc::new(StaticCredential::new(key)), style)
                }
                ModelBackend::Mock => unreachable!("handled above"),
            }
        };

        let service = Arc::new(
            LlmServiceImpl::new(
                spec.clone(),
                auth,
                config.anthropic_base_url.clone(),
                config.openai_responses_base_url.clone(),
                config.openai_chat_completions_base_url.clone(),
                config.custom_headers.clone(),
                config.request_tags.clone(),
            )
            .with_request_name(config.request_models.resolve(spec, config.use_codex_auth)),
        );
        let provider = spec.backend.header_value();
        let transport = match spec.backend {
            ModelBackend::Anthropic
            | ModelBackend::OpenAIResponses
            | ModelBackend::OpenAIChatCompletions => crate::LlmTransport::HttpSse,
            ModelBackend::Mock => crate::LlmTransport::InProcess,
        };
        Some(Arc::new(LoggingService::new(service, provider, transport)))
    }

    /// Routing order of plans for `spec` in this registry's mode.
    fn plan_order_for(
        access: Option<&DeclaredAccess>,
        spec: &super::ModelSpec,
    ) -> Vec<AccessPlanName> {
        match access {
            None => LEGACY_PLAN_ORDER
                .iter()
                .map(|name| AccessPlanName::parse(name).expect("legacy plan name"))
                .collect(),
            Some(access) => {
                let mut order = access.routing().order_for(&spec.id, &spec.family);
                if !order.iter().any(AccessPlanName::is_mock) {
                    order.push(AccessPlanName::mock());
                }
                order
            }
        }
    }

    fn default_route_in<'a>(
        access: Option<&DeclaredAccess>,
        routes: &'a RouteMap,
        specs: &HashMap<String, super::ModelSpec>,
        model: &str,
    ) -> Option<(&'a RouteId, &'a Route)> {
        let spec = specs.get(model)?;
        Self::plan_order_for(access, spec)
            .into_iter()
            .find_map(|plan| routes.get_key_value(&RouteId::new(model, plan)))
    }

    fn route_entry(&self, id: &RouteId) -> Option<(super::ModelSpec, Route)> {
        let routes = self.routes.read().ok()?;
        let specs = self.specs.read().ok()?;
        let spec = specs.get(&id.model)?.clone();
        Some((spec, routes.get(id)?.clone()))
    }

    /// Default route for `model`: the first plan in its routing order that
    /// has a route.
    #[must_use]
    pub fn default_route_for(&self, model: &str) -> Option<RouteId> {
        let routes = self.routes.read().ok()?;
        let specs = self.specs.read().ok()?;
        Self::default_route_in(self.config.access.as_ref(), &routes, &specs, model)
            .map(|(id, _)| id.clone())
    }

    #[must_use]
    pub fn default_plan_for(&self, model: &str) -> Option<AccessPlanName> {
        self.default_route_for(model).map(|id| id.plan)
    }

    /// Plans with a route for `model`, in routing order.
    #[must_use]
    pub fn plans_for_model(&self, model: &str) -> Vec<AccessPlanName> {
        let (Ok(routes), Ok(specs)) = (self.routes.read(), self.specs.read()) else {
            return Vec::new();
        };
        let Some(spec) = specs.get(model) else {
            return Vec::new();
        };
        Self::plan_order_for(self.config.access.as_ref(), spec)
            .into_iter()
            .filter(|plan| routes.contains_key(&RouteId::new(model, plan.clone())))
            .collect()
    }

    /// Get a model's default-route service.
    pub fn get(&self, model_id: &str) -> Option<Arc<dyn LlmService>> {
        let id = self.default_route_for(model_id)?;
        self.route_entry(&id).map(|(_, route)| route.service)
    }

    /// Get the default model
    pub fn default(&self) -> Option<Arc<dyn LlmService>> {
        self.get(&self.default_model_id())
    }

    /// Get the default model ID
    pub fn default_model_id(&self) -> String {
        self.default_model
            .read()
            .map_or_else(|_| "gpt-5.6-sol".to_string(), |model| model.clone())
    }

    #[must_use]
    pub fn context_window_for_route(&self, id: &RouteId) -> Option<usize> {
        let (spec, route) = self.route_entry(id)?;
        Some(spec.context_window_for(route.service.as_ref()))
    }

    /// Get the context window size for a model's default route (REQ-BED-022)
    pub fn context_window(&self, model_id: &str) -> usize {
        self.default_route_for(model_id)
            .and_then(|id| self.context_window_for_route(&id))
            .unwrap_or(phoenix_core::domain::sm_state::DEFAULT_CONTEXT_WINDOW)
    }

    #[must_use]
    pub fn effort_capabilities_for_route(&self, id: &RouteId) -> Option<super::EffortCapabilities> {
        let (spec, route) = self.route_entry(id)?;
        Some(spec.effort_capabilities_for(route.service.as_ref()))
    }

    #[must_use]
    pub fn effort_capabilities(&self, model_id: &str) -> Option<super::EffortCapabilities> {
        self.effort_capabilities_for_route(&self.default_route_for(model_id)?)
    }

    #[must_use]
    pub fn supports_service_tier_for_route(
        &self,
        id: &RouteId,
        tier: phoenix_core::domain::llm_types::ServiceTier,
    ) -> bool {
        self.route_entry(id).is_some_and(|(spec, route)| {
            spec.service_tier_capabilities_for(route.service.as_ref())
                .supports(tier)
        })
    }

    #[must_use]
    pub fn supports_service_tier(
        &self,
        model_id: &str,
        tier: phoenix_core::domain::llm_types::ServiceTier,
    ) -> bool {
        self.default_route_for(model_id)
            .is_some_and(|id| self.supports_service_tier_for_route(&id, tier))
    }

    #[must_use]
    pub fn effective_service_tier_for_route(
        &self,
        id: &RouteId,
        requested: phoenix_core::domain::llm_types::ServiceTier,
    ) -> phoenix_core::domain::llm_types::EffectiveServiceTier {
        phoenix_core::domain::llm_types::EffectiveServiceTier::from_preference(
            requested,
            self.supports_service_tier_for_route(
                id,
                phoenix_core::domain::llm_types::ServiceTier::Fast,
            ),
        )
    }

    #[must_use]
    pub fn effective_service_tier(
        &self,
        model_id: &str,
        requested: phoenix_core::domain::llm_types::ServiceTier,
    ) -> phoenix_core::domain::llm_types::EffectiveServiceTier {
        phoenix_core::domain::llm_types::EffectiveServiceTier::from_preference(
            requested,
            self.supports_service_tier(
                model_id,
                phoenix_core::domain::llm_types::ServiceTier::Fast,
            ),
        )
    }

    #[must_use]
    pub fn supports_effort_for_route(
        &self,
        id: &RouteId,
        effort: phoenix_core::domain::llm_types::ModelEffort,
    ) -> bool {
        self.effort_capabilities_for_route(id)
            .is_some_and(|capabilities| capabilities.supports(effort))
    }

    #[must_use]
    pub fn supports_effort(
        &self,
        model_id: &str,
        effort: phoenix_core::domain::llm_types::ModelEffort,
    ) -> bool {
        self.effort_capabilities(model_id)
            .is_some_and(|capabilities| capabilities.supports(effort))
    }

    fn effective_effort_from(
        capabilities: Option<super::EffortCapabilities>,
        explicit: Option<phoenix_core::domain::llm_types::ModelEffort>,
    ) -> phoenix_core::domain::llm_types::EffectiveEffort {
        use phoenix_core::domain::llm_types::EffectiveEffort;

        if let Some(level) = explicit {
            return EffectiveEffort::explicit(level);
        }
        match capabilities {
            Some(super::EffortCapabilities::Unsupported) => EffectiveEffort::unsupported(),
            Some(super::EffortCapabilities::Supported(capabilities)) => {
                match capabilities.native_default() {
                    super::NativeDefault::Known(level) => EffectiveEffort::native_known(level),
                    super::NativeDefault::Unknown => EffectiveEffort::native_unknown(),
                }
            }
            Some(super::EffortCapabilities::Unknown) | None => EffectiveEffort::native_unknown(),
        }
    }

    #[must_use]
    pub fn effective_effort_for_route(
        &self,
        id: &RouteId,
        explicit: Option<phoenix_core::domain::llm_types::ModelEffort>,
    ) -> phoenix_core::domain::llm_types::EffectiveEffort {
        Self::effective_effort_from(self.effort_capabilities_for_route(id), explicit)
    }

    #[must_use]
    pub fn effective_effort(
        &self,
        model_id: &str,
        explicit: Option<phoenix_core::domain::llm_types::ModelEffort>,
    ) -> phoenix_core::domain::llm_types::EffectiveEffort {
        Self::effective_effort_from(self.effort_capabilities(model_id), explicit)
    }

    /// Resolve a model id to an exact registered route, or to its explicit
    /// retired built-in replacement. A missing replacement never falls through
    /// to the deployment default.
    ///
    /// # Errors
    ///
    /// Returns an actionable reselection error when a retired identifier's
    /// explicit replacement is unavailable in this registry.
    pub fn resolve_model_id(&self, model_id: &str) -> Result<String, String> {
        if self.get(model_id).is_some() {
            return Ok(model_id.to_string());
        }
        let Some(replacement) = legacy_model_replacement(model_id) else {
            return Ok(model_id.to_string());
        };
        if self.get(replacement).is_some() {
            Ok(replacement.to_string())
        } else {
            Err(format!(
                "Model '{model_id}' has been retired; select '{replacement}', which is not available in this deployment"
            ))
        }
    }

    /// `min(catalog output limit, plan cap)` for one route.
    #[must_use]
    pub fn output_token_limit_for_route(&self, id: &RouteId) -> Option<u32> {
        let (spec, route) = self.route_entry(id)?;
        let catalog = spec.output_token_limit();
        Some(
            route
                .output_cap
                .map_or(catalog, |cap| catalog.min(cap.get())),
        )
    }

    /// Return an operator-declared output ceiling for a model's default
    /// route, or the catalog limit when the model has no route.
    ///
    /// # Panics
    /// Panics if the internal specs lock is poisoned.
    pub fn output_token_limit(&self, model_id: &str) -> Option<u32> {
        if let Some(limit) = self
            .default_route_for(model_id)
            .and_then(|id| self.output_token_limit_for_route(&id))
        {
            return Some(limit);
        }
        self.specs
            .read()
            .expect("specs lock poisoned")
            .get(model_id)
            .map(super::ModelSpec::output_token_limit)
    }

    /// List all available model IDs
    ///
    /// # Panics
    /// Panics if the internal routes lock is poisoned.
    pub fn available_models(&self) -> Vec<String> {
        let routes = self.routes.read().expect("routes lock poisoned");
        let mut models: Vec<_> = routes.keys().map(|id| id.model.clone()).collect();
        models.dedup();
        models
    }

    /// Every registered route, sorted by model then routing order.
    ///
    /// # Panics
    /// Panics if a registry lock is poisoned.
    #[must_use]
    pub fn available_execution_routes(&self) -> Vec<ExecutionRoute> {
        let routes = self.routes.read().expect("routes lock poisoned");
        let specs = self.specs.read().expect("specs lock poisoned");
        let mut models: Vec<&super::ModelSpec> = specs.values().collect();
        models.sort_by(|left, right| left.id.cmp(&right.id));
        let mut out = Vec::new();
        for spec in models {
            for plan in Self::plan_order_for(self.config.access.as_ref(), spec) {
                if let Some(route) = routes.get(&RouteId::new(spec.id.clone(), plan.clone())) {
                    out.push(ExecutionRoute {
                        model: spec.id.clone(),
                        connection: plan.as_str().to_owned(),
                        supported_efforts: spec.effort_capabilities_for(route.service.as_ref()),
                    });
                }
            }
        }
        out
    }

    #[must_use]
    pub fn is_builtin_model(&self, model: &str) -> bool {
        self.specs
            .read()
            .ok()
            .and_then(|specs| {
                specs
                    .get(model)
                    .map(|spec| spec.source == ModelSource::BuiltIn)
            })
            .unwrap_or(false)
    }

    /// Default route's plan name (compatibility shim).
    #[must_use]
    pub fn connection_for_model(&self, model: &str) -> Option<String> {
        self.default_plan_for(model)
            .map(|plan| plan.as_str().to_owned())
    }

    /// Exact (model, plan) route.
    #[must_use]
    pub fn get_execution_service(
        &self,
        model: &str,
        connection: &str,
    ) -> Option<Arc<dyn LlmService>> {
        let plan = AccessPlanName::parse(connection).ok()?;
        self.route_entry(&RouteId::new(model, plan))
            .map(|(_, route)| route.service)
    }

    /// Validate an exact registered route and its optional effort.
    ///
    /// # Errors
    /// Returns an error when the route is absent or does not support the effort.
    pub fn validate_execution_route(
        &self,
        model: &str,
        connection: &str,
        effort: Option<phoenix_core::domain::llm_types::ModelEffort>,
    ) -> Result<ExecutionRoute, String> {
        let route = self
            .available_execution_routes()
            .into_iter()
            .find(|route| route.model == model && route.connection == connection)
            .ok_or_else(|| format!("Model '{model}' is unavailable through '{connection}'"))?;
        if let Some(effort) = effort {
            if !route.supported_efforts.supports(effort) {
                return Err(format!(
                    "Model '{model}' through '{connection}' does not support effort '{effort:?}'"
                ));
            }
        }
        Ok(route)
    }

    fn execution_connection(spec: &super::ModelSpec, service: &dyn LlmService) -> String {
        if service.uses_codex_bridge() {
            return "codex".to_string();
        }
        match spec.backend {
            ModelBackend::Anthropic => "anthropic",
            ModelBackend::OpenAIResponses => "openai_responses",
            ModelBackend::OpenAIChatCompletions => "openai_chat_completions",
            ModelBackend::Mock => "mock",
        }
        .to_string()
    }

    /// Get detailed information about available models
    ///
    /// # Panics
    /// Panics if the internal services or specs lock is poisoned.
    pub fn available_model_info(&self) -> Vec<ModelInfo> {
        let routes = self.routes.read().expect("routes lock poisoned");
        let specs = self.specs.read().expect("specs lock poisoned");
        let mut model_infos = Vec::new();
        for (model_id, spec) in specs.iter() {
            let access_plans: Vec<super::ModelAccessRoute> =
                Self::plan_order_for(self.config.access.as_ref(), spec)
                    .into_iter()
                    .filter_map(|plan| {
                        let route = routes.get(&RouteId::new(model_id.clone(), plan.clone()))?;
                        Some(super::ModelAccessRoute {
                            plan: plan.as_str().to_owned(),
                            context_window: spec.context_window_for(route.service.as_ref()),
                            effort_capabilities: spec
                                .effort_capabilities_for(route.service.as_ref()),
                            service_tier_capabilities: spec
                                .service_tier_capabilities_for(route.service.as_ref()),
                        })
                    })
                    .collect();
            let Some(default) = access_plans.first() else {
                continue;
            };
            model_infos.push(ModelInfo {
                id: spec.id.clone(),
                // Display-family metadata is independent from wire protocol.
                provider: spec.family.clone(),
                description: spec.description.clone(),
                context_window: default.context_window,
                recommended: spec.recommended,
                effort_capabilities: default.effort_capabilities.clone(),
                service_tier_capabilities: default.service_tier_capabilities,
                default_access_plan: default.plan.clone(),
                access_plans,
            });
        }
        model_infos
    }

    /// Resolve a registered model id to a provider display name.
    ///
    /// Uses the model's display-family metadata so compatible endpoints can
    /// show model ownership independently from the wire-protocol backend.
    ///
    /// Returns `"Unknown"` when the model is not currently registered.
    ///
    /// # Panics
    /// Panics if the internal specs lock is poisoned.
    pub fn provider_display_name(&self, model_id: &str) -> String {
        if let Some(spec) = self
            .specs
            .read()
            .expect("specs lock poisoned")
            .get(model_id)
            .cloned()
        {
            return spec.family.clone();
        }

        Self::model_specs(&self.config)
            .into_iter()
            .find(|spec| spec.id == model_id)
            .map_or_else(
                || infer_provider_display_from_model_id(model_id),
                |spec| spec.family.clone(),
            )
    }

    /// Check if any models are available
    pub fn has_models(&self) -> bool {
        self.routes.read().is_ok_and(|map| !map.is_empty())
    }

    /// Path the **currently-loaded** Codex/ChatGPT credential was constructed
    /// from, or `None` if no credential is active. Tracks reload state, not
    /// startup state — read by the login preflight to compute
    /// `restart_required_after_login` against where the next in-app login
    /// would write.
    pub fn current_codex_loaded_path(&self) -> Option<std::path::PathBuf> {
        self.current_codex_loaded_path
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    /// Build a registry with a single `claude-sonnet-5` slot wired to
    /// `service`. Test-only: bypasses `LlmConfig` and credential plumbing so
    /// integration-flavoured tests in non-llm modules (chain Q&A) can drive
    /// the public registry surface against a mock service.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test_with_sonnet(service: Arc<dyn LlmService>) -> Self {
        let specs: HashMap<String, super::ModelSpec> = all_models()
            .into_iter()
            .filter(|spec| spec.id == "claude-sonnet-5")
            .map(|mut spec| {
                // The injected service declares no reasoning-effort capabilities.
                spec.effort_capabilities = super::EffortCapabilities::Unknown;
                (spec.id.clone(), spec)
            })
            .collect();
        let (id, route) = Self::legacy_route(&specs["claude-sonnet-5"], service);
        let mut routes = RouteMap::new();
        routes.insert(id, route);
        Self {
            routes: std::sync::RwLock::new(routes),
            specs: std::sync::RwLock::new(specs),
            default_model: std::sync::RwLock::new("claude-sonnet-5".to_string()),
            codex_bridge_loaded_at_startup: false,
            current_codex_loaded_path: std::sync::RwLock::new(None),
            current_codex_credential: std::sync::RwLock::new(None),
            codex_reload: tokio::sync::Mutex::new(()),
            unavailable_plans: std::sync::RwLock::new(BTreeMap::new()),
            config: Arc::new(LlmConfig::default()),
        }
    }

    /// Inject built-in model routes with bounded fixture limits, without credentials.
    ///
    /// # Panics
    /// Panics for empty fixtures, unknown built-in IDs, mismatched service IDs,
    /// or output limits outside the supplied context window.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn for_test_with_model_limits(
        models: Vec<(&str, Arc<dyn LlmService>, usize, u32)>,
    ) -> Self {
        let registry = Self::new_empty();
        models
            .first()
            .expect("at least one fixture model")
            .0
            .clone_into(&mut registry.default_model.write().unwrap());
        registry.specs.write().unwrap().clear();
        for (id, service, context, output) in models {
            assert_eq!(id, service.model_id());
            assert!(output > 0 && (output as usize) < context);
            let mut spec = all_models().into_iter().find(|spec| spec.id == id).unwrap();
            spec.context_window = context;
            spec.max_output_tokens = output;
            spec.effort_capabilities = super::EffortCapabilities::Unknown;
            let (route_id, route) = Self::legacy_route(&spec, service);
            registry.specs.write().unwrap().insert(id.to_owned(), spec);
            registry.routes.write().unwrap().insert(route_id, route);
        }
        registry
    }

    /// Get a mid-tier "Sonnet-class" model balanced for cost vs accuracy.
    ///
    /// Used by chain Q&A (REQ-CHN-006) where the same model identifier is
    /// pinned across all questions on the same chain so quality and latency
    /// don't drift. Returns the (`model_id`, service) pair so the caller
    /// can persist the identifier into `chain_qa.model`.
    ///
    /// Preference order: claude-sonnet-5 → claude-sonnet-4-6 → gpt-6-sol → gpt-5.6-sol → registry default.
    /// Returns None only when the registry has no models at all.
    pub fn get_mid_tier_model(&self) -> Option<(String, Arc<dyn LlmService>)> {
        const PREFERRED: &[&str] = &[
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "gpt-6-sol",
            "gpt-5.6-sol",
        ];
        for id in PREFERRED {
            if let Some(service) = self.get(id) {
                return Some(((*id).to_string(), service));
            }
        }
        self.default().map(|s| (self.default_model_id(), s))
    }

    /// Get a cheap/fast model for auxiliary tasks like title generation.
    /// Prefers: claude-haiku-4-5 > gpt-5.6-luna > any available model
    pub fn get_cheap_model_with_id(&self) -> Option<(String, Arc<dyn LlmService>)> {
        const CHEAP_MODELS: &[&str] = &["claude-haiku-4-5", "gpt-5.6-luna"];
        for model_id in CHEAP_MODELS {
            if let Some(service) = self.get(model_id) {
                return Some(((*model_id).to_string(), service));
            }
        }
        self.default()
            .map(|service| (self.default_model_id(), service))
    }

    pub fn get_cheap_model(&self) -> Option<Arc<dyn LlmService>> {
        self.get_cheap_model_with_id().map(|(_, service)| service)
    }

    /// Get the cheapest available model ID from the same provider family as `parent_model_id`.
    /// Falls back to `parent_model_id` if no cheap model is available for that provider.
    ///
    /// # Panics
    /// Panics if the internal specs or services lock is poisoned.
    pub fn cheap_model_id_for_provider(&self, parent_model_id: &str) -> String {
        let parent = {
            let specs = self.specs.read().expect("specs lock poisoned");
            specs.get(parent_model_id).map(|s| (s.backend, s.source))
        };

        let Some((parent_backend, parent_source)) = parent else {
            return parent_model_id.to_string();
        };

        if parent_source == ModelSource::External {
            return parent_model_id.to_string();
        }

        let candidates: &[&str] = match parent_backend {
            ModelBackend::Anthropic => &["claude-haiku-4-5"],
            ModelBackend::OpenAIResponses => &["gpt-5.6-luna"],
            ModelBackend::OpenAIChatCompletions => return parent_model_id.to_string(),
            ModelBackend::Mock => return "mock".to_string(),
        };

        let routes = self.routes.read().expect("routes lock poisoned");
        candidates
            .iter()
            .find(|id| routes.keys().any(|route| route.model == **id))
            .map_or_else(
                || parent_model_id.to_string(),
                std::string::ToString::to_string,
            )
    }

    pub fn current_codex_credential(&self) -> Option<Arc<CodexCredential>> {
        self.current_codex_credential
            .read()
            .ok()
            .and_then(|credential| credential.clone())
    }

    /// Re-resolve the active Codex/ChatGPT credential and rebuild the `OpenAI`
    /// bridge services in place. Called from the login completion handlers
    /// (`settle_pkce` / `settle_device`) after a successful in-app login so
    /// the next `OpenAI` request picks up the new account without a Phoenix
    /// restart.
    ///
    /// On reload:
    ///  - If the active path produces a credential, every `OpenAI` model spec
    ///    gets a fresh `LlmServiceImpl::new_with_codex_backend` registered
    ///    under its id (replacing any prior bridge entry or non-bridge
    ///    direct-API-key entry).
    ///  - If the active path is `None` (logout-equivalent: file deleted, env
    ///    flag cleared), `OpenAI` bridge entries are removed. Direct `OpenAI`
    ///    via `OPENAI_API_KEY` is *not* re-registered here — callers that
    ///    need that should restart. Logging out is filed separately.
    ///
    /// Returns the path swap so the caller can log "active credential
    /// changed from X to Y" without re-reading the locks.
    ///
    /// Concurrency: holds write locks on `services` and
    /// `current_codex_loaded_path` for the duration. Concurrent `get()` /
    /// `available_models()` callers either see the prior state or the new
    /// state — never a torn map.
    pub async fn reload_codex_credential(&self) -> CodexReloadOutcome {
        let _reload = self.codex_reload.lock().await;
        let runtime_env = self.config.runtime_env.clone();
        let snapshot = tokio::task::spawn_blocking(move || {
            let path = codex_credential::resolve_active_auth_path(&runtime_env);
            let credential = path
                .as_ref()
                .map(|path| CodexCredential::load(path.clone()));
            (path, credential)
        })
        .await;

        let (new_path, credential) = match snapshot {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(%error, "Codex credential snapshot task failed; preserving prior bridge state");
                return self.codex_reload_failure_outcome();
            }
        };
        let cred_with_account = match credential {
            Some(Ok(credential)) => Some(credential),
            Some(Err(error)) => {
                tracing::warn!(%error, "Codex credential snapshot failed; preserving prior bridge state");
                return self.codex_reload_failure_outcome();
            }
            None => None,
        };

        let Some((credential, _)) = cred_with_account.as_ref() else {
            return self.reload_codex_credential_snapshot(new_path, None, None);
        };
        let Some((catalog, discovery_identity)) = Self::fetch_codex_catalog(credential).await
        else {
            return self.codex_reload_failure_outcome();
        };

        let validation_path = new_path.clone();
        let validation =
            tokio::task::spawn_blocking(move || validation_path.map(CodexCredential::load)).await;
        let validated_credential = match validation {
            Ok(Some(Ok(credential))) => credential,
            Ok(None) => return self.codex_reload_failure_outcome(),
            Ok(Some(Err(error))) => {
                tracing::warn!(%error, "Codex credential changed during model discovery; preserving prior bridge state");
                return self.codex_reload_failure_outcome();
            }
            Err(error) => {
                tracing::warn!(%error, "Codex credential validation task failed; preserving prior bridge state");
                return self.codex_reload_failure_outcome();
            }
        };
        let Some(validated_identity) = validated_credential.0.get_with_account_id().await else {
            return self.codex_reload_failure_outcome();
        };
        if validated_identity != discovery_identity {
            tracing::warn!("Codex credential identity changed during model discovery; preserving prior bridge state");
            return self.codex_reload_failure_outcome();
        }

        self.reload_codex_credential_snapshot(
            new_path,
            Some(&validated_credential),
            catalog.as_ref(),
        )
    }

    /// Same as [`Self::reload_codex_credential`] but accepts an explicit
    /// path resolution. Used by tests that need to drive reload deterministically
    /// without manipulating process-wide env vars.
    ///
    /// # Panics
    /// Panics if the internal services, specs, or loaded-path lock is poisoned.
    pub fn reload_codex_credential_with(
        &self,
        new_path: Option<std::path::PathBuf>,
    ) -> CodexReloadOutcome {
        let cred_with_account = match new_path.as_ref() {
            Some(path) => match CodexCredential::load(path.clone()) {
                Ok((cred, account_id)) => Some((cred, account_id)),
                Err(e) => {
                    // Load failed for a specified path. Do NOT swap services
                    // or update `current_codex_loaded_path`: pretending we
                    // loaded the file would suppress the UI's
                    // restart-required warning even though the bridge isn't
                    // actually live. Preserve the prior state — if the user
                    // had a working credential before, requests keep going
                    // through it; if not, OpenAI stays unavailable and the
                    // preflight honestly still asks for a restart.
                    tracing::warn!(error = %e, path = %path.display(),
                        "codex_login: reload failed to load credential — preserving prior bridge state");
                    let prior_path = self
                        .current_codex_loaded_path
                        .read()
                        .ok()
                        .and_then(|g| g.clone());
                    return CodexReloadOutcome {
                        previous_path: prior_path.clone(),
                        current_path: prior_path,
                        credential_loaded: false,
                    };
                }
            },
            None => None,
        };
        self.reload_codex_credential_snapshot(new_path, cred_with_account.as_ref(), None)
    }

    fn codex_reload_failure_outcome(&self) -> CodexReloadOutcome {
        let prior_path = self
            .current_codex_loaded_path
            .read()
            .ok()
            .and_then(|path| path.clone());
        CodexReloadOutcome {
            previous_path: prior_path.clone(),
            current_path: prior_path,
            credential_loaded: false,
        }
    }

    #[allow(clippy::too_many_lines)]
    fn reload_codex_credential_snapshot(
        &self,
        new_path: Option<std::path::PathBuf>,
        cred_with_account: Option<&(Arc<CodexCredential>, Option<String>)>,
        codex_catalog: Option<&HashSet<String>>,
    ) -> CodexReloadOutcome {
        let codex_plan = match self.config.access.as_ref() {
            None => Some(AccessPlanName::parse("codex").expect("legacy plan name")),
            Some(access) => access
                .plans()
                .values()
                .find(|plan| plan.is_codex_oauth())
                .map(|plan| plan.name().clone()),
        };
        let Some(codex_plan) = codex_plan else {
            tracing::info!("codex_login: no codex_oauth access plan declared; routes unchanged");
            return self.reload_without_route_change(new_path, cred_with_account);
        };
        let declared_plan = self
            .config
            .access
            .as_ref()
            .and_then(|access| access.plan(codex_plan.as_str()));
        let mut new_codex_services: HashMap<String, Arc<dyn LlmService>> = HashMap::new();
        let mut new_codex_specs: HashMap<String, super::ModelSpec> = HashMap::new();
        let bound_cred = cred_with_account.and_then(|(cred, account_id)| {
            account_id
                .as_ref()
                .and_then(|id| AccountBoundCodexCredential::new(Arc::clone(cred), id.clone()))
        });
        if cred_with_account.is_some() && bound_cred.is_none() {
            tracing::warn!("Codex account ID is unavailable; withholding account-scoped models");
        }
        if let Some(bound_cred) = bound_cred {
            let bound_cred = Arc::new(bound_cred);
            for spec in Self::model_specs(&self.config) {
                let serves = declared_plan.map_or_else(
                    || Self::is_codex_bridge_model(&spec),
                    |plan| plan.statically_serves(&spec),
                );
                if !serves {
                    continue;
                }
                Self::observe_codex_catalog(&spec, codex_catalog);
                let service = match declared_plan {
                    None => Self::codex_service(
                        &spec,
                        &bound_cred,
                        self.config.custom_headers.clone(),
                        None,
                    ),
                    Some(plan) => Self::codex_service(
                        &spec,
                        &bound_cred,
                        plan_headers(plan),
                        Some(plan.name().clone()),
                    ),
                };
                new_codex_services.insert(spec.id.clone(), service);
                new_codex_specs.insert(spec.id.clone(), spec);
            }
        }

        let previous_path = {
            let mut routes = self.routes.write().expect("routes lock poisoned");
            let mut specs = self.specs.write().expect("specs lock poisoned");
            let mut current_path = self
                .current_codex_loaded_path
                .write()
                .expect("loaded-path lock poisoned");
            let mut current_credential = self
                .current_codex_credential
                .write()
                .expect("codex credential lock poisoned");

            // Remove existing OpenAI entries before inserting the new ones,
            // so deregister-on-logout (cred=None) and switch-account both
            // converge on the right state.
            if self.config.access.is_none() {
                // Legacy: the bridge replaces the direct Responses route.
                let openai_ids: HashSet<String> = Self::model_specs(&self.config)
                    .iter()
                    .filter(|s| Self::is_codex_bridge_model(s))
                    .map(|s| s.id.clone())
                    .collect();
                routes.retain(|id, _| !openai_ids.contains(&id.model));
            } else {
                routes.retain(|id, _| id.plan != codex_plan);
            }
            for (id, svc) in new_codex_services {
                routes.insert(
                    RouteId::new(id, codex_plan.clone()),
                    Route {
                        output_cap: declared_plan
                            .and_then(|plan| plan.max_output_caps().get(&svc_model(&svc)).copied()),
                        service: svc,
                    },
                );
            }
            for (id, spec) in new_codex_specs {
                specs.insert(id, spec);
            }
            specs.retain(|model, _| routes.keys().any(|route| &route.model == model));

            let prev = current_path.clone();
            current_path.clone_from(&new_path);
            *current_credential = cred_with_account.map(|(credential, _)| Arc::clone(credential));
            if let Ok(mut default_model) = self.default_model.write() {
                *default_model = Self::pick_default_model(&routes, &self.config);
            }
            prev
        };

        let outcome = CodexReloadOutcome {
            previous_path,
            current_path: new_path,
            credential_loaded: cred_with_account.is_some(),
        };
        tracing::info!(
            previous_path = ?outcome.previous_path,
            current_path = ?outcome.current_path,
            credential_loaded = outcome.credential_loaded,
            "codex_login: reloaded ChatGPT bridge credential"
        );
        outcome
    }

    fn reload_without_route_change(
        &self,
        new_path: Option<std::path::PathBuf>,
        cred_with_account: Option<&(Arc<CodexCredential>, Option<String>)>,
    ) -> CodexReloadOutcome {
        let previous_path = {
            let mut current_path = self
                .current_codex_loaded_path
                .write()
                .expect("loaded-path lock poisoned");
            let prev = current_path.clone();
            current_path.clone_from(&new_path);
            *self
                .current_codex_credential
                .write()
                .expect("codex credential lock poisoned") =
                cred_with_account.map(|(credential, _)| Arc::clone(credential));
            prev
        };
        CodexReloadOutcome {
            previous_path,
            current_path: new_path,
            credential_loaded: cred_with_account.is_some(),
        }
    }
}

fn svc_model(service: &Arc<dyn LlmService>) -> String {
    service.model_id().to_owned()
}

fn plan_headers(plan: &super::access::DeclaredPlan) -> Vec<(String, String)> {
    plan.headers()
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// Adapter that presents an `Arc<dyn LlmService>` as the narrow base-crate
/// [`phoenix_core::llm_service::CompletionService`]. A blanket
/// `impl CompletionService for T: LlmService` would violate the orphan rule
/// (both trait and type parameter are foreign to the base crate), and unsizing
/// coercion between two distinct trait objects (`Arc<dyn LlmService>` ->
/// `Arc<dyn CompletionService>`) isn't available — so the selector wraps the
/// service in this local newtype and flattens the rich `LlmError` to a display
/// string at the boundary.
struct AsCompletion(Arc<dyn LlmService>);

#[async_trait::async_trait]
impl phoenix_core::llm_service::CompletionService for AsCompletion {
    async fn complete(&self, request: &super::LlmRequest) -> Result<super::LlmResponse, String> {
        LlmService::complete(self.0.as_ref(), request)
            .await
            .map_err(|e| e.to_string())
    }
}

impl phoenix_core::llm_service::LlmSelector for ModelRegistry {
    fn get(&self, model_id: &str) -> Option<Arc<dyn phoenix_core::llm_service::CompletionService>> {
        ModelRegistry::get(self, model_id).map(|svc| {
            Arc::new(AsCompletion(svc)) as Arc<dyn phoenix_core::llm_service::CompletionService>
        })
    }

    fn default_service(&self) -> Option<Arc<dyn phoenix_core::llm_service::CompletionService>> {
        ModelRegistry::default(self).map(|svc| {
            Arc::new(AsCompletion(svc)) as Arc<dyn phoenix_core::llm_service::CompletionService>
        })
    }

    fn default_selection(&self) -> Option<phoenix_core::llm_service::CompletionSelection> {
        let model_id = self.default_model_id();
        ModelRegistry::get(self, &model_id).map(|service| {
            phoenix_core::llm_service::CompletionSelection {
                model_id: model_id.clone(),
                service: Arc::new(AsCompletion(service))
                    as Arc<dyn phoenix_core::llm_service::CompletionService>,
                effective_effort: self.effective_effort(&model_id, None),
                max_output_tokens: self.output_token_limit(&model_id),
            }
        })
    }

    fn get_cheap_model(&self) -> Option<Arc<dyn phoenix_core::llm_service::CompletionService>> {
        ModelRegistry::get_cheap_model(self).map(|svc| {
            Arc::new(AsCompletion(svc)) as Arc<dyn phoenix_core::llm_service::CompletionService>
        })
    }

    fn get_cheap_selection(&self) -> Option<phoenix_core::llm_service::CompletionSelection> {
        self.get_cheap_model_with_id().map(|(model_id, service)| {
            phoenix_core::llm_service::CompletionSelection {
                model_id: model_id.clone(),
                service: Arc::new(AsCompletion(service))
                    as Arc<dyn phoenix_core::llm_service::CompletionService>,
                effective_effort: self.effective_effort(&model_id, None),
                max_output_tokens: self.output_token_limit(&model_id),
            }
        })
    }
}

/// Result of [`ModelRegistry::reload_codex_credential`]. Surfaced so the
/// caller can log a precise "swapped path X -> Y" line without re-acquiring
/// the registry's internal locks.
#[derive(Debug, Clone)]
pub struct CodexReloadOutcome {
    pub previous_path: Option<std::path::PathBuf>,
    pub current_path: Option<std::path::PathBuf>,
    pub credential_loaded: bool,
}

#[cfg(test)]
mod access_plan_tests;
#[cfg(test)]
mod legacy_golden_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{EffortCapabilities, NativeDefault, ServiceTierCapabilities};
    use crate::parse_external_models;
    use crate::ModelEffort;
    use std::collections::HashSet;

    #[test]
    fn gemini_builtins_require_a_configured_gateway_and_keep_google_identity() {
        let mut config = LlmConfig {
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        };
        let without_endpoint = ModelRegistry::new(&config);
        config.openai_chat_completions_base_url =
            Some("https://api.openai.com/v1/chat/completions".into());
        let openai_endpoint = ModelRegistry::new(&config);
        config.openai_chat_completions_base_url =
            Some("https://gateway.example/v1/chat/completions".into());
        let registry = ModelRegistry::new(&config);
        for model in [
            "google/gemini-4-neon",
            "google/gemini-4-hydrogen",
            "google/gemini-4-carbon",
            "google/gemini-4-argon",
        ] {
            assert!(without_endpoint.get(model).is_none());
            assert!(openai_endpoint.get(model).is_none());
            assert!(registry.get(model).is_some());
            assert_eq!(registry.context_window(model), 1_048_576);
            assert_eq!(registry.provider_display_name(model), "Google");
        }
    }

    #[test]
    fn actual_outbound_model_name_survives_registry_logging_and_request_overrides() {
        let overrides = RequestModelOverrides::parse(
            r#"{"openai_responses":{"gpt-6-luna":"gpt-6-astra"}}"#,
            &all_models(),
        )
        .unwrap();
        let direct = ModelRegistry::new(&LlmConfig {
            openai_api_key: Some("offline-not-dispatched".into()),
            request_models: overrides.clone(),
            ..Default::default()
        });
        let service = direct.get("gpt-6-luna").unwrap();
        assert_eq!(service.model_id(), "gpt-6-luna");
        assert_eq!(service.outbound_model_name(), Some("gpt-6-astra"));

        let directory = tempfile::tempdir().unwrap();
        let codex = ModelRegistry::new_with_codex_catalog(
            &LlmConfig {
                use_codex_auth: true,
                codex_credential: Some(fake_codex_credential(&directory)),
                request_models: overrides,
                ..Default::default()
            },
            Some(&HashSet::from(["gpt-6-luna".to_owned()])),
        );
        let service = codex.get("gpt-6-luna").unwrap();
        assert!(service.uses_codex_bridge());
        assert_eq!(service.outbound_model_name(), Some("gpt-6-luna"));
    }

    #[test]
    fn request_model_map_validates_exact_routes_and_catalog_identity() {
        let specs = merge_model_specs(all_models(), &[external_gateway_model()]);
        let valid = RequestModelOverrides::parse(
            r#"{"anthropic":{"claude-sonnet-5":"anthropic/claude-sonnet-5"},"openai_responses":{"gpt-6.1-sol":"gateway/gpt-sol"},"openai_chat_completions":{}}"#,
            &specs,
        ).unwrap();
        assert_eq!(valid.len(), 2);
        assert_eq!(
            valid
                .resolve(
                    specs.iter().find(|s| s.id == "claude-sonnet-5").unwrap(),
                    false
                )
                .as_str(),
            "anthropic/claude-sonnet-5"
        );
        for (raw, reason) in [
            ("not json", "invalid JSON map"),
            ("[]", "invalid JSON map"),
            (r#"{"codex":{"gpt-6.1-sol":"other"}}"#, "unknown route"),
            (r#"{"anthropic":{"absent":"other"}}"#, "unknown model ID"),
            (
                r#"{"anthropic":{"gpt-6.1-sol":"other"}}"#,
                "different backend",
            ),
            (
                r#"{"anthropic":{"claude-sonnet-5":"  "}}"#,
                "blank request name",
            ),
        ] {
            let error = RequestModelOverrides::parse(raw, &specs).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
        let dormant = RequestModelOverrides::parse(
            r#"{"openai_responses":{"gpt-6.1-sol":"gateway/gpt-sol"}}"#,
            &specs,
        )
        .unwrap();
        let gpt = specs.iter().find(|s| s.id == "gpt-6.1-sol").unwrap();
        assert_eq!(dormant.resolve(gpt, true).as_str(), "gpt-6.1-sol");
        assert_eq!(dormant.resolve(gpt, false).as_str(), "gateway/gpt-sol");
        assert_eq!(
            valid
                .resolve(specs.iter().find(|s| s.id == "gpt-6.1-sol").unwrap(), true)
                .as_str(),
            "gpt-6.1-sol"
        );
    }

    #[test]
    fn duplicate_request_name_keys_are_rejected_at_both_levels() {
        for raw in [
            r#"{"anthropic":{"claude-sonnet-5":"","claude-sonnet-5":"alias"}}"#,
            r#"{"anthropic":{"absent":"alias"},"anthropic":{"claude-sonnet-5":"alias"}}"#,
            r#"{"anthropic":{"claude-sonnet-5":"alias","claude-sonnet-5":"alias"}}"#,
            r#"{"anthropic":{},"anthropic":{}}"#,
        ] {
            let error = RequestModelOverrides::parse(raw, &all_models()).unwrap_err();
            assert!(error.contains("duplicate"), "{error}");
        }
    }

    #[test]
    fn request_override_changes_route_key_not_catalog_capabilities_or_default_key() {
        let original = LlmConfig {
            anthropic_api_key: Some("key".into()),
            openai_api_key: Some("key".into()),
            ..Default::default()
        };
        let overrides = RequestModelOverrides::parse(
            r#"{"anthropic":{"claude-sonnet-5-5":"anthropic/claude-sonnet-5-5"},"openai_responses":{"gpt-6.1-sol":"gateway/gpt-sol"}}"#,
            &ModelRegistry::model_specs(&original),
        ).unwrap();
        let mapped = LlmConfig {
            request_models: overrides,
            ..original.clone()
        };
        let first = ModelRegistry::new(&original);
        let second = ModelRegistry::new(&mapped);
        for (id, expected_request) in [
            ("claude-sonnet-5-5", "anthropic/claude-sonnet-5-5"),
            ("gpt-6.1-sol", "gateway/gpt-sol"),
        ] {
            let before = first.get(id).unwrap().continuation_route_key();
            let after = second.get(id).unwrap().continuation_route_key();
            assert!(before.contains(&format!(":{id}:")));
            assert!(after.contains(&format!(":{expected_request}:")));
            assert_ne!(before, after);
            let spec = second.specs.read().unwrap().get(id).unwrap().clone();
            assert_eq!(spec.id, id);
            assert_eq!(spec.default_request_name.as_str(), id);
            assert_eq!(
                second.effort_capabilities(id),
                first.effort_capabilities(id)
            );
        }
    }

    #[test]
    fn codex_bridge_transport_is_websocket_across_registration_paths() {
        assert_eq!(codex_bridge_transport(), LlmTransport::Websocket);
    }

    #[test]
    fn supported_codex_builtins_register_when_advisory_catalog_is_absent_or_omits_them() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        let unrelated = HashSet::from(["provider-model-unknown-to-phoenix".to_string()]);

        for registry in [
            ModelRegistry::new_with_codex_catalog(&config, None),
            ModelRegistry::new_with_codex_catalog(&config, Some(&unrelated)),
        ] {
            for id in [
                "gpt-6.2-astra",
                "gpt-6.2-sol",
                "gpt-6.1-terra",
                "gpt-6-astra",
                "gpt-6.1-sol",
                "gpt-6-sol",
                "gpt-6-luna",
            ] {
                assert!(
                    registry.get(id).is_some(),
                    "missing supported built-in {id}"
                );
            }
            assert!(registry.get("provider-model-unknown-to-phoenix").is_none());
        }
    }

    #[test]
    fn legacy_model_replacements_are_explicit_and_exhaustive() {
        assert_eq!(
            legacy_model_replacement("gpt-5.3-codex"),
            Some("gpt-5.6-sol")
        );
        assert_eq!(
            legacy_model_replacement("gpt-5.4-mini"),
            Some("gpt-5.6-luna")
        );
        assert_eq!(legacy_model_replacement("gpt-5.4"), Some("gpt-5.6-sol"));
        assert_eq!(legacy_model_replacement("gpt-5.5"), Some("gpt-5.6-sol"));
        assert_eq!(legacy_model_replacement("gpt-5.6-sol"), None);
        assert_eq!(legacy_model_replacement("custom/gpt-5.5"), None);
    }

    #[test]
    fn unavailable_legacy_replacement_does_not_fall_back_to_default() {
        let registry = ModelRegistry::new(&LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            ..Default::default()
        });
        let default_model = registry.default_model_id();
        assert!(registry.get(&default_model).is_some());

        let error = registry
            .resolve_model_id("gpt-5.5")
            .expect_err("missing explicit replacement must fail");
        assert!(error.contains("gpt-5.6-sol"));
        assert!(error.contains("not available"));
        assert!(!error.contains(&format!("select '{default_model}'")));
    }

    #[test]
    fn custom_exact_route_precedes_legacy_model_mapping() {
        let custom = parse_external_models(
            r#"[{"id":"gpt-5.5","api_name":"operator/gpt-5.5","backend":"openai_responses","description":"Operator-defined exact legacy ID","context_window":128000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false}]"#,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
        let registry = ModelRegistry::new(&LlmConfig {
            openai_api_key: Some("test-key".to_string()),
            external_models: vec![custom],
            ..Default::default()
        });

        assert_eq!(registry.resolve_model_id("gpt-5.5").unwrap(), "gpt-5.5");
        assert_eq!(
            registry.connection_for_model("gpt-5.5").as_deref(),
            Some("openai_responses")
        );
    }

    #[test]
    fn astra_registration_is_independent_across_direct_and_codex_routes() {
        let direct = ModelRegistry::new(&LlmConfig {
            openai_api_key: Some("test-key".to_string()),
            ..Default::default()
        });
        assert!(direct.get("gpt-6-astra").is_some());
        assert_eq!(direct.context_window("gpt-6-astra"), 1_050_000);

        let dir = tempfile::tempdir().unwrap();
        let codex_config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        let omitted = ModelRegistry::new_with_codex_catalog(&codex_config, Some(&HashSet::new()));
        assert!(omitted.get("gpt-6-astra").is_some());
        assert!(omitted.get("gpt-5.6-sol").is_some());
        assert_eq!(omitted.context_window("gpt-6-astra"), 272_000);

        let catalog = HashSet::from(["gpt-6-astra".to_string()]);
        let listed = ModelRegistry::new_with_codex_catalog(&codex_config, Some(&catalog));
        assert!(listed.get("gpt-6-astra").is_some());
        assert_eq!(listed.context_window("gpt-6-astra"), 272_000);
    }

    #[test]
    fn gpt6_sol_luna_route_capabilities_are_truthful() {
        let direct = ModelRegistry::new(&LlmConfig {
            openai_api_key: Some("test-key".to_string()),
            ..Default::default()
        });
        for id in ["gpt-6-sol", "gpt-6-luna"] {
            let info = direct
                .available_model_info()
                .into_iter()
                .find(|model| model.id == id)
                .unwrap();
            assert!(matches!(
                info.effort_capabilities,
                EffortCapabilities::Supported(ref caps)
                    if caps.levels().contains(&ModelEffort::None)
                        && caps.native_default() == NativeDefault::Known(ModelEffort::Medium)
            ));
            assert_eq!(
                info.service_tier_capabilities,
                ServiceTierCapabilities::Supported
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let codex_config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        let catalog = HashSet::from(["gpt-6-sol".to_string(), "gpt-6-luna".to_string()]);
        let codex = ModelRegistry::new_with_codex_catalog(&codex_config, Some(&catalog));
        for id in ["gpt-6-sol", "gpt-6-luna"] {
            let info = codex
                .available_model_info()
                .into_iter()
                .find(|model| model.id == id)
                .unwrap();
            assert!(matches!(
                info.effort_capabilities,
                EffortCapabilities::Supported(ref caps)
                    if !caps.levels().contains(&ModelEffort::None)
                        && caps.native_default() == NativeDefault::Known(ModelEffort::Medium)
            ));
            assert_eq!(info.context_window, 272_000);
            assert_eq!(
                info.service_tier_capabilities,
                ServiceTierCapabilities::Supported
            );
        }
    }

    #[test]
    fn gpt_61_sol_uses_route_native_effort_and_context() {
        let direct = ModelRegistry::new(&LlmConfig {
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        });
        let info = direct
            .available_model_info()
            .into_iter()
            .find(|m| m.id == "gpt-6.1-sol")
            .unwrap();
        assert_eq!(info.context_window, 1_050_000);
        assert_eq!(
            info.service_tier_capabilities,
            ServiceTierCapabilities::Supported
        );
        assert!(
            matches!(&info.effort_capabilities, EffortCapabilities::Supported(caps)
            if caps.native_default() == NativeDefault::Known(ModelEffort::Medium)
                && !caps.levels().contains(&ModelEffort::None)
                && caps.levels().contains(&ModelEffort::Max))
        );

        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        for catalog in [None, Some(HashSet::new())] {
            let codex = ModelRegistry::new_with_codex_catalog(&config, catalog.as_ref());
            let info = codex
                .available_model_info()
                .into_iter()
                .find(|m| m.id == "gpt-6.1-sol")
                .unwrap();
            assert_eq!(info.context_window, 272_000);
            assert_eq!(
                info.service_tier_capabilities,
                ServiceTierCapabilities::Supported
            );
            assert!(
                matches!(&info.effort_capabilities, EffortCapabilities::Supported(caps)
                if caps.native_default() == NativeDefault::Known(ModelEffort::Medium)
                    && !caps.levels().contains(&ModelEffort::None)
                    && caps.levels().contains(&ModelEffort::Max))
            );
        }
    }

    #[test]
    fn codex_default_order_is_independent_of_advisory_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        let only_luna = HashSet::from(["gpt-6-luna".to_string()]);
        let both = HashSet::from(["gpt-6-sol".to_string(), "gpt-6-luna".to_string()]);
        assert_eq!(
            ModelRegistry::new_with_codex_catalog(&config, Some(&only_luna)).default_model_id(),
            "gpt-6.2-sol"
        );
        assert_eq!(
            ModelRegistry::new_with_codex_catalog(&config, Some(&both)).default_model_id(),
            "gpt-6.2-sol"
        );
    }

    #[test]
    fn gpt6_sol_precedes_older_openai_models_for_mid_tier_selection() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        let catalog = HashSet::from(["gpt-6-sol".to_string()]);
        let registry = ModelRegistry::new_with_codex_catalog(&config, Some(&catalog));
        let (model, _) = registry.get_mid_tier_model().unwrap();
        assert_eq!(model, "gpt-6-sol");
    }

    #[test]
    fn test_no_api_keys_no_models() {
        let config = LlmConfig::default();
        let registry = ModelRegistry::new(&config);
        // Without PHOENIX_ENABLE_MOCK_MODEL=1, no models are available
        assert!(registry.available_models().is_empty());
    }

    #[test]
    fn test_anthropic_key_only_anthropic_and_mock_models() {
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        let models = registry.available_models();
        assert!(!models.is_empty());

        // All models should be Anthropic or mock
        for model_id in &models {
            assert!(
                model_id.contains("claude") || model_id == "mock",
                "Expected claude or mock model, got {model_id}"
            );
        }
    }

    #[test]
    fn test_parse_request_tags_basic() {
        let tags = parse_request_tags("foo=bar,baz=qux");
        assert_eq!(tags.get("foo"), Some(&"bar".to_string()));
        assert_eq!(tags.get("baz"), Some(&"qux".to_string()));
        assert_eq!(tags.len(), 2);
    }

    #[test]
    fn test_parse_request_tags_whitespace_trimmed() {
        let tags = parse_request_tags("  foo = bar ,  baz=qux  ");
        assert_eq!(tags.get("foo"), Some(&"bar".to_string()));
        assert_eq!(tags.get("baz"), Some(&"qux".to_string()));
    }

    #[test]
    fn test_parse_request_tags_empty_input() {
        assert!(parse_request_tags("").is_empty());
        assert!(parse_request_tags("   ").is_empty());
        assert!(parse_request_tags(",,,").is_empty());
    }

    #[test]
    fn test_parse_request_tags_skips_malformed() {
        // missing '=' -> skipped; empty key -> skipped; empty value -> kept (intentional, "tag=" is a valid clear-flag idiom)
        let tags = parse_request_tags("nokey,=onlyval,foo=,bar=baz");
        assert_eq!(tags.get("foo"), Some(&String::new()));
        assert_eq!(tags.get("bar"), Some(&"baz".to_string()));
        assert_eq!(tags.len(), 2);
    }

    #[test]
    fn test_parse_request_tags_value_with_equals() {
        // split_once on first '=' lets values contain '='
        let tags = parse_request_tags("query=a=b=c");
        assert_eq!(tags.get("query"), Some(&"a=b=c".to_string()));
    }

    fn external_gateway_model() -> super::super::ModelSpec {
        parse_external_models(
            r#"[{"id":"gateway-provider/example-org/Chat-Model","backend":"anthropic","description":"Gateway-hosted chat model POC","context_window":262000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false}]"#,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
    }

    #[test]
    fn configured_anthropic_model_registers_and_can_be_default() {
        let model = external_gateway_model();
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            default_model: Some(model.id.clone()),
            external_models: vec![model],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        assert!(registry
            .get("gateway-provider/example-org/Chat-Model")
            .is_some());
        assert_eq!(
            registry.default_model_id(),
            "gateway-provider/example-org/Chat-Model"
        );
        assert_eq!(
            registry.context_window("gateway-provider/example-org/Chat-Model"),
            262_000
        );
    }

    #[test]
    fn configured_model_appears_in_model_info() {
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            external_models: vec![external_gateway_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        let info = registry
            .available_model_info()
            .into_iter()
            .find(|model| model.id == "gateway-provider/example-org/Chat-Model")
            .expect("external model should be included in /api/models data");

        assert_eq!(info.provider, "Anthropic");
        assert_eq!(info.context_window, 262_000);
        assert!(!info.recommended);
    }

    #[test]
    fn discovery_matcher_allows_configured_model_id_and_backend_prefix() {
        let model = external_gateway_model();
        let discovered = DiscoveredModels {
            anthropic_listed: true,
            anthropic: HashSet::from([
                "anthropic/gateway-provider/example-org/Chat-Model".to_string()
            ]),
            openai_responses_listed: false,
            openai_responses: HashSet::new(),
            openai_chat_completions_listed: false,
            openai_chat_completions: HashSet::new(),
        };

        assert!(ModelRegistry::spec_matches_discovered_model(
            &model,
            &discovered,
            &LlmConfig::default()
        ));
    }

    #[test]
    fn discovery_matcher_uses_resolved_request_name_on_matching_backend() {
        let model = all_models()
            .into_iter()
            .find(|model| model.id == "claude-sonnet-5")
            .unwrap();
        let config = LlmConfig {
            request_models: RequestModelOverrides::parse(
                r#"{"anthropic":{"claude-sonnet-5":"gateway/sonnet-alias"}}"#,
                &all_models(),
            )
            .unwrap(),
            ..Default::default()
        };
        let mut discovered = DiscoveredModels {
            anthropic_listed: true,
            anthropic: HashSet::from(["gateway/sonnet-alias".to_owned()]),
            openai_responses_listed: true,
            openai_responses: HashSet::new(),
            openai_chat_completions_listed: false,
            openai_chat_completions: HashSet::new(),
        };
        assert!(ModelRegistry::spec_matches_discovered_model(
            &model,
            &discovered,
            &config
        ));
        discovered.anthropic.clear();
        discovered
            .openai_responses
            .insert("gateway/sonnet-alias".to_owned());
        assert!(!ModelRegistry::spec_matches_discovered_model(
            &model,
            &discovered,
            &config
        ));
    }

    #[test]
    fn discovery_matcher_allows_openai_prefixed_wire_name() {
        let model = all_models()
            .into_iter()
            .find(|model| model.id == "gpt-5.6-sol")
            .expect("gpt-5.6-sol built-in model exists");
        let discovered = DiscoveredModels {
            anthropic_listed: false,
            anthropic: HashSet::new(),
            openai_responses_listed: true,
            openai_responses: HashSet::from(["openai/gpt-5.6-sol".to_string()]),
            openai_chat_completions_listed: false,
            openai_chat_completions: HashSet::new(),
        };

        assert!(ModelRegistry::spec_matches_discovered_model(
            &model,
            &discovered,
            &LlmConfig::default()
        ));
    }

    #[test]
    fn pruned_builtins_cannot_be_reintroduced_by_discovery() {
        let configured = ModelRegistry::model_specs(&LlmConfig::default());
        let discovered = DiscoveredModels {
            anthropic_listed: false,
            anthropic: HashSet::new(),
            openai_responses_listed: true,
            openai_responses: HashSet::from([
                "gpt-5.4-mini".to_string(),
                "gpt-5.4".to_string(),
                "gpt-5.5".to_string(),
            ]),
            openai_chat_completions_listed: false,
            openai_chat_completions: HashSet::new(),
        };

        assert!(configured
            .iter()
            .all(|spec| !discovered.ids_for_backend(spec.backend).contains(&spec.id)));
        assert!(ModelRegistry::discovery_fallback_backends(
            &configured,
            &discovered,
            &LlmConfig::default()
        )
        .contains(&ModelBackend::OpenAIResponses));
        for retired in ["gpt-5.4-mini", "gpt-5.4", "gpt-5.5"] {
            assert!(configured.iter().all(|spec| spec.id != retired));
        }
    }

    #[test]
    fn discovery_matcher_strips_a_leading_models_segment_from_listed_ids() {
        let model = all_models()
            .into_iter()
            .find(|model| model.id == "google/gemini-4-neon")
            .unwrap();
        let mut discovered = DiscoveredModels {
            anthropic_listed: false,
            anthropic: HashSet::new(),
            openai_responses_listed: false,
            openai_responses: HashSet::new(),
            openai_chat_completions_listed: true,
            openai_chat_completions: HashSet::from(["models/google/gemini-4-neon".to_owned()]),
        };
        assert!(ModelRegistry::spec_matches_discovered_model(
            &model,
            &discovered,
            &LlmConfig::default()
        ));
        discovered.openai_chat_completions = HashSet::from(["models/gemini-4-carbon".to_owned()]);
        assert!(!ModelRegistry::spec_matches_discovered_model(
            &model,
            &discovered,
            &LlmConfig::default()
        ));
    }

    #[test]
    fn discovery_matcher_does_not_cross_backend_boundaries() {
        let model = external_gateway_model();
        let discovered = DiscoveredModels {
            anthropic_listed: true,
            anthropic: HashSet::new(),
            openai_responses_listed: true,
            openai_responses: HashSet::from(
                ["gateway-provider/example-org/Chat-Model".to_string()],
            ),
            openai_chat_completions_listed: false,
            openai_chat_completions: HashSet::new(),
        };

        assert!(!ModelRegistry::spec_matches_discovered_model(
            &model,
            &discovered,
            &LlmConfig::default()
        ));
    }

    #[test]
    fn discovery_fallback_is_backend_specific() {
        let specs = vec![external_gateway_model(), external_openai_model()];
        let discovered = DiscoveredModels {
            anthropic_listed: true,
            anthropic: HashSet::from(["unmatched-anthropic".to_string()]),
            openai_responses_listed: true,
            openai_responses: HashSet::from(["openai-compatible/custom".to_string()]),
            openai_chat_completions_listed: true,
            openai_chat_completions: HashSet::from([
                "gateway-provider/example-org/Code-Model".to_string()
            ]),
        };

        let fallback =
            ModelRegistry::discovery_fallback_backends(&specs, &discovered, &LlmConfig::default());

        assert!(fallback.contains(&ModelBackend::Anthropic));
        assert!(!fallback.contains(&ModelBackend::OpenAIResponses));
    }

    #[test]
    fn provider_display_name_uses_external_model_metadata_even_when_unregistered() {
        let registry = ModelRegistry::new(&LlmConfig {
            external_models: vec![external_gateway_model()],
            ..Default::default()
        });

        assert_eq!(
            registry.provider_display_name("gateway-provider/example-org/Chat-Model"),
            "Anthropic"
        );
        assert_eq!(registry.provider_display_name("unknown-model"), "Unknown");
        assert_eq!(
            registry.provider_display_name("claude-retired-1"),
            "Anthropic"
        );
        assert_eq!(registry.provider_display_name("gpt-retired-1"), "OpenAI");
    }

    #[test]
    fn duplicate_configured_model_does_not_override_builtin_registration() {
        let duplicate = parse_external_models(
            r#"[{"id":"claude-sonnet-4-6","api_name":"other-wire-name","backend":"anthropic","description":"Override attempt","context_window":123,"max_output_tokens":64,"recommended":false,"supports_tool_search":false}]"#,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            external_models: vec![duplicate],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        assert_eq!(registry.context_window("claude-sonnet-4-6"), 1_000_000);
    }

    #[test]
    fn test_default_model_selection() {
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        assert_eq!(registry.default_model_id(), "claude-sonnet-5");
    }

    #[test]
    fn product_default_prefers_gpt_62_sol_without_overriding_explicit_defaults() {
        let mut config = LlmConfig {
            anthropic_api_key: Some("test-key".into()),
            openai_api_key: Some("test-key".into()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert_eq!(registry.default_model_id(), "gpt-6.2-sol");
        assert_eq!(
            registry.effective_effort("gpt-6.2-sol", None),
            phoenix_core::domain::llm_types::EffectiveEffort::native_unknown()
        );
        assert_eq!(
            registry.effective_effort("gpt-6.2-sol", Some(ModelEffort::High)),
            phoenix_core::domain::llm_types::EffectiveEffort::explicit(ModelEffort::High)
        );

        config.default_model = Some("claude-opus-4-6".into());
        assert_eq!(
            ModelRegistry::new(&config).default_model_id(),
            "claude-opus-4-6"
        );
    }

    #[test]
    fn test_custom_default_model() {
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            default_model: Some("claude-opus-4-6".to_string()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        assert_eq!(registry.default_model_id(), "claude-opus-4-6");
    }

    #[tokio::test]
    async fn test_static_credential() {
        let cred = StaticCredential::new("test-key");
        assert_eq!(cred.get().await, Some("test-key".to_string()));
    }

    #[tokio::test]
    async fn discovery_config_does_not_start_idle_credential_helper() {
        let helper =
            crate::CredentialHelper::new("echo test-token".to_string(), Duration::from_hours(1));
        let config = LlmConfig {
            credential_helper: Some(helper.clone()),
            anthropic_base_url: Some("https://proxy.example/v1/messages".to_string()),
            ..Default::default()
        };

        assert!(ModelRegistry::build_discovery_config(&config)
            .await
            .is_none());
        assert_eq!(
            helper.credential_status().await,
            crate::CredentialStatus::Idle
        );
    }

    #[tokio::test]
    async fn discovery_config_uses_cached_credential_helper_token() {
        let helper =
            crate::CredentialHelper::new("echo test-token".to_string(), Duration::from_hours(1));
        assert!(helper.get().await.is_none());
        helper.wait_for_settlement().await;
        let config = LlmConfig {
            credential_helper: Some(helper),
            anthropic_base_url: Some("https://proxy.example/v1/messages".to_string()),
            ..Default::default()
        };

        let discovery = ModelRegistry::build_discovery_config(&config)
            .await
            .expect("cached helper token should produce discovery config");

        assert_eq!(
            discovery.anthropic_auth_headers,
            vec![("x-api-key".to_string(), "test-token".to_string())]
        );
        assert_eq!(
            discovery.anthropic_models_url.as_deref(),
            Some("https://proxy.example/v1/models")
        );
    }

    #[tokio::test]
    async fn discovery_config_uses_static_provider_keys() {
        let config = LlmConfig {
            anthropic_api_key: Some("anthropic-key".to_string()),
            openai_api_key: Some("openai-key".to_string()),
            anthropic_base_url: Some("https://proxy.example/v1/messages".to_string()),
            openai_responses_base_url: Some("https://proxy.example/v1/responses".to_string()),
            ..Default::default()
        };

        let discovery = ModelRegistry::build_discovery_config(&config)
            .await
            .expect("static keys should produce discovery config");

        assert_eq!(
            discovery.anthropic_auth_headers,
            vec![("x-api-key".to_string(), "anthropic-key".to_string())]
        );
        assert_eq!(
            discovery.openai_responses_auth_headers,
            vec![("Authorization".to_string(), "Bearer openai-key".to_string())]
        );
    }

    #[tokio::test]
    async fn discovery_config_keeps_backend_with_available_credentials() {
        let config = LlmConfig {
            anthropic_base_url: Some("https://stale.example/v1/messages".to_string()),
            openai_api_key: Some("openai-key".to_string()),
            openai_responses_base_url: Some("https://proxy.example/v1/responses".to_string()),
            ..Default::default()
        };

        let discovery = ModelRegistry::build_discovery_config(&config)
            .await
            .expect("OpenAI credentials should keep OpenAI discovery enabled");

        assert!(discovery.anthropic_models_url.is_none());
        assert_eq!(
            discovery.openai_responses_models_url.as_deref(),
            Some("https://proxy.example/v1/models")
        );
    }

    #[tokio::test]
    async fn discovery_config_prefers_cached_helper_over_static_key() {
        let helper =
            crate::CredentialHelper::new("echo helper-token".to_string(), Duration::from_hours(1));
        assert!(helper.get().await.is_none());
        helper.wait_for_settlement().await;
        let config = LlmConfig {
            credential_helper: Some(helper),
            anthropic_api_key: Some("static-key".to_string()),
            anthropic_base_url: Some("https://proxy.example/v1/messages".to_string()),
            ..Default::default()
        };

        let discovery = ModelRegistry::build_discovery_config(&config)
            .await
            .expect("cached helper token should produce discovery config");

        assert_eq!(
            discovery.anthropic_auth_headers,
            vec![("x-api-key".to_string(), "helper-token".to_string())]
        );
    }

    #[tokio::test]
    async fn discovery_config_preserves_bearer_for_cached_helper_token() {
        let helper =
            crate::CredentialHelper::new("echo bearer-token".to_string(), Duration::from_hours(1));
        assert!(helper.get().await.is_none());
        helper.wait_for_settlement().await;
        let config = LlmConfig {
            credential_helper: Some(helper),
            auth_style: AuthStyle::PlainBearer,
            anthropic_base_url: Some("https://proxy.example/v1/messages".to_string()),
            ..Default::default()
        };

        let discovery = ModelRegistry::build_discovery_config(&config)
            .await
            .expect("cached helper token should produce discovery config");

        assert_eq!(
            discovery.anthropic_auth_headers,
            vec![(
                "Authorization".to_string(),
                "Bearer bearer-token".to_string()
            )]
        );
    }

    #[tokio::test]
    async fn discovery_config_preserves_bearer_for_static_anthropic_key() {
        let config = LlmConfig {
            anthropic_api_key: Some("bearer-token".to_string()),
            auth_style: AuthStyle::PlainBearer,
            anthropic_base_url: Some("https://proxy.example/v1/messages".to_string()),
            ..Default::default()
        };

        let discovery = ModelRegistry::build_discovery_config(&config)
            .await
            .expect("static bearer key should produce discovery config");

        assert_eq!(
            discovery.anthropic_auth_headers,
            vec![(
                "Authorization".to_string(),
                "Bearer bearer-token".to_string()
            )]
        );
    }

    #[test]
    fn test_credential_helper_enables_all_models() {
        // When credential_helper is set, all models become available
        let config = LlmConfig {
            credential_helper: Some(crate::CredentialHelper::new(
                "echo test-token".to_string(),
                Duration::from_hours(1),
            )),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(!registry.available_models().is_empty());
        assert!(registry.get("claude-sonnet-5").is_some());
        assert!(registry.get("claude-sonnet-4-6").is_some());
        assert!(registry.get("gpt-5.6-sol").is_some());
        assert!(registry.get("gpt-5.6-luna").is_some());
        assert!(registry.get("gpt-5.6-terra").is_some());
        for retired in ["gpt-5.4-mini", "gpt-5.4", "gpt-5.5"] {
            assert!(registry.get(retired).is_none());
        }
    }

    /// Helper: build a `CodexCredential` pointing at a freshly-written valid
    /// auth.json file so `try_create_model` can complete the codex branch.
    pub(super) fn fake_codex_credential(dir: &tempfile::TempDir) -> Arc<crate::CodexCredential> {
        let path = dir.path().join("auth.json");
        std::fs::write(
            &path,
            br#"{"auth_mode":"chatgpt","tokens":{"access_token":"x","refresh_token":"r","account_id":"acc-1"}}"#,
        )
        .unwrap();
        crate::CodexCredential::load(path).unwrap().0
    }

    #[test]
    fn missing_codex_account_withholds_startup_and_reload_bridge_services() {
        for account_id in [None, Some(""), Some(" \t\n")] {
            assert_unidentified_codex_account_withheld(account_id);
        }
    }

    fn assert_unidentified_codex_account_withheld(account_id: Option<&str>) {
        let dir = tempfile::tempdir().unwrap();
        let missing_path = dir.path().join("missing-account.json");
        std::fs::write(
            &missing_path,
            serde_json::to_vec(&serde_json::json!({
                "auth_mode": "chatgpt",
                "tokens": {"access_token": "x", "refresh_token": "r", "account_id": account_id},
            }))
            .unwrap(),
        )
        .unwrap();
        let missing = crate::CodexCredential::load(missing_path.clone()).unwrap();
        assert_eq!(missing.1.as_deref(), account_id);
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(Arc::clone(&missing.0)),
            openai_api_key: Some("test-key".into()),
            external_models: vec![external_openai_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(registry.get("gpt-6-astra").is_none());
        assert!(registry.get("openai-compatible/custom").is_some());
        let known = (fake_codex_credential(&dir), Some("acc-1".to_string()));
        registry.reload_codex_credential_snapshot(
            Some(dir.path().join("auth.json")),
            Some(&known),
            None,
        );
        let known_route = registry
            .get("gpt-6-astra")
            .unwrap()
            .continuation_route_key();
        registry.reload_codex_credential_snapshot(Some(missing_path), Some(&missing), None);
        assert!(registry.get("gpt-6-astra").is_none());
        assert!(registry.get("gpt-6.1-sol").is_none());
        assert!(registry.get("openai-compatible/custom").is_some());
        registry.reload_codex_credential_snapshot(
            Some(dir.path().join("auth.json")),
            Some(&known),
            None,
        );
        assert_eq!(
            registry
                .get("gpt-6-astra")
                .unwrap()
                .continuation_route_key(),
            known_route
        );
    }

    fn external_openai_model() -> super::super::ModelSpec {
        parse_external_models(
            r#"[{"id":"openai-compatible/custom","backend":"openai_responses","description":"OpenAI-compatible POC","context_window":128000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false}]"#,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
    }

    fn external_chat_completions_model() -> super::super::ModelSpec {
        parse_external_models(
            r#"[{"id":"gateway-provider/example-org/Code-Model","backend":"openai_chat_completions","description":"Code model via gateway","context_window":128000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false}]"#,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
    }

    #[test]
    fn execution_routes_follow_connections_not_display_families() {
        let dir = tempfile::tempdir().unwrap();
        let mut external = external_openai_model();
        external.family = "OpenAI".to_string();
        let registry = ModelRegistry::new(&LlmConfig {
            openai_api_key: Some("test-key".to_string()),
            openai_responses_base_url: Some("https://example.test/v1/responses".to_string()),
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            external_models: vec![external],
            ..Default::default()
        });
        assert_eq!(registry.provider_display_name("gpt-5.6-sol"), "OpenAI");
        assert_eq!(
            registry.provider_display_name("openai-compatible/custom"),
            "OpenAI"
        );
        assert_eq!(
            registry.connection_for_model("gpt-5.6-sol").as_deref(),
            Some("codex")
        );
        assert_eq!(
            registry
                .connection_for_model("openai-compatible/custom")
                .as_deref(),
            Some("openai_responses")
        );
        assert!(registry
            .validate_execution_route("gpt-5.6-sol", "openai_responses", None)
            .is_err());
        assert!(registry
            .validate_execution_route("gpt-5.6-sol", "codex", None)
            .is_ok());
        assert!(registry
            .get_execution_service("gpt-5.6-sol", "codex")
            .unwrap()
            .uses_codex_bridge());
        assert!(registry
            .get_execution_service("gpt-5.6-sol", "openai_responses")
            .is_none());
        assert!(!registry
            .get_execution_service("openai-compatible/custom", "openai_responses")
            .unwrap()
            .uses_codex_bridge());
    }

    #[test]
    fn execution_routes_codex_only_excludes_anthropic_and_checks_effort() {
        use phoenix_core::domain::llm_types::ModelEffort;
        let dir = tempfile::tempdir().unwrap();
        let registry = ModelRegistry::new(&LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        });
        let routes = registry.available_execution_routes();
        assert!(!routes.is_empty());
        assert!(routes.iter().all(|route| route.connection != "anthropic"));
        assert_eq!(registry.connection_for_model("claude-sonnet-4-6"), None);
        assert!(registry
            .validate_execution_route("gpt-5.6-sol", "codex", Some(ModelEffort::High))
            .is_ok());
        assert!(registry
            .validate_execution_route("gpt-5.6-sol", "codex", Some(ModelEffort::Minimal))
            .is_err());
        assert!(registry
            .validate_execution_route("opus", "anthropic", None)
            .is_err());
    }

    #[test]
    fn external_openai_model_bypasses_codex_bridge_when_direct_configured() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            openai_api_key: Some("test-openai-key".to_string()),
            openai_responses_base_url: Some("https://example.test/v1/responses".to_string()),
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            external_models: vec![external_openai_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        assert!(
            registry
                .get("gpt-5.6-sol")
                .expect("built-in OpenAI model should still use Codex")
                .uses_codex_bridge(),
            "built-in OpenAI models keep existing Codex routing"
        );
        assert!(
            !registry
                .get("openai-compatible/custom")
                .expect("external OpenAI-compatible model should register")
                .uses_codex_bridge(),
            "external OpenAI-compatible models must use explicit endpoint/auth config"
        );
    }

    #[test]
    fn cheap_model_for_external_parent_stays_on_external_model() {
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            external_models: vec![external_gateway_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        assert_eq!(
            registry.cheap_model_id_for_provider("gateway-provider/example-org/Chat-Model"),
            "gateway-provider/example-org/Chat-Model"
        );
    }

    /// With Codex auth enabled and a valid credential, built-in `OpenAI` models register
    /// via the codex branch (no need for `OPENAI_API_KEY`) and are distinct from
    /// Anthropic registration.
    #[test]
    fn test_codex_auth_registers_openai_models_without_api_key() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(
            registry.get("gpt-5.6-sol").is_some(),
            "OpenAI model should register via codex auth without OPENAI_API_KEY"
        );
        assert!(
            registry.get("claude-sonnet-4-6").is_some(),
            "Anthropic models unaffected by codex auth"
        );
    }

    /// With Codex auth enabled but credential load failed, `OpenAI` models must
    /// not silently fall through to `OPENAI_API_KEY` auth.
    #[test]
    fn test_codex_auth_refuses_silent_fallback_when_cred_missing() {
        let config = LlmConfig {
            openai_api_key: Some("a-real-key".to_string()),
            use_codex_auth: true,
            codex_credential: None, // load failed
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(
            registry.get("gpt-5.6-sol").is_none(),
            "OpenAI must not fall through to OPENAI_API_KEY when codex auth is enabled but credentials are absent"
        );
    }

    /// With Codex auth disabled (no bridge intent), `codex_credential` is
    /// ignored and standard `OpenAI` auth via `OPENAI_API_KEY` remains
    /// available. The bridge-intent flag — not mere credential presence —
    /// is what diverts traffic to the `ChatGPT` backend.
    #[test]
    fn test_codex_branch_is_gated_by_intent_flag_not_just_cred_presence() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            openai_api_key: Some("a-real-key".to_string()),
            use_codex_auth: false,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(
            registry.get("gpt-5.6-sol").is_some(),
            "OpenAI should register via OPENAI_API_KEY when bridge intent is off"
        );
    }

    /// A registry that booted with no Codex credential must register `OpenAI`
    /// bridge services after `reload_codex_credential_with` resolves to a valid
    /// auth file — no Phoenix restart required for the next `OpenAI` request to
    /// succeed.
    #[test]
    fn reload_registers_openai_after_first_login() {
        // Boot with no Codex creds.
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(
            registry.get("gpt-5.6-sol").is_none(),
            "no OpenAI bridge before reload"
        );
        assert_eq!(registry.current_codex_loaded_path(), None);
        assert!(registry.current_codex_credential().is_none());

        // Drop a fresh auth file, simulate the login handler's reload call.
        let dir = tempfile::tempdir().unwrap();
        let auth_path = dir.path().join("codex-auth.json");
        std::fs::write(
            &auth_path,
            br#"{"auth_mode":"chatgpt","tokens":{"access_token":"x","refresh_token":"r","account_id":"acc-1"}}"#,
        )
        .unwrap();

        let outcome = registry.reload_codex_credential_with(Some(auth_path.clone()));
        assert_eq!(outcome.previous_path, None);
        assert_eq!(outcome.current_path.as_deref(), Some(auth_path.as_path()));
        assert!(outcome.credential_loaded);

        assert_eq!(
            registry
                .current_codex_credential()
                .unwrap()
                .account_id()
                .as_deref(),
            Some("acc-1")
        );
        for id in [
            "gpt-5.6-sol",
            "gpt-6-astra",
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-6-luna",
        ] {
            assert!(
                registry.get(id).is_some(),
                "reload must register supported Codex built-in {id} without catalog discovery"
            );
        }
        assert!(
            registry.get("claude-sonnet-4-6").is_some(),
            "Anthropic models unaffected by reload"
        );
        assert_eq!(
            registry.current_codex_loaded_path().as_deref(),
            Some(auth_path.as_path())
        );
    }

    #[test]
    fn reload_treats_omitting_catalog_as_advisory_and_does_not_register_unknown_entries() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            use_codex_auth: true,
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        let credential = fake_codex_credential(&dir);
        let credential_with_account = (credential, Some("acc-1".to_string()));
        let catalog = HashSet::from(["provider-model-unknown-to-phoenix".to_string()]);

        let outcome = registry.reload_codex_credential_snapshot(
            Some(dir.path().join("auth.json")),
            Some(&credential_with_account),
            Some(&catalog),
        );

        assert!(outcome.credential_loaded);
        for id in [
            "gpt-6.2-astra",
            "gpt-6.2-sol",
            "gpt-6.1-terra",
            "gpt-6-astra",
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-6-luna",
        ] {
            assert!(
                registry.get(id).is_some(),
                "missing supported built-in {id}"
            );
        }
        assert!(registry.get("provider-model-unknown-to-phoenix").is_none());
        assert_eq!(
            registry
                .current_codex_credential()
                .expect("published credential")
                .account_id()
                .as_deref(),
            Some("acc-1")
        );
    }

    /// Account-switch case: registry booted with one auth file, user signs
    /// in to a different account; reload must swap to the new path
    /// atomically, leaving prior bridge services replaced.
    #[test]
    fn reload_swaps_active_auth_path_for_account_switch() {
        let dir1 = tempfile::tempdir().unwrap();
        let path1 = dir1.path().join("account-one.json");
        std::fs::write(
            &path1,
            br#"{"auth_mode":"chatgpt","tokens":{"access_token":"a","refresh_token":"r","account_id":"acc-old"}}"#,
        )
        .unwrap();
        let cred1 = crate::CodexCredential::load(path1.clone()).unwrap().0;
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(cred1),
            codex_credential_path: Some(path1.clone()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert_eq!(
            registry.current_codex_loaded_path().as_deref(),
            Some(path1.as_path())
        );

        let dir2 = tempfile::tempdir().unwrap();
        let path2 = dir2.path().join("phoenix.json");
        std::fs::write(
            &path2,
            br#"{"auth_mode":"chatgpt","tokens":{"access_token":"b","refresh_token":"r","account_id":"acc-new"}}"#,
        )
        .unwrap();

        let outcome = registry.reload_codex_credential_with(Some(path2.clone()));
        assert_eq!(outcome.previous_path.as_deref(), Some(path1.as_path()));
        assert_eq!(outcome.current_path.as_deref(), Some(path2.as_path()));
        assert_eq!(
            registry.current_codex_loaded_path().as_deref(),
            Some(path2.as_path())
        );
        assert!(registry.get("gpt-5.6-sol").is_some());
        assert_eq!(
            registry
                .current_codex_credential()
                .unwrap()
                .account_id()
                .as_deref(),
            Some("acc-new")
        );
    }

    #[tokio::test]
    async fn reload_replaces_a_revoked_credential_from_the_existing_auth_file() {
        let dir = tempfile::tempdir().unwrap();
        let auth_path = dir.path().join("auth.json");
        let access_token = "e30.eyJleHAiOjQxMDI0NDQ4MDB9.";
        std::fs::write(
            &auth_path,
            format!(
                r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{access_token}","refresh_token":"r","account_id":"acc-1"}}}}"#
            ),
        )
        .unwrap();
        let initial = crate::CodexCredential::load(auth_path.clone()).unwrap().0;
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(Arc::clone(&initial)),
            codex_credential_path: Some(auth_path.clone()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        initial.revoke().await;
        assert!(initial.get().await.is_none());

        let outcome = registry.reload_codex_credential_with(Some(auth_path));
        assert!(outcome.credential_loaded);
        let restored = registry.current_codex_credential().unwrap();
        assert!(!Arc::ptr_eq(&initial, &restored));
        assert_eq!(restored.get().await.as_deref(), Some(access_token));
    }

    /// Reload to None (e.g. file deleted) deregisters the `OpenAI` bridge.
    /// Future logout flow will rely on this contract.
    #[test]
    fn reload_to_none_deregisters_openai_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            codex_credential_path: Some(dir.path().join("auth.json")),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(registry.get("gpt-5.6-sol").is_some());

        let outcome = registry.reload_codex_credential_with(None);
        assert!(!outcome.credential_loaded);
        assert!(registry.current_codex_credential().is_none());
        assert!(
            registry.get("gpt-5.6-sol").is_none(),
            "OpenAI bridge must be removed when reload resolves to None"
        );
    }

    /// Load failure must NOT swap state. The prior bridge is preserved
    /// (so requests keep working) and `current_codex_loaded_path` keeps
    /// reflecting the actually-loaded path — so the preflight's
    /// `restart_required_after_login` predicate stays honest.
    #[test]
    fn reload_load_failure_preserves_prior_state() {
        let dir = tempfile::tempdir().unwrap();
        let initial_path = dir.path().join("auth.json");
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            codex_credential_path: Some(initial_path.clone()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(registry.get("gpt-5.6-sol").is_some());
        assert_eq!(
            registry.current_codex_loaded_path().as_deref(),
            Some(initial_path.as_path())
        );

        // Point reload at a path with a malformed auth file. Load must fail.
        let bad_dir = tempfile::tempdir().unwrap();
        let bad_path = bad_dir.path().join("malformed.json");
        std::fs::write(&bad_path, b"{ not even json").unwrap();
        let outcome = registry.reload_codex_credential_with(Some(bad_path));
        assert!(!outcome.credential_loaded);

        // Prior bridge still works; current path still points at the
        // originally-loaded file. A preflight read here would correctly
        // report restart_required iff initial_path doesn't equal the
        // login-write path — independent of this failed attempt.
        assert!(
            registry.get("gpt-5.6-sol").is_some(),
            "load failure must not deregister the working bridge"
        );
        assert_eq!(
            registry.current_codex_loaded_path().as_deref(),
            Some(initial_path.as_path()),
            "load failure must not advance current_codex_loaded_path"
        );
    }

    #[test]
    fn test_default_model_prefers_openai_over_mock() {
        let dir = tempfile::tempdir().unwrap();
        let config = LlmConfig {
            use_codex_auth: true,
            codex_credential: Some(fake_codex_credential(&dir)),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert_eq!(registry.default_model_id(), "gpt-6.2-sol");
    }

    /// `pick_default_model` must not pin to a configured `DEFAULT_MODEL` that
    /// isn't actually registered (e.g. DEFAULT_MODEL=gpt-5.6-sol with codex
    /// auth disabled and only an Anthropic key set).
    #[test]
    fn test_default_model_falls_back_when_configured_one_unavailable() {
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            default_model: Some("gpt-5.6-sol".to_string()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        // gpt-5.6-sol isn't registered (no OpenAI auth), so default must fall
        // back to a model that actually exists.
        assert_ne!(registry.default_model_id(), "gpt-5.6-sol");
        assert!(registry.get(&registry.default_model_id()).is_some());
    }

    #[test]
    fn test_model_info_metadata() {
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        let model_infos = registry.available_model_info();
        assert!(!model_infos.is_empty());

        // Check that all models have proper metadata
        for info in &model_infos {
            assert!(!info.id.is_empty());
            assert!(!info.provider.is_empty());
            assert!(!info.description.is_empty());
            assert!(info.context_window > 0);
        }

        let opus_55 = model_infos
            .iter()
            .find(|model| model.id == "claude-opus-5-5")
            .expect("Opus 5.5 must be available on direct Anthropic auth");
        assert_eq!(opus_55.context_window, 1_000_000);
        assert_eq!(
            opus_55.service_tier_capabilities,
            ServiceTierCapabilities::Supported
        );
        assert!(matches!(
            &opus_55.effort_capabilities,
            EffortCapabilities::Supported(capabilities)
                if capabilities.native_default() == NativeDefault::Known(ModelEffort::Medium)
        ));

        let sonnet_55 = model_infos
            .iter()
            .find(|model| model.id == "claude-sonnet-5-5")
            .expect("Sonnet 5.5 must be available on direct Anthropic auth");
        assert_eq!(sonnet_55.context_window, 1_000_000);
        assert_eq!(
            sonnet_55.service_tier_capabilities,
            ServiceTierCapabilities::Unsupported
        );
        assert!(matches!(
            &sonnet_55.effort_capabilities,
            EffortCapabilities::Supported(capabilities)
                if capabilities.native_default() == NativeDefault::Known(ModelEffort::High)
        ));

        // Check specific model
        let opus = model_infos
            .iter()
            .find(|m| m.id == "claude-opus-4-8")
            .unwrap();
        assert_eq!(opus.provider, "Anthropic");
        assert!(opus.description.contains("most capable"));
        assert_eq!(opus.context_window, 1_000_000);

        let sonnet_5 = model_infos
            .iter()
            .find(|m| m.id == "claude-sonnet-5")
            .unwrap();
        assert_eq!(sonnet_5.provider, "Anthropic");
        assert!(sonnet_5.recommended);
        assert_eq!(sonnet_5.context_window, 1_000_000);

        let sonnet_4_6 = model_infos
            .iter()
            .find(|m| m.id == "claude-sonnet-4-6")
            .unwrap();
        assert!(!sonnet_4_6.recommended);
        assert!(sonnet_4_6.description.contains("legacy"));

        let proxied = ModelRegistry::new(&LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            anthropic_base_url: Some("https://gateway.example/v1/messages".to_string()),
            ..Default::default()
        });
        let proxied_opus_55 = proxied
            .available_model_info()
            .into_iter()
            .find(|model| model.id == "claude-opus-5-5")
            .unwrap();
        assert_eq!(
            proxied_opus_55.service_tier_capabilities,
            ServiceTierCapabilities::Unsupported
        );
    }

    #[test]
    fn legacy_openai_base_url_does_not_cross_api_formats() {
        let chat = Some("https://gw.example/v1/chat/completions");
        assert_eq!(legacy_openai_base_url_for_responses(chat), None);
        assert_eq!(
            legacy_openai_base_url_for_chat(chat).as_deref(),
            Some("https://gw.example/v1/chat/completions")
        );

        let responses = Some("https://gw.example/v1/responses");
        assert_eq!(
            legacy_openai_base_url_for_responses(responses).as_deref(),
            Some("https://gw.example/v1/responses")
        );
        assert_eq!(legacy_openai_base_url_for_chat(responses), None);

        let ambiguous = Some("https://gw.example/openai");
        assert_eq!(
            legacy_openai_base_url_for_responses(ambiguous).as_deref(),
            Some("https://gw.example/openai")
        );
        assert_eq!(legacy_openai_base_url_for_chat(ambiguous), None);
    }

    #[test]
    fn legacy_chat_only_openai_base_url_suppresses_responses_models() {
        let config = LlmConfig {
            credential_helper: Some(crate::CredentialHelper::new(
                "echo gateway-token".to_string(),
                Duration::from_hours(1),
            )),
            openai_base_url: Some("https://gateway.example/v1/chat/completions".to_string()),
            openai_chat_completions_base_url: Some(
                "https://gateway.example/v1/chat/completions".to_string(),
            ),
            external_models: vec![external_chat_completions_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(registry.get("gpt-5.6-sol").is_none());
        assert!(registry
            .get("gateway-provider/example-org/Code-Model")
            .is_some());
    }

    #[test]
    fn explicit_chat_only_base_url_suppresses_responses_models() {
        let config = LlmConfig {
            openai_api_key: Some("gateway-token".to_string()),
            openai_chat_completions_base_url: Some(
                "https://gateway.example/v1/chat/completions".to_string(),
            ),
            external_models: vec![external_chat_completions_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(registry.get("gpt-5.6-sol").is_none());
        assert!(registry
            .get("gateway-provider/example-org/Code-Model")
            .is_some());
    }

    #[tokio::test]
    async fn chat_base_url_builds_backend_scoped_discovery() {
        let config = LlmConfig {
            openai_api_key: Some("gateway-token".to_string()),
            openai_chat_completions_base_url: Some(
                "https://gateway.example/v1/chat/completions".to_string(),
            ),
            ..Default::default()
        };

        let discovery = ModelRegistry::build_discovery_config(&config)
            .await
            .expect("chat endpoint should produce discovery config");

        assert!(discovery.openai_responses_models_url.is_none());
        assert_eq!(
            discovery.openai_chat_completions_models_url.as_deref(),
            Some("https://gateway.example/v1/models")
        );
        assert_eq!(
            discovery.openai_chat_completions_auth_headers,
            vec![(
                "Authorization".to_string(),
                "Bearer gateway-token".to_string()
            )]
        );
    }

    #[test]
    fn responses_specific_base_url_allows_switching_between_responses_and_chat_models() {
        let config = LlmConfig {
            credential_helper: Some(crate::CredentialHelper::new(
                "echo gateway-token".to_string(),
                Duration::from_hours(1),
            )),
            openai_responses_base_url: Some("https://gateway.example/v1/responses".to_string()),
            openai_chat_completions_base_url: Some(
                "https://gateway.example/v1/chat/completions".to_string(),
            ),
            external_models: vec![external_chat_completions_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);
        assert!(registry.get("gpt-5.6-sol").is_some());
        assert!(registry
            .get("gateway-provider/example-org/Code-Model")
            .is_some());
    }

    #[test]
    fn test_derive_models_url_from_messages() {
        assert_eq!(
            derive_models_url("https://ai-gateway.us1.ddbuild.io/v1/messages"),
            Some("https://ai-gateway.us1.ddbuild.io/v1/models".to_string())
        );
    }

    #[test]
    fn test_derive_models_url_from_responses() {
        assert_eq!(
            derive_models_url("https://ai-gateway.us1.ddbuild.io/v1/responses"),
            Some("https://ai-gateway.us1.ddbuild.io/v1/models".to_string())
        );
    }

    #[test]
    fn test_derive_models_url_from_chat_completions() {
        for endpoint in [
            "https://gateway.example/v1/chat/completions",
            "https://gateway.example/v1/chat/completions/",
        ] {
            assert_eq!(
                derive_models_url(endpoint),
                Some("https://gateway.example/v1/models".to_string())
            );
        }
    }

    #[test]
    fn test_derive_models_url_from_anthropic_api() {
        assert_eq!(
            derive_models_url("https://api.anthropic.com/v1/messages"),
            Some("https://api.anthropic.com/v1/models".to_string())
        );
    }

    #[test]
    fn test_derive_models_url_no_path_component() {
        assert_eq!(derive_models_url("https://host"), None);
        assert_eq!(derive_models_url("https://host?foo=bar"), None);
    }

    #[test]
    fn test_derive_models_url_no_slash() {
        assert_eq!(derive_models_url("noslash"), None);
    }

    #[test]
    fn test_derive_models_url_strips_query_string() {
        assert_eq!(
            derive_models_url("https://host/v1/messages?foo=bar"),
            Some("https://host/v1/models".to_string())
        );
    }

    fn external_google_model() -> super::super::ModelSpec {
        parse_external_models(
            r#"[{"id":"gateway/gemini-2.5-pro","backend":"openai_chat_completions","family":"Google","description":"Gemini 2.5 Pro via OpenAI-compatible gateway","context_window":1000000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false}]"#,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
    }

    #[test]
    fn model_info_provider_uses_family_for_google_chat_completions_model() {
        let config = LlmConfig {
            openai_api_key: Some("test-key".to_string()),
            external_models: vec![external_google_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        let info = registry
            .available_model_info()
            .into_iter()
            .find(|m| m.id == "gateway/gemini-2.5-pro")
            .expect("Google Chat Completions model should register and appear in model info");

        // Must show "Google" (family), not "OpenAI" (backend wire protocol)
        assert_eq!(info.provider, "Google");
    }

    #[test]
    fn provider_display_name_uses_family_for_registered_google_model() {
        let config = LlmConfig {
            openai_api_key: Some("test-key".to_string()),
            external_models: vec![external_google_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        assert_eq!(
            registry.provider_display_name("gateway/gemini-2.5-pro"),
            "Google"
        );
    }

    #[test]
    fn provider_display_name_uses_family_for_unregistered_external_model() {
        // External model in config but no credential — it won't register, but
        // provider_display_name should still consult the config specs.
        let registry = ModelRegistry::new(&LlmConfig {
            external_models: vec![external_google_model()],
            ..Default::default()
        });

        assert_eq!(
            registry.provider_display_name("gateway/gemini-2.5-pro"),
            "Google"
        );
    }

    #[test]
    fn model_info_max_output_tokens_populated_for_builtin_anthropic() {
        let config = LlmConfig {
            anthropic_api_key: Some("test-key".to_string()),
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        // The spec is stored in registry.specs; probe via context_window helper
        // to confirm the spec round-tripped. max_output_tokens is part of ModelSpec
        // returned by model_specs() — we verify it's nonzero via the registry's spec store.
        let specs = registry.specs.read().expect("lock");
        let haiku = specs
            .get("claude-haiku-4-5")
            .expect("haiku should be registered");
        assert!(
            haiku.output_token_limit() > 0,
            "claude-haiku-4-5 must have nonzero max_output_tokens"
        );
    }
    #[test]
    fn external_chat_completions_model_registers_with_openai_key() {
        // Chat Completions model should register when openai_api_key is present.
        let config = LlmConfig {
            openai_api_key: Some("test-key".to_string()),
            external_models: vec![external_google_model()],
            ..Default::default()
        };
        let registry = ModelRegistry::new(&config);

        assert!(
            registry.get("gateway/gemini-2.5-pro").is_some(),
            "Chat Completions external model should register with openai_api_key"
        );
    }
}
