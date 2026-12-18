//! Declared model access plans (`[access.<name>]`) and routing (`[routing]`).
//!
//! A plan is one authenticated, billable route to a set of catalog models. The
//! types here are the validated form of the user's TOML; parsing goes through
//! the `Raw*` serde types and [`validate_declared_access`], which checks every
//! reference against the merged model catalog.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::num::{NonZeroU32, NonZeroU64};
use std::ops::RangeInclusive;
use std::time::Duration;

use serde::Deserialize;

use crate::models::RequestModelName;
use crate::{anthropic, openai, AuthStyle, ModelBackend, ModelSource, ModelSpec};
use phoenix_core::builtin_models::RetiredModelId;

/// Default credential-helper cache lifetime, shared with `api_key_helper`.
pub const DEFAULT_HELPER_TTL_MS: u64 = 2 * 60 * 60 * 1000;

const MOCK_PLAN: &str = "mock";

/// `connectivity_probe.timeout_ms` when omitted.
pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 3_000;
/// Accepted `connectivity_probe.timeout_ms` values.
pub const PROBE_TIMEOUT_MS_RANGE: RangeInclusive<u64> = 100..=10_000;
/// Maximum `connectivity_probe.message` length in characters.
pub const PROBE_MESSAGE_MAX_CHARS: usize = 500;
const PROBE_STATUS_RANGE: RangeInclusive<u16> = 100..=599;

/// Access plan name: `^[a-z][a-z0-9_-]{0,63}$`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(transparent)]
pub struct AccessPlanName(String);

impl AccessPlanName {
    /// # Errors
    /// Returns a description of the violated naming rule.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut chars = raw.chars();
        let valid = raw.len() <= 64
            && chars.next().is_some_and(|first| first.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
        if valid {
            Ok(Self(raw.to_owned()))
        } else {
            Err(format!(
                "invalid access plan name '{}': expected a lowercase letter followed by up to 63 lowercase letters, digits, '_' or '-'",
                raw.chars().take(80).flat_map(char::escape_default).collect::<String>()
            ))
        }
    }

    /// The in-process mock plan, built from `PHOENIX_ENABLE_MOCK_MODEL`.
    #[must_use]
    pub fn mock() -> Self {
        Self(MOCK_PLAN.to_owned())
    }

    #[must_use]
    pub fn is_mock(&self) -> bool {
        self.0 == MOCK_PLAN
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for AccessPlanName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::borrow::Borrow<str> for AccessPlanName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AccessPlanName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for AccessPlanName {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// Wire protocol a plan endpoint speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Protocol {
    Anthropic,
    OpenAIResponses,
    OpenAIChatCompletions,
}

impl Protocol {
    pub const ALL: [Self; 3] = [
        Self::Anthropic,
        Self::OpenAIResponses,
        Self::OpenAIChatCompletions,
    ];

    /// `None` for the in-process mock backend, which no plan serves.
    #[must_use]
    pub const fn from_backend(backend: ModelBackend) -> Option<Self> {
        match backend {
            ModelBackend::Anthropic => Some(Self::Anthropic),
            ModelBackend::OpenAIResponses => Some(Self::OpenAIResponses),
            ModelBackend::OpenAIChatCompletions => Some(Self::OpenAIChatCompletions),
            ModelBackend::Mock => None,
        }
    }

    #[must_use]
    pub const fn backend(self) -> ModelBackend {
        match self {
            Self::Anthropic => ModelBackend::Anthropic,
            Self::OpenAIResponses => ModelBackend::OpenAIResponses,
            Self::OpenAIChatCompletions => ModelBackend::OpenAIChatCompletions,
        }
    }

    /// TOML key naming this protocol (`endpoints.<key>`, `add_prefix.<key>`).
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAIResponses => "openai_responses",
            Self::OpenAIChatCompletions => "openai_chat_completions",
        }
    }

    fn is_official_endpoint(self, url: &str) -> bool {
        match self {
            Self::Anthropic => anthropic::is_official_anthropic_route(Some(url)),
            Self::OpenAIResponses => openai::is_official_responses_route(Some(url)),
            Self::OpenAIChatCompletions => openai::is_official_chat_completions_route(Some(url)),
        }
    }
}

/// Which header carries a plan's credential.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthHeader {
    /// The protocol's native header: `x-api-key` for Anthropic,
    /// `Authorization: Bearer` for the `OpenAI` protocols.
    #[default]
    ApiKey,
    /// `Authorization: Bearer` for every protocol.
    Bearer,
}

impl From<AuthHeader> for AuthStyle {
    fn from(value: AuthHeader) -> Self {
        match value {
            AuthHeader::ApiKey => Self::ApiKey,
            AuthHeader::Bearer => Self::PlainBearer,
        }
    }
}

/// Credential of a plan that reaches a configured endpoint. No variant can
/// hold a secret value: the key comes from the environment or a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderAuth {
    Env {
        var: String,
        header: AuthHeader,
    },
    Helper {
        command: String,
        ttl_ms: NonZeroU64,
        header: AuthHeader,
    },
}

impl ProviderAuth {
    #[must_use]
    pub const fn header(&self) -> AuthHeader {
        match self {
            Self::Env { header, .. } | Self::Helper { header, .. } => *header,
        }
    }
}

/// `auth.kind` of a declared plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthKind {
    CodexOauth,
    Env,
    Helper,
}

/// Exact request URLs per protocol. A provider plan declares at least one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanEndpoints {
    anthropic: Option<String>,
    openai_responses: Option<String>,
    openai_chat_completions: Option<String>,
}

impl PlanEndpoints {
    #[must_use]
    pub fn get(&self, protocol: Protocol) -> Option<&str> {
        match protocol {
            Protocol::Anthropic => self.anthropic.as_deref(),
            Protocol::OpenAIResponses => self.openai_responses.as_deref(),
            Protocol::OpenAIChatCompletions => self.openai_chat_completions.as_deref(),
        }
    }

