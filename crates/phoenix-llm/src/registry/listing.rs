//! Background per-plan model listing and the advertising rule.

use super::{derive_models_url, plan_headers, AuthStyle, ModelRegistry, PlanCredential, RouteMap};
use crate::access::{AccessPlanName, PlanRoute, Protocol};
use crate::models::RequestModelName;
use crate::{LlmConfig, ModelBackend};
use phoenix_time::{Duration, Instant};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Weak};

const LISTING_TIMEOUT: Duration = Duration::from_secs(10);
const LISTING_STALE_AFTER: Duration = Duration::from_secs(15 * 60);
const PENDING_POLL: Duration = Duration::from_secs(5);
const IDLE_POLL: Duration = Duration::from_secs(60);

/// In-memory listing state of one access plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingState {
    NotConfigured,
    Pending,
    Listed {
        ids: HashSet<String>,
        fetched_at: Instant,
    },
    Failed {
        last_good: Option<(HashSet<String>, Instant)>,
        error: String,
        at: Instant,
    },
}

impl ListingState {
    /// IDs that filter advertising, or `None` when the plan is unfiltered.
    fn effective_ids(&self) -> Option<&HashSet<String>> {
        match self {
            Self::Listed { ids, .. }
            | Self::Failed {
                last_good: Some((ids, _)),
                ..
            } => Some(ids),
            Self::NotConfigured
            | Self::Pending
            | Self::Failed {
                last_good: None, ..
            } => None,
        }
    }

    const fn status(&self) -> ListingStatus {
        match self {
            Self::NotConfigured => ListingStatus::NotConfigured,
            Self::Pending => ListingStatus::Pending,
            Self::Listed { .. } => ListingStatus::Listed,
            Self::Failed { .. } => ListingStatus::Failed,
        }
    }
}

/// Wire-facing summary of a plan's [`ListingState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ListingStatus {
    NotConfigured,
    Pending,
    Listed,
    Failed,
}

/// Where and how to fetch one plan's model listing.
#[derive(Clone)]
pub(super) struct ListingSource {
    url: String,
    /// Protocol whose header rules shape the auth header.
    header_backend: ModelBackend,
    helper: Option<Arc<crate::CredentialHelper>>,
    static_key: Option<String>,
    style: AuthStyle,
    /// Headers sent before the auth header (`provider`, `anthropic-version`).
    leading_headers: Vec<(String, String)>,
    /// Plan headers sent after the auth header.
    headers: Vec<(String, String)>,
}

impl ListingSource {
    /// Auth headers from an already-available credential; never starts a helper.
    async fn auth_headers(&self) -> Option<Vec<(String, String)>> {
        let helper_token = match self.helper.as_ref() {
            Some(helper) => helper.cached_credential().await,
            None => None,
        };
        let credential = helper_token
            .filter(|token| !token.is_empty())
            .or_else(|| self.static_key.clone().filter(|key| !key.is_empty()))?;
        let header = match (self.header_backend, self.style) {
            (ModelBackend::Anthropic, AuthStyle::ApiKey) => ("x-api-key".to_owned(), credential),
            (ModelBackend::Mock, _) => return None,
            _ => ("Authorization".to_owned(), format!("Bearer {credential}")),
        };
        Some(vec![header])
    }
}

pub(super) type ListingSources = BTreeMap<AccessPlanName, ListingSource>;
pub(super) type ListingStates = BTreeMap<AccessPlanName, ListingState>;