    /// Declared `(protocol, url)` pairs in [`Protocol::ALL`] order.
    pub fn iter(&self) -> impl Iterator<Item = (Protocol, &str)> {
        Protocol::ALL
            .into_iter()
            .filter_map(|protocol| self.get(protocol).map(|url| (protocol, url)))
    }

    fn slot(&mut self, protocol: Protocol) -> &mut Option<String> {
        match protocol {
            Protocol::Anthropic => &mut self.anthropic,
            Protocol::OpenAIResponses => &mut self.openai_responses,
            Protocol::OpenAIChatCompletions => &mut self.openai_chat_completions,
        }
    }
}

/// A prefix per protocol; the TOML string form sets every protocol.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrefixRule(BTreeMap<Protocol, String>);

impl PrefixRule {
    #[must_use]
    pub fn for_protocol(&self, protocol: Protocol) -> Option<&str> {
        self.0.get(&protocol).map(String::as_str)
    }
}

/// Request-name translation rules of a provider plan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameRules {
    strip_prefix: PrefixRule,
    add_prefix: PrefixRule,
    overrides: BTreeMap<String, String>,
}

impl NameRules {
    #[must_use]
    pub fn new(
        strip_prefix: PrefixRule,
        add_prefix: PrefixRule,
        overrides: BTreeMap<String, String>,
    ) -> Self {
        Self {
            strip_prefix,
            add_prefix,
            overrides,
        }
    }

    pub(crate) fn has_override(&self, model_id: &str) -> bool {
        self.overrides.contains_key(model_id)
    }

    /// Request spelling for `spec` on this plan. A Codex OAuth plan always
    /// uses the catalog spelling; otherwise an override wins; otherwise the
    /// catalog spelling has the strip prefix removed (when present) and the
    /// add prefix prepended (unless already present).
    #[must_use]
    pub fn request_name(&self, spec: &ModelSpec, is_codex_oauth: bool) -> RequestModelName {
        if is_codex_oauth {
            return spec.default_request_name.clone();
        }
        if let Some(name) = self.overrides.get(&spec.id) {
            return RequestModelName::from(name.as_str());
        }
        let Some(protocol) = Protocol::from_backend(spec.backend) else {
            return spec.default_request_name.clone();
        };
        let mut name = spec.default_request_name.as_str();
        if let Some(strip) = self.strip_prefix.for_protocol(protocol) {
            name = name.strip_prefix(strip).unwrap_or(name);
        }
        match self.add_prefix.for_protocol(protocol) {
            Some(add) if !name.starts_with(add) => RequestModelName::from(format!("{add}{name}")),
            _ => RequestModelName::from(name),
        }
    }
}

/// Model-ID patterns; `*` matches any run of characters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelFilter {
    /// `None` admits every model the plan has an endpoint for.
    include: Option<Vec<String>>,
    exclude: Vec<String>,
}

impl ModelFilter {
    #[must_use]
    pub fn allows(&self, model_id: &str) -> bool {
        self.include
            .as_ref()
            .is_none_or(|patterns| patterns.iter().any(|p| glob_matches(p, model_id)))
            && !self.exclude.iter().any(|p| glob_matches(p, model_id))
    }
}

/// `*` matches any (possibly empty) run of characters; everything else is literal.
#[must_use]
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some(index) = rest.find(part) else {
            return false;
        };
        rest = rest.get(index + part.len()..).unwrap_or_default();
    }
    rest.ends_with(last)
}

/// How a declared plan reaches its models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRoute {
    /// Phoenix's native Codex credential and the `ChatGPT` Codex backend;
    /// serves built-in `OpenAI` Responses models with their catalog spelling.
    CodexOauth,
    Provider(Box<ProviderRoute>),
}

/// A plan that sends traffic to the endpoints it declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRoute {
    auth: ProviderAuth,
    endpoints: PlanEndpoints,
    models_url: Option<String>,
    request_tags: BTreeMap<String, String>,
    names: NameRules,
}

impl ProviderRoute {
    #[must_use]
    pub const fn auth(&self) -> &ProviderAuth {
        &self.auth
    }

    #[must_use]
    pub const fn endpoints(&self) -> &PlanEndpoints {
        &self.endpoints
    }

    #[must_use]
    pub fn models_url(&self) -> Option<&str> {
        self.models_url.as_deref()
    }

    #[must_use]
    pub const fn request_tags(&self) -> &BTreeMap<String, String> {
        &self.request_tags
    }

    #[must_use]
    pub const fn names(&self) -> &NameRules {
        &self.names
    }
}

/// What a connectivity probe contacts. Holds no credential: URLs with
/// userinfo are rejected during validation.
#[derive(Clone, PartialEq, Eq)]
pub enum ProbeTarget {
    /// Bare `GET`; reachable on any response, or on a listed status.
    Http {
        url: reqwest::Url,
        expect_status: Option<BTreeSet<u16>>,
    },
    /// `host` is unbracketed, also for IPv6 literals.
    Tcp { host: String, port: u16 },
    /// Run with `sh -c`; exit 0 means reachable.
    Command { command: String },
}

impl ProbeTarget {
    /// `scheme://host[:port]`, `host:port`, or the word `command`. Never a
    /// URL path, query or command text.
    #[must_use]
    pub fn display_target(&self) -> String {
        match self {
            Self::Http { url, .. } => {
                let host = url.host_str().unwrap_or_default();
                match url.port() {
                    Some(port) => format!("{}://{host}:{port}", url.scheme()),
                    None => format!("{}://{host}", url.scheme()),
                }
            }
            Self::Tcp { host, port } if host.contains(':') => format!("[{host}]:{port}"),
            Self::Tcp { host, port } => format!("{host}:{port}"),
            Self::Command { .. } => "command".to_owned(),
        }
    }

    /// `http`, `tcp` or `command`.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Http { .. } => "http",
            Self::Tcp { .. } => "tcp",
            Self::Command { .. } => "command",
        }
    }
}

/// URL paths, queries and command text may carry tokens; Debug shows the
/// display target only.
impl std::fmt::Debug for ProbeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("ProbeTarget");
        debug
            .field("kind", &self.kind())
            .field("target", &self.display_target());
        if let Self::Http {
            expect_status: Some(statuses),
            ..
        } = self
        {
            debug.field("expect_status", statuses);
        }
        debug.finish_non_exhaustive()
    }
}

/// Validated `[access.<name>.connectivity_probe]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectivityProbe {
    target: ProbeTarget,
    timeout: Duration,
    message: Option<String>,
}

impl ConnectivityProbe {
    #[must_use]
    pub const fn target(&self) -> &ProbeTarget {
        &self.target
    }

    /// Bound on one whole check, within [`PROBE_TIMEOUT_MS_RANGE`].
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Trimmed, non-blank, at most [`PROBE_MESSAGE_MAX_CHARS`] characters.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

/// One validated `[access.<name>]` table.
#[derive(Clone, PartialEq, Eq)]
pub struct DeclaredPlan {
    name: AccessPlanName,
    route: PlanRoute,
    headers: BTreeMap<String, String>,
    filter: ModelFilter,
    max_output_caps: BTreeMap<String, NonZeroU32>,
    connectivity_probe: Option<ConnectivityProbe>,
}

/// Header values can carry organisation tokens; Debug shows names only.
impl std::fmt::Debug for DeclaredPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeclaredPlan")
            .field("name", &self.name)
            .field("auth_kind", &self.auth_kind())
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("filter", &self.filter)
            .field("max_output_caps", &self.max_output_caps)
            .field("connectivity_probe", &self.connectivity_probe)
            .finish_non_exhaustive()
    }
}

impl DeclaredPlan {
    #[must_use]
    pub const fn name(&self) -> &AccessPlanName {
        &self.name
    }

    #[must_use]
    pub const fn route(&self) -> &PlanRoute {
        &self.route
    }

    #[must_use]
    pub const fn auth_kind(&self) -> AuthKind {
        match &self.route {
            PlanRoute::CodexOauth => AuthKind::CodexOauth,
            PlanRoute::Provider(route) => match route.auth {
                ProviderAuth::Env { .. } => AuthKind::Env,
                ProviderAuth::Helper { .. } => AuthKind::Helper,
            },
        }
    }

    #[must_use]
    pub const fn is_codex_oauth(&self) -> bool {
        matches!(self.route, PlanRoute::CodexOauth)
    }

    #[must_use]
    pub const fn headers(&self) -> &BTreeMap<String, String> {
        &self.headers
    }

    #[must_use]
    pub const fn filter(&self) -> &ModelFilter {
        &self.filter
    }

    #[must_use]
    pub const fn max_output_caps(&self) -> &BTreeMap<String, NonZeroU32> {
        &self.max_output_caps
    }

    #[must_use]
    pub const fn connectivity_probe(&self) -> Option<&ConnectivityProbe> {
        self.connectivity_probe.as_ref()
    }

    /// Whether the plan can reach `spec` at all: an endpoint for its protocol
    /// (Codex OAuth: built-in `OpenAI` Responses models) and the include /
    /// exclude filter. Listing is not considered.
    #[must_use]
    pub fn statically_serves(&self, spec: &ModelSpec) -> bool {
        let reachable = match &self.route {
            PlanRoute::CodexOauth => codex_serves(spec),
            PlanRoute::Provider(route) => Protocol::from_backend(spec.backend)
                .is_some_and(|protocol| route.endpoints.get(protocol).is_some()),
        };
        reachable && self.filter.allows(&spec.id)
    }

    #[must_use]
    pub fn request_name(&self, spec: &ModelSpec) -> RequestModelName {
        match &self.route {
            PlanRoute::CodexOauth => NameRules::default().request_name(spec, true),
            PlanRoute::Provider(route) => route.names.request_name(spec, false),
        }
    }

    /// `min(catalog max, plan cap)`.
    #[must_use]
    pub fn output_token_limit(&self, spec: &ModelSpec) -> u32 {
        let catalog = spec.output_token_limit();
        self.max_output_caps
            .get(&spec.id)
            .map_or(catalog, |cap| catalog.min(cap.get()))
    }
}

fn codex_serves(spec: &ModelSpec) -> bool {
    spec.backend == ModelBackend::OpenAIResponses && spec.source == ModelSource::BuiltIn
}

/// Validated `[routing]` with the declared plan set folded in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingPolicy {
    /// `routing.default` followed by unlisted declared plans in name order.
    default: Vec<AccessPlanName>,
    families: BTreeMap<String, Vec<AccessPlanName>>,
    models: BTreeMap<String, Vec<AccessPlanName>>,
    default_model: Option<String>,
}

impl RoutingPolicy {
    /// Plan order for a model: its `models` list, else its family's list,
    /// else empty; followed by the remaining plans in default order.
    #[must_use]
    pub fn order_for(&self, model_id: &str, family: &str) -> Vec<AccessPlanName> {
        let head = self
            .models
            .get(model_id)
            .or_else(|| self.families.get(family))
            .map_or(&[][..], Vec::as_slice);
        let mut order = head.to_vec();
        order.extend(
            self.default
                .iter()
                .filter(|plan| !head.contains(plan))
                .cloned(),
        );
        order
    }

    /// Full default order (listed, then unlisted declared plans by name).
    #[must_use]
    pub fn default_order(&self) -> &[AccessPlanName] {
        &self.default
    }

    #[must_use]
    pub fn default_model(&self) -> Option<&str> {
        self.default_model.as_deref()
    }
}

/// Declared access mode: the plans and their routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredAccess {
    plans: BTreeMap<AccessPlanName, DeclaredPlan>,
    routing: RoutingPolicy,
}

impl DeclaredAccess {
    #[must_use]
    pub const fn plans(&self) -> &BTreeMap<AccessPlanName, DeclaredPlan> {
        &self.plans
    }