/// Listing sources for the plans that have routes in `routes`.
pub(super) fn listing_sources(config: &LlmConfig, routes: &RouteMap) -> ListingSources {
    let has_routes = |plan: &AccessPlanName| routes.keys().any(|id| &id.plan == plan);
    let mut out = ListingSources::new();
    if let Some(access) = config.access.as_ref() {
        for plan in access.plans().values() {
            let PlanRoute::Provider(route) = plan.route() else {
                continue;
            };
            let Some(url) = route.models_url() else {
                continue;
            };
            if !has_routes(plan.name()) {
                continue;
            }
            let endpoints = route.endpoints();
            let anthropic_only = endpoints.get(Protocol::Anthropic).is_some()
                && endpoints.get(Protocol::OpenAIResponses).is_none()
                && endpoints.get(Protocol::OpenAIChatCompletions).is_none();
            let header_backend = if anthropic_only {
                ModelBackend::Anthropic
            } else {
                ModelBackend::OpenAIChatCompletions
            };
            let (helper, static_key) = match config.plan_credentials.get(plan.name()) {
                Some(PlanCredential::Helper(helper)) => (Some(Arc::clone(helper)), None),
                Some(PlanCredential::EnvKey(key)) => (None, key.clone()),
                None => (None, None),
            };
            out.insert(
                plan.name().clone(),
                ListingSource {
                    url: url.to_owned(),
                    header_backend,
                    helper,
                    static_key,
                    style: AuthStyle::from(route.auth().header()),
                    leading_headers: if anthropic_only {
                        vec![("anthropic-version".to_owned(), "2023-06-01".to_owned())]
                    } else {
                        Vec::new()
                    },
                    headers: plan_headers(plan),
                },
            );
        }
        return out;
    }
    let legacy = [
        (
            "anthropic",
            ModelBackend::Anthropic,
            config.anthropic_base_url.as_deref(),
            config.anthropic_api_key.as_deref(),
        ),
        (
            "openai_responses",
            ModelBackend::OpenAIResponses,
            config.openai_responses_base_url.as_deref(),
            config.openai_api_key.as_deref(),
        ),
        (
            "openai_chat_completions",
            ModelBackend::OpenAIChatCompletions,
            config.openai_chat_completions_base_url.as_deref(),
            config.openai_api_key.as_deref(),
        ),
    ];
    for (name, backend, base_url, static_key) in legacy {
        let name = AccessPlanName::parse(name).expect("legacy plan name");
        let Some(url) = base_url.and_then(derive_models_url) else {
            continue;
        };
        if !has_routes(&name) {
            continue;
        }
        let mut leading_headers = vec![(
            "provider".to_owned(),
            if backend == ModelBackend::Anthropic {
                "anthropic"
            } else {
                "openai"
            }
            .to_owned(),
        )];
        if backend == ModelBackend::Anthropic {
            leading_headers.push(("anthropic-version".to_owned(), "2023-06-01".to_owned()));
        }
        out.insert(
            name,
            ListingSource {
                url,
                header_backend: backend,
                helper: config.credential_helper.clone(),
                static_key: static_key.map(str::to_owned),
                style: config.auth_style,
                leading_headers,
                headers: config.custom_headers.clone(),
            },
        );
    }
    out
}

pub(super) fn initial_states(sources: &ListingSources) -> ListingStates {
    sources
        .keys()
        .map(|name| (name.clone(), ListingState::Pending))
        .collect()
}

/// Outcome of the advertising rule over a route map.
pub(super) struct Advertising {
    pub(super) routes: RouteMap,
    /// `(plan, backend)` groups whose listing matched none of their routes.
    pub(super) unhelpful: BTreeSet<(AccessPlanName, &'static str)>,
}

/// The advertising rule: a route is advertised iff its plan has no effective
/// listing, the listing matches it, or the listing matched none of that plan's
/// routes for the route's protocol.
pub(super) fn advertise(
    routes: &RouteMap,
    specs: &HashMap<String, crate::ModelSpec>,
    states: &ListingStates,
) -> Advertising {
    let mut matched: HashMap<&super::RouteId, bool> = HashMap::new();
    let mut group_matched: BTreeMap<(AccessPlanName, &'static str), bool> = BTreeMap::new();
    for (id, route) in routes {
        let Some(ids) = states.get(&id.plan).and_then(ListingState::effective_ids) else {
            continue;
        };
        let Some(spec) = specs.get(&id.model) else {
            continue;
        };
        let request = RequestModelName::from(
            route
                .service
                .outbound_model_name()
                .unwrap_or(spec.default_request_name.as_str()),
        );
        let hit = crate::access::listing_id_matches(ids, spec, &request, spec.backend);
        matched.insert(id, hit);
        *group_matched
            .entry((id.plan.clone(), backend_key(spec.backend)))
            .or_default() |= hit;
    }
    let unhelpful: BTreeSet<_> = group_matched
        .into_iter()
        .filter(|(_, any)| !any)
        .map(|(group, _)| group)
        .collect();
    let routes = routes
        .iter()
        .filter(|(id, _)| match matched.get(id) {
            None | Some(true) => true,
            Some(false) => specs.get(&id.model).is_some_and(|spec| {
                unhelpful.contains(&(id.plan.clone(), backend_key(spec.backend)))
            }),
        })
        .map(|(id, route)| (id.clone(), route.clone()))
        .collect();
    Advertising { routes, unhelpful }
}

const fn backend_key(backend: ModelBackend) -> &'static str {
    match backend {
        ModelBackend::Anthropic => "anthropic",
        ModelBackend::OpenAIResponses => "openai_responses",
        ModelBackend::OpenAIChatCompletions => "openai_chat_completions",
        ModelBackend::Mock => "mock",
    }
}

/// The selected static service, with or without confirmation from its first listing.
pub enum ExactNamedExecutionRoute {
    Ready(Arc<dyn crate::LlmService>),
    Pending(Arc<dyn crate::LlmService>),
}

impl ModelRegistry {
    /// Routes that pass the advertising rule.
    pub(super) fn advertised_routes(&self) -> RouteMap {
        let (Ok(routes), Ok(specs), Ok(states)) =
            (self.routes.read(), self.specs.read(), self.listings.read())
        else {
            return RouteMap::new();
        };
        advertise(&routes, &specs, &states).routes
    }