    #[must_use]
    pub fn plan(&self, name: &str) -> Option<&DeclaredPlan> {
        self.plans.get(name)
    }

    #[must_use]
    pub const fn routing(&self) -> &RoutingPolicy {
        &self.routing
    }

    /// Whether `connection` names a declared plan or the mock plan.
    #[must_use]
    pub fn accepts_connection(&self, connection: &str) -> bool {
        connection == MOCK_PLAN || self.plan(connection).is_some()
    }
}

// ---------------------------------------------------------------------------
// TOML shapes
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawPlan {
    auth: RawAuth,
    endpoints: Option<RawEndpoints>,
    models_url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    request_tags: Option<BTreeMap<String, String>>,
    names: Option<RawNames>,
    include: Option<Vec<String>>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    max_output_caps: BTreeMap<String, u32>,
    connectivity_probe: Option<RawProbe>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RawProbe {
    Http {
        url: String,
        expect_status: Option<Vec<u16>>,
        timeout_ms: Option<u64>,
        message: Option<String>,
    },
    Tcp {
        address: String,
        timeout_ms: Option<u64>,
        message: Option<String>,
    },
    Command {
        command: String,
        timeout_ms: Option<u64>,
        message: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RawAuth {
    CodexOauth {},
    Env {
        var: String,
        #[serde(default)]
        header: AuthHeader,
    },
    Helper {
        command: String,
        ttl_ms: Option<u64>,
        #[serde(default)]
        header: AuthHeader,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEndpoints {
    anthropic: Option<String>,
    openai_responses: Option<String>,
    openai_chat_completions: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNames {
    strip_prefix: Option<RawPrefix>,
    add_prefix: Option<RawPrefix>,
    #[serde(default)]
    overrides: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawPrefix {
    All(String),
    PerProtocol(RawEndpoints),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawRouting {
    #[serde(default)]
    default: Vec<String>,
    #[serde(default)]
    families: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    models: BTreeMap<String, Vec<String>>,
    default_model: Option<String>,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn label(value: &str) -> String {
    value
        .chars()
        .take(80)
        .flat_map(char::escape_default)
        .collect()
}

fn nonblank(value: &str, path: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Err(format!("{path} must not be blank"))
    } else {
        Ok(trimmed.to_owned())
    }
}

fn find_model<'a>(catalog: &'a [ModelSpec], id: &str) -> Option<&'a ModelSpec> {
    catalog.iter().find(|spec| spec.id == id)
}

/// A retired built-in identifier that no configured model defines. Per-model
/// settings naming one are ignored with a warning rather than failing startup.
pub(crate) fn unconfigured_retired_model(
    catalog: &[ModelSpec],
    id: &str,
) -> Option<RetiredModelId> {
    if find_model(catalog, id).is_some() {
        return None;
    }
    RetiredModelId::from_id(id)
}

pub(crate) fn warn_ignored_retired_model(path: &str, retired: RetiredModelId) {
    tracing::warn!(
        field = path,
        model = retired.as_str(),
        replacement = retired.replacement().as_str(),
        "ignoring configuration for a retired built-in model; configure its replacement instead"
    );
}

fn validate_endpoints(raw: Option<RawEndpoints>, path: &str) -> Result<PlanEndpoints, String> {
    let mut endpoints = PlanEndpoints::default();
    let Some(raw) = raw else {
        return Ok(endpoints);
    };
    for (protocol, value) in [
        (Protocol::Anthropic, raw.anthropic),
        (Protocol::OpenAIResponses, raw.openai_responses),
        (Protocol::OpenAIChatCompletions, raw.openai_chat_completions),
    ] {
        if let Some(url) = value {
            let field = format!("{path}.endpoints.{}", protocol.key());
            let url = nonblank(&url, &field)?;
            crate::registry::warn_if_endpoint_url_has_no_path(&field, &url);
            *endpoints.slot(protocol) = Some(url);
        }
    }
    Ok(endpoints)
}

fn validate_prefix(raw: Option<RawPrefix>, path: &str) -> Result<PrefixRule, String> {
    let mut rule = BTreeMap::new();
    match raw {
        None => {}
        Some(RawPrefix::All(prefix)) => {
            let prefix = nonblank(&prefix, path)?;
            for protocol in Protocol::ALL {
                rule.insert(protocol, prefix.clone());
            }
        }
        Some(RawPrefix::PerProtocol(per)) => {
            for (protocol, value) in [
                (Protocol::Anthropic, per.anthropic),
                (Protocol::OpenAIResponses, per.openai_responses),
                (Protocol::OpenAIChatCompletions, per.openai_chat_completions),
            ] {
                if let Some(prefix) = value {
                    rule.insert(
                        protocol,
                        nonblank(&prefix, &format!("{path}.{}", protocol.key()))?,
                    );
                }
            }
        }
    }
    Ok(PrefixRule(rule))
}

fn validate_string_map(
    raw: BTreeMap<String, String>,
    path: &str,
    what: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (key, value) in raw {
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("{path}: {what} keys must not be blank"));
        }
        if out
            .insert(key.to_owned(), value.trim().to_owned())
            .is_some()
        {
            return Err(format!("{path}: duplicate {what} key '{}'", label(key)));
        }
    }
    Ok(out)
}

fn validate_patterns(
    patterns: Vec<String>,
    path: &str,
    catalog: &[ModelSpec],
) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let pattern = nonblank(&pattern, &format!("{path} entries"))?;
        if pattern.contains('*') {
            if !catalog.iter().any(|spec| glob_matches(&pattern, &spec.id)) {
                tracing::warn!(
                    field = path,
                    pattern = %pattern,
                    "access plan model pattern matches no catalog model"
                );
            }
        } else if let Some(retired) = unconfigured_retired_model(catalog, &pattern) {
            warn_ignored_retired_model(path, retired);
            continue;
        } else if find_model(catalog, &pattern).is_none() {
            return Err(format!("{path}: unknown model '{}'", label(&pattern)));
        }
        if out.contains(&pattern) {
            return Err(format!("{path}: duplicate entry '{}'", label(&pattern)));
        }
        out.push(pattern);
    }
    Ok(out)
}

fn validate_names(
    raw: Option<RawNames>,
    endpoints: &PlanEndpoints,
    path: &str,
    catalog: &[ModelSpec],
) -> Result<NameRules, String> {
    let Some(raw) = raw else {
        return Ok(NameRules::default());
    };
    let names_path = format!("{path}.names");
    let strip_prefix = validate_prefix(raw.strip_prefix, &format!("{names_path}.strip_prefix"))?;
    let add_prefix = validate_prefix(raw.add_prefix, &format!("{names_path}.add_prefix"))?;
    let overrides_path = format!("{names_path}.overrides");
    let mut overrides = BTreeMap::new();
    for (id, name) in raw.overrides {
        if let Some(retired) = unconfigured_retired_model(catalog, &id) {
            warn_ignored_retired_model(&overrides_path, retired);
            continue;
        }
        let spec = find_model(catalog, &id)
            .ok_or_else(|| format!("{overrides_path}: unknown model '{}'", label(&id)))?;
        let served = Protocol::from_backend(spec.backend)
            .is_some_and(|protocol| endpoints.get(protocol).is_some());
        if !served {
            return Err(format!(
                "{overrides_path}: model '{}' uses a protocol this plan has no endpoint for",
                label(&id)
            ));
        }
        let name = nonblank(&name, &format!("{overrides_path}.\"{}\"", label(&id)))?;
        overrides.insert(id, name);
    }
    Ok(NameRules {
        strip_prefix,
        add_prefix,
        overrides,
    })
}

fn validate_caps(
    raw: BTreeMap<String, u32>,
    path: &str,
    catalog: &[ModelSpec],
) -> Result<BTreeMap<String, NonZeroU32>, String> {
    let caps_path = format!("{path}.max_output_caps");
    let mut caps = BTreeMap::new();
    for (id, cap) in raw {
        if let Some(retired) = unconfigured_retired_model(catalog, &id) {
            warn_ignored_retired_model(&caps_path, retired);
            continue;
        }
        let spec = find_model(catalog, &id)
            .ok_or_else(|| format!("{caps_path}: unknown model '{}'", label(&id)))?;
        let cap = NonZeroU32::new(cap)
            .ok_or_else(|| format!("{caps_path}.\"{}\" must be greater than 0", label(&id)))?;
        if cap.get() > spec.output_token_limit() {
            return Err(format!(
                "{caps_path}.\"{}\" = {} exceeds the catalog max_output_tokens {}",
                label(&id),
                cap,
                spec.output_token_limit()
            ));
        }
        caps.insert(id, cap);
    }
    Ok(caps)
}

/// Header names that carry provider credentials and so never come from TOML.
const CREDENTIAL_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-api-key",
    "api-key",
    "x-goog-api-key",
];

fn validate_headers(
    raw: BTreeMap<String, String>,
    path: &str,
) -> Result<BTreeMap<String, String>, String> {
    let headers_path = format!("{path}.headers");
    let headers = validate_string_map(raw, &headers_path, "header")?;
    let mut seen = std::collections::HashSet::new();
    for name in headers.keys() {
        if reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(format!(
                "{headers_path}: '{}' is not a valid header name",
                label(name)
            ));
        }
        let lower = name.to_ascii_lowercase();
        if CREDENTIAL_HEADERS.contains(&lower.as_str()) {
            return Err(format!(
                "{headers_path}: '{}' carries a credential; use the plan's auth instead",
                label(name)
            ));
        }
        if !seen.insert(lower) {
            return Err(format!(
                "{headers_path}: '{}' is set more than once (header names ignore case)",
                label(name)
            ));
        }
    }
    Ok(headers)
}

/// `None` for `codex_oauth`, which has no provider credential.
fn validate_provider_auth(raw: RawAuth, path: &str) -> Result<Option<ProviderAuth>, String> {
    match raw {
        RawAuth::CodexOauth {} => Ok(None),
        RawAuth::Env { var, header } => Ok(Some(ProviderAuth::Env {
            var: nonblank(&var, &format!("{path}.auth.var"))?,
            header,
        })),
        RawAuth::Helper {
            command,
            ttl_ms,
            header,
        } => Ok(Some(ProviderAuth::Helper {
            command: nonblank(&command, &format!("{path}.auth.command"))?,
            ttl_ms: NonZeroU64::new(ttl_ms.unwrap_or(DEFAULT_HELPER_TTL_MS))
                .ok_or_else(|| format!("{path}.auth.ttl_ms must be greater than 0"))?,
            header,
        })),
    }
}

fn validate_probe_url(raw: &str, path: &str) -> Result<reqwest::Url, String> {
    let field = format!("{path}.url");
    let trimmed = nonblank(raw, &field)?;
    let url = reqwest::Url::parse(&trimmed)
        .map_err(|error| format!("{field} is not a valid URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{field} must use http or https"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(format!("{field} must include a host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "{field} must not contain user:password@; a connectivity probe carries no credential"
        ));
    }
    Ok(url)
}

fn validate_expect_status(raw: Vec<u16>, path: &str) -> Result<BTreeSet<u16>, String> {
    let field = format!("{path}.expect_status");
    if raw.is_empty() {
        return Err(format!(
            "{field} must not be empty; omit it to accept any HTTP response"
        ));
    }
    let mut statuses = BTreeSet::new();
    for status in raw {
        if !PROBE_STATUS_RANGE.contains(&status) {
            return Err(format!(
                "{field}: {status} is not an HTTP status (expected {}-{})",
                PROBE_STATUS_RANGE.start(),
                PROBE_STATUS_RANGE.end()
            ));
        }
        if !statuses.insert(status) {
            return Err(format!("{field}: duplicate status {status}"));
        }
    }
    Ok(statuses)
}

fn validate_probe_address(raw: &str, path: &str) -> Result<(String, u16), String> {
    let field = format!("{path}.address");
    let address = nonblank(raw, &field)?;
    let expected = || format!("{field} must be host:port or [ipv6]:port");
    if address.contains("://") || address.contains('/') || address.contains(char::is_whitespace) {
        return Err(format!(
            "{field} must be host:port or [ipv6]:port, without a scheme, path or spaces"
        ));
    }
    let (host, port) = if let Some(rest) = address.strip_prefix('[') {
        let (host, port) = rest.split_once("]:").ok_or_else(expected)?;
        host.parse::<std::net::Ipv6Addr>()
            .map_err(|_| format!("{field}: '{}' is not an IPv6 address", label(host)))?;
        (host, port)
    } else {
        let (host, port) = address.rsplit_once(':').ok_or_else(expected)?;
        if host.contains(':') {
            return Err(format!("{field}: write IPv6 addresses as [ipv6]:port"));
        }
        (host, port)
    };
    if host.trim().is_empty() {
        return Err(format!("{field}: host must not be blank"));
    }
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| format!("{field}: port must be a number from 1 to 65535"))?;
    Ok((host.to_owned(), port))
}