    /// Whether `route` exists and passes the advertising rule.
    #[must_use]
    pub fn route_is_advertised(&self, route: &super::RouteId) -> bool {
        self.advertised_routes().contains_key(route)
    }

    /// Select an exact named route without the regular advertisement fallbacks.
    #[must_use]
    pub fn exact_named_execution_route(
        &self,
        route: &super::RouteId,
    ) -> Option<ExactNamedExecutionRoute> {
        let routes = self.routes.read().ok()?;
        let service = &routes.get(route)?.service;
        if self.listing_sources.contains_key(&route.plan) {
            let specs = self.specs.read().ok()?;
            let spec = specs.get(&route.model)?;
            let states = self.listings.read().ok()?;
            let (ids, fetched_at) = match states.get(&route.plan)? {
                ListingState::Pending => {
                    return Some(ExactNamedExecutionRoute::Pending(Arc::clone(service)))
                }
                ListingState::Listed { ids, fetched_at } => (ids, fetched_at),
                ListingState::NotConfigured | ListingState::Failed { .. } => return None,
            };
            if Instant::now().duration_since(*fetched_at) >= LISTING_STALE_AFTER {
                return None;
            }
            let name = RequestModelName::from(
                service
                    .outbound_model_name()
                    .unwrap_or(spec.default_request_name.as_str()),
            );
            if !crate::access::listing_id_matches(ids, spec, &name, spec.backend) {
                return None;
            }
        }
        Some(ExactNamedExecutionRoute::Ready(Arc::clone(service)))
    }

    /// Select only a confirmed exact service, or a static service on a plan without a listing source.
    #[must_use]
    pub fn get_exact_named_execution_service(
        &self,
        route: &super::RouteId,
    ) -> Option<Arc<dyn crate::LlmService>> {
        match self.exact_named_execution_route(route)? {
            ExactNamedExecutionRoute::Ready(service) => Some(service),
            ExactNamedExecutionRoute::Pending(_) => None,
        }
    }

    /// Supply a complete synthetic listing without making an HTTP request.
    ///
    /// # Panics
    /// Panics if the plan has no listing source or the test registry lock is poisoned.
    #[cfg(feature = "test-support")]
    pub fn set_listed_models_for_test(&self, plan: &AccessPlanName, ids: &[&str]) {
        assert!(self.listing_sources.contains_key(plan));
        self.listings.write().expect("test listing lock").insert(
            plan.clone(),
            ListingState::Listed {
                ids: ids.iter().copied().map(str::to_owned).collect(),
                fetched_at: Instant::now(),
            },
        );
    }

    /// Listing state of every route-bearing plan.
    ///
    /// # Panics
    /// Panics if a registry lock is poisoned.
    #[must_use]
    pub fn listing_statuses(&self) -> BTreeMap<AccessPlanName, ListingStatus> {
        let routes = self.routes.read().expect("routes lock poisoned");
        let states = self.listings.read().expect("listings lock poisoned");
        let mut out: BTreeMap<AccessPlanName, ListingStatus> = routes
            .keys()
            .map(|id| (id.plan.clone(), ListingStatus::NotConfigured))
            .collect();
        for (name, state) in states.iter() {
            out.insert(name.clone(), state.status());
        }
        out
    }