fn validate_probe(raw: RawProbe, plan_path: &str) -> Result<ConnectivityProbe, String> {
    let path = format!("{plan_path}.connectivity_probe");
    let (target, timeout_ms, message) = match raw {
        RawProbe::Http {
            url,
            expect_status,
            timeout_ms,
            message,
        } => (
            ProbeTarget::Http {
                url: validate_probe_url(&url, &path)?,
                expect_status: expect_status
                    .map(|raw| validate_expect_status(raw, &path))
                    .transpose()?,
            },
            timeout_ms,
            message,
        ),
        RawProbe::Tcp {
            address,
            timeout_ms,
            message,
        } => {
            let (host, port) = validate_probe_address(&address, &path)?;
            (ProbeTarget::Tcp { host, port }, timeout_ms, message)
        }
        RawProbe::Command {
            command,
            timeout_ms,
            message,
        } => (
            ProbeTarget::Command {
                command: nonblank(&command, &format!("{path}.command"))?,
            },
            timeout_ms,
            message,
        ),
    };
    let timeout_ms = timeout_ms.unwrap_or(DEFAULT_PROBE_TIMEOUT_MS);
    if !PROBE_TIMEOUT_MS_RANGE.contains(&timeout_ms) {
        return Err(format!(
            "{path}.timeout_ms must be between {} and {}",
            PROBE_TIMEOUT_MS_RANGE.start(),
            PROBE_TIMEOUT_MS_RANGE.end()
        ));
    }
    let message = message
        .map(|message| {
            let field = format!("{path}.message");
            let message = nonblank(&message, &field)?;
            if message.chars().count() > PROBE_MESSAGE_MAX_CHARS {
                return Err(format!(
                    "{field} must be at most {PROBE_MESSAGE_MAX_CHARS} characters"
                ));
            }
            Ok(message)
        })
        .transpose()?;
    Ok(ConnectivityProbe {
        target,
        timeout: Duration::from_millis(timeout_ms),
        message,
    })
}

fn validate_filter(
    include: Option<Vec<String>>,
    exclude: Vec<String>,
    path: &str,
    catalog: &[ModelSpec],
) -> Result<ModelFilter, String> {
    Ok(ModelFilter {
        include: include
            .map(|patterns| {
                if patterns.is_empty() {
                    return Err(format!(
                        "{path}.include must not be empty; omit it to serve every model the plan has an endpoint for"
                    ));
                }
                let include = validate_patterns(patterns, &format!("{path}.include"), catalog)?;
                if include.is_empty() {
                    tracing::warn!(
                        field = %format!("{path}.include"),
                        "include names only retired built-in models; this plan serves no models until it includes their replacements"
                    );
                }
                Ok(include)
            })
            .transpose()?,
        exclude: validate_patterns(exclude, &format!("{path}.exclude"), catalog)?,
    })
}

fn validate_plan(
    name: AccessPlanName,
    raw: RawPlan,
    catalog: &[ModelSpec],
) -> Result<DeclaredPlan, String> {
    let path = format!("access.{name}");
    let headers = validate_headers(raw.headers, &path)?;
    let filter = validate_filter(raw.include, raw.exclude, &path, catalog)?;
    let max_output_caps = validate_caps(raw.max_output_caps, &path, catalog)?;
    let connectivity_probe = raw
        .connectivity_probe
        .map(|probe| validate_probe(probe, &path))
        .transpose()?;
    let route = if let Some(auth) = validate_provider_auth(raw.auth, &path)? {
        let endpoints = validate_endpoints(raw.endpoints, &path)?;
        if endpoints.iter().next().is_none() {
            return Err(format!(
                "{path}.endpoints must declare at least one of anthropic, openai_responses, openai_chat_completions"
            ));
        }
        let models_url = raw
            .models_url
            .map(|url| {
                let field = format!("{path}.models_url");
                let url = nonblank(&url, &field)?;
                crate::registry::warn_if_endpoint_url_has_no_path(&field, &url);
                Ok::<_, String>(url)
            })
            .transpose()?;
        let request_tags = validate_string_map(
            raw.request_tags.unwrap_or_default(),
            &format!("{path}.request_tags"),
            "tag",
        )?;
        if !request_tags.is_empty() {
            if let Some((protocol, _)) = endpoints
                .iter()
                .find(|(protocol, url)| protocol.is_official_endpoint(url))
            {
                return Err(format!(
                    "{path}.request_tags: not allowed because endpoints.{} is an official provider URL, which rejects unknown request fields",
                    protocol.key()
                ));
            }
        }
        let names = validate_names(raw.names, &endpoints, &path, catalog)?;
        PlanRoute::Provider(Box::new(ProviderRoute {
            auth,
            endpoints,
            models_url,
            request_tags,
            names,
        }))
    } else {
        for (field, present) in [
            ("endpoints", raw.endpoints.is_some()),
            ("models_url", raw.models_url.is_some()),
            ("names", raw.names.is_some()),
            ("request_tags", raw.request_tags.is_some()),
        ] {
            if present {
                return Err(format!(
                    "{path}.{field} is not allowed with auth kind 'codex_oauth'"
                ));
            }
        }
        PlanRoute::CodexOauth
    };
    let plan = DeclaredPlan {
        name,
        route,
        headers,
        filter,
        max_output_caps,
        connectivity_probe,
    };
    if let Some(id) = plan
        .max_output_caps
        .keys()
        .find(|id| find_model(catalog, id).is_none_or(|spec| !plan.statically_serves(spec)))
    {
        return Err(format!(
            "{path}.max_output_caps: the plan does not serve model '{}'",
            label(id)
        ));
    }
    Ok(plan)
}

fn validate_plan_list(
    raw: Vec<String>,
    path: &str,
    plans: &BTreeMap<AccessPlanName, DeclaredPlan>,
) -> Result<Vec<AccessPlanName>, String> {
    let mut out: Vec<AccessPlanName> = Vec::with_capacity(raw.len());
    for entry in raw {
        let Some((name, _)) = plans.get_key_value(entry.as_str()) else {
            return Err(format!("{path}: unknown access plan '{}'", label(&entry)));
        };
        if out.contains(name) {
            return Err(format!("{path}: duplicate access plan '{name}'"));
        }
        out.push(name.clone());
    }
    Ok(out)
}

fn validate_routing(
    raw: Option<RawRouting>,
    plans: &BTreeMap<AccessPlanName, DeclaredPlan>,
    catalog: &[ModelSpec],
) -> Result<RoutingPolicy, String> {
    let raw = raw.unwrap_or(RawRouting {
        default: Vec::new(),
        families: BTreeMap::new(),
        models: BTreeMap::new(),
        default_model: None,
    });
    let mut default = validate_plan_list(raw.default, "routing.default", plans)?;
    let unlisted: Vec<AccessPlanName> = plans
        .keys()
        .filter(|name| !default.contains(name))
        .cloned()
        .collect();
    default.extend(unlisted);

    let known_families: BTreeSet<&str> = catalog.iter().map(|spec| spec.family.as_str()).collect();
    let mut families = BTreeMap::new();
    for (family, list) in raw.families {
        if !known_families.contains(family.as_str()) {
            return Err(format!(
                "routing.families: unknown family '{}'",
                label(&family)
            ));
        }
        let path = format!("routing.families.\"{}\"", label(&family));
        families.insert(family, validate_plan_list(list, &path, plans)?);
    }
    let mut models = BTreeMap::new();
    for (model, list) in raw.models {
        if let Some(retired) = unconfigured_retired_model(catalog, &model) {
            warn_ignored_retired_model("routing.models", retired);
            continue;
        }
        if find_model(catalog, &model).is_none() {
            return Err(format!("routing.models: unknown model '{}'", label(&model)));
        }
        let path = format!("routing.models.\"{}\"", label(&model));
        models.insert(model, validate_plan_list(list, &path, plans)?);
    }
    let default_model = raw
        .default_model
        .map(|model| {
            let model = nonblank(&model, "routing.default_model")?;
            if let Some(retired) = unconfigured_retired_model(catalog, &model) {
                tracing::warn!(
                    model = retired.as_str(),
                    replacement = retired.replacement().as_str(),
                    "routing.default_model names a retired built-in model; using its replacement"
                );
                return Ok(retired.replacement().as_str().to_owned());
            }
            if find_model(catalog, &model).is_none() {
                return Err(format!(
                    "routing.default_model: unknown model '{}'",
                    label(&model)
                ));
            }
            Ok(model)
        })
        .transpose()?;
    Ok(RoutingPolicy {
        default,
        families,
        models,
        default_model,
    })
}

/// Validate `[access]` and `[routing]` against the merged model catalog
/// (built-ins plus external models).
///
/// # Errors
/// Returns the first path-specific violation, e.g.
/// `access.gateway.names.overrides: unknown model 'x'`.
pub(crate) fn validate_declared_access(
    raw_plans: BTreeMap<String, RawPlan>,
    raw_routing: Option<RawRouting>,
    catalog: &[ModelSpec],
) -> Result<DeclaredAccess, String> {
    if raw_plans.is_empty() {
        return Err("access must declare at least one plan".to_owned());
    }
    let mut plans = BTreeMap::new();
    let mut codex_plan: Option<AccessPlanName> = None;
    for (raw_name, raw_plan) in raw_plans {
        let name = AccessPlanName::parse(&raw_name).map_err(|error| format!("access: {error}"))?;
        if name.is_mock() {
            return Err(
                "access.mock: 'mock' is reserved for the in-process mock model (PHOENIX_ENABLE_MOCK_MODEL)"
                    .to_owned(),
            );
        }
        let plan = validate_plan(name.clone(), raw_plan, catalog)?;
        if plan.is_codex_oauth() {
            if let Some(first) = &codex_plan {
                return Err(format!(
                    "access.{name}.auth: only one plan may use kind 'codex_oauth' (already used by '{first}')"
                ));
            }
            codex_plan = Some(name.clone());
        }
        plans.insert(name, plan);
    }
    let routing = validate_routing(raw_routing, &plans, catalog)?;
    Ok(DeclaredAccess { plans, routing })
}

// ---------------------------------------------------------------------------
// Mixing with legacy configuration
// ---------------------------------------------------------------------------