    #[cfg(test)]
    pub(super) fn listing_state(&self, plan: &str) -> Option<ListingState> {
        self.listings
            .read()
            .expect("listings lock poisoned")
            .get(plan)
            .cloned()
    }

    fn listing_is_due(&self, plan: &AccessPlanName, now: Instant) -> bool {
        let states = self.listings.read().expect("listings lock poisoned");
        match states.get(plan) {
            Some(ListingState::Pending) => true,
            Some(ListingState::Failed { at, .. }) => now.duration_since(*at) >= IDLE_POLL,
            Some(ListingState::Listed { fetched_at, .. }) => {
                now.duration_since(*fetched_at) >= LISTING_STALE_AFTER
            }
            Some(ListingState::NotConfigured) | None => false,
        }
    }

    fn any_listing_pending(&self) -> bool {
        self.listings
            .read()
            .is_ok_and(|states| states.values().any(|s| *s == ListingState::Pending))
    }

    /// One refresh pass over every due listing plan.
    ///
    /// Plans whose credential is not already available stay `Pending`
    /// without a request.
    ///
    /// # Panics
    /// Panics if a registry lock is poisoned.
    pub async fn refresh_listings(&self) {
        let mut changed = false;
        for (plan, source) in &self.listing_sources {
            if !self.listing_is_due(plan, Instant::now()) {
                continue;
            }
            let Some(auth) = source.auth_headers().await else {
                tracing::debug!(plan = %plan, "model listing skipped: no available credential");
                continue;
            };
            let headers: Vec<(String, String)> = source
                .leading_headers
                .iter()
                .cloned()
                .chain(auth)
                .chain(source.headers.iter().cloned())
                .collect();
            let result =
                crate::discovery::fetch_model_listing(&source.url, &headers, LISTING_TIMEOUT).await;
            let now = Instant::now();
            let mut states = self.listings.write().expect("listings lock poisoned");
            let previous = states.remove(plan);
            let next = match result {
                Ok(ids) => {
                    tracing::info!(plan = %plan, count = ids.len(), "model listing fetched");
                    ListingState::Listed {
                        ids,
                        fetched_at: now,
                    }
                }
                Err(error) => {
                    tracing::warn!(plan = %plan, %error, "model listing failed");
                    let last_good = match previous {
                        Some(ListingState::Listed { ids, fetched_at }) => Some((ids, fetched_at)),
                        Some(ListingState::Failed { last_good, .. }) => last_good,
                        _ => None,
                    };
                    ListingState::Failed {
                        last_good,
                        error,
                        at: now,
                    }
                }
            };
            states.insert(plan.clone(), next);
            changed = true;
        }
        if changed {
            self.after_listing_change();
        }
    }

    fn after_listing_change(&self) {
        let (Ok(routes), Ok(specs), Ok(states)) =
            (self.routes.read(), self.specs.read(), self.listings.read())
        else {
            return;
        };
        let advertising = advertise(&routes, &specs, &states);
        for (plan, protocol) in &advertising.unhelpful {
            tracing::warn!(
                plan = %plan,
                protocol,
                "model listing matched no configured model for this protocol; advertising all of them"
            );
        }
        if let Ok(mut default_model) = self.default_model.write() {
            *default_model = Self::pick_default_model(&advertising.routes, &self.config);
        }
    }

    /// Spawn the background listing loop. It refreshes immediately, then every
    /// 5 s while a listing is still pending and every 60 s otherwise; it ends
    /// when the registry is dropped.
    pub fn spawn_listing_refresh(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let weak: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(registry) = weak.upgrade() else {
                    return;
                };
                if registry.listing_sources.is_empty() {
                    return;
                }
                registry.refresh_listings().await;
                let delay = if registry.any_listing_pending() {
                    PENDING_POLL
                } else {
                    IDLE_POLL
                };
                drop(registry);
                phoenix_time::timer::sleep(delay).await;
            }
        })
    }
}