/// Legacy routing environment variables and the plan field replacing each.
pub const LEGACY_ENV_REPLACEMENTS: &[(&str, &str)] = &[
    (
        "LLM_API_KEY_HELPER",
        "access.<name>.auth = { kind = \"helper\", command = ... }",
    ),
    ("LLM_API_KEY_HELPER_TTL_MS", "access.<name>.auth.ttl_ms"),
    ("LLM_AUTH_HEADER", "access.<name>.auth.header"),
    ("LLM_CUSTOM_HEADERS", "access.<name>.headers"),
    ("LLM_REQUEST_TAGS", "access.<name>.request_tags"),
    ("ANTHROPIC_BASE_URL", "access.<name>.endpoints.anthropic"),
    (
        "OPENAI_BASE_URL",
        "access.<name>.endpoints.openai_responses or .openai_chat_completions",
    ),
    (
        "OPENAI_RESPONSES_BASE_URL",
        "access.<name>.endpoints.openai_responses",
    ),
    (
        "OPENAI_CHAT_COMPLETIONS_BASE_URL",
        "access.<name>.endpoints.openai_chat_completions",
    ),
    (
        "PHOENIX_LLM_REQUEST_MODELS",
        "access.<name>.names.overrides",
    ),
];

/// `[llm]` fields and the declared-mode field replacing each.
pub(crate) const LEGACY_LLM_REPLACEMENTS: &[(&str, &str)] = &[
    (
        "llm.api_key_helper",
        "access.<name>.auth = { kind = \"helper\", command = ... }",
    ),
    ("llm.api_key_helper_ttl_ms", "access.<name>.auth.ttl_ms"),
    ("llm.auth_header", "access.<name>.auth.header"),
    ("llm.default_model", "routing.default_model"),
    (
        "llm.anthropic_base_url",
        "access.<name>.endpoints.anthropic",
    ),
    (
        "llm.openai_base_url",
        "access.<name>.endpoints.openai_responses or .openai_chat_completions",
    ),
    (
        "llm.openai_responses_base_url",
        "access.<name>.endpoints.openai_responses",
    ),
    (
        "llm.openai_chat_completions_base_url",
        "access.<name>.endpoints.openai_chat_completions",
    ),
    ("llm.custom_headers", "access.<name>.headers"),
    ("llm.request_tags", "access.<name>.request_tags"),
    ("llm.request_models", "access.<name>.names.overrides"),
];

/// Non-empty legacy routing environment variables, in
/// [`LEGACY_ENV_REPLACEMENTS`] order. Any of them conflicts with `[access]`.
pub fn legacy_env_conflicts(env: impl Fn(&str) -> Option<String>) -> Vec<&'static str> {
    LEGACY_ENV_REPLACEMENTS
        .iter()
        .map(|(var, _)| *var)
        .filter(|var| env(var).is_some_and(|value| !value.trim().is_empty()))
        .collect()
}

fn replacement_lines(fields: &[&str], table: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|field| {
            let replacement = table
                .iter()
                .find(|(name, _)| name == field)
                .map_or("an access plan field", |(_, replacement)| replacement);
            format!("  {field} -> {replacement}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Startup error for legacy routing variables set alongside `[access]`.
#[must_use]
pub fn format_legacy_env_conflicts(vars: &[&str]) -> String {
    format!(
        "[access] is declared, so these legacy LLM environment variables must be unset:\n{}",
        replacement_lines(vars, LEGACY_ENV_REPLACEMENTS)
    )
}

/// Error for an `[llm]` table alongside `[access]`; `fields` are the `[llm]`
/// fields present (possibly none for an empty table).
pub(crate) fn format_llm_conflict(fields: &[&str]) -> String {
    let mut message =
        "[access] and [llm] cannot be combined; remove [llm] and move its settings into access plans"
            .to_owned();
    if !fields.is_empty() {
        message.push_str(":\n");
        message.push_str(&replacement_lines(fields, LEGACY_LLM_REPLACEMENTS));
    }
    message
}

/// Leading segment some listings put on every ID (Google's `OpenAI`-compatible
/// listing returns `models/<id>`); matching ignores it.
const LISTED_ID_PREFIX: &str = "models/";

/// Whether a model listing contains a route: the request name, the model ID,
/// `{protocol}/{id}`, `{protocol}/{request}`, or `{request prefix}/{id}`.
/// Listed IDs are compared after stripping a leading `models/`.
#[must_use]
pub fn listing_id_matches<S: std::hash::BuildHasher>(
    listed: &HashSet<String, S>,
    spec: &ModelSpec,
    request_name: &RequestModelName,
    backend: ModelBackend,
) -> bool {
    let request = request_name.as_str();
    let backend_provider = backend.header_value();
    let backend_prefixed_id = format!("{backend_provider}/{}", spec.id);
    let backend_prefixed_request = format!("{backend_provider}/{request}");
    let route_prefixed_id = request
        .split_once('/')
        .map(|(prefix, _)| format!("{prefix}/{}", spec.id));
    let candidates = [
        Some(spec.id.as_str()),
        Some(request),
        Some(backend_prefixed_id.as_str()),
        Some(backend_prefixed_request.as_str()),
        route_prefixed_id.as_deref(),
    ];
    for candidate in candidates.into_iter().flatten() {
        if listed.contains(candidate) || listed.contains(&format!("{LISTED_ID_PREFIX}{candidate}"))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod proptests;
#[cfg(test)]
mod tests;

/// Parse an `[access]`/`[routing]` TOML document against the built-in catalog.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn parse_declared_access_for_test(content: &str) -> Result<DeclaredAccess, String> {
    #[derive(Deserialize)]
    struct Doc {
        access: Option<BTreeMap<String, RawPlan>>,
        routing: Option<RawRouting>,
    }
    let doc: Doc = toml::from_str(content).map_err(|error| error.message().to_owned())?;
    validate_declared_access(
        doc.access.unwrap_or_default(),
        doc.routing,
        &crate::all_models(),
    )
}

/// Validate one probe table (`kind = ...` at the document root) as if it
/// belonged to plan `test`.
#[cfg(test)]
pub(crate) fn parse_probe_for_test(content: &str) -> Result<ConnectivityProbe, String> {
    let raw: RawProbe = toml::from_str(content).map_err(|error| error.message().to_owned())?;
    validate_probe(raw, "access.test")
}
