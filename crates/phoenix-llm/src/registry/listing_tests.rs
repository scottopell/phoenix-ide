use super::*;
use crate::access::parse_declared_access_for_test;
use phoenix_time::Instant;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Minimal HTTP server: answers every request with the current
/// `(status, body)` and records each request's head (lowercased).
struct MockListing {
    base: String,
    response: Arc<Mutex<(u16, String)>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl MockListing {
    async fn start(body: &str) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let response = Arc::new(Mutex::new((200, body.to_owned())));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (resp, reqs) = (Arc::clone(&response), Arc::clone(&requests));
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                reqs.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf).to_lowercase());
                let (status, body) = resp.lock().unwrap().clone();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        Self {
            base,
            response,
            requests,
        }
    }

    fn set(&self, status: u16, body: &str) {
        *self.response.lock().unwrap() = (status, body.to_owned());
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn last_request(&self) -> String {
        self.requests.lock().unwrap().last().cloned().unwrap()
    }
}

fn listed(ids: &[&str]) -> String {
    let data: Vec<_> = ids
        .iter()
        .map(|id| serde_json::json!({ "id": id }))
        .collect();
    serde_json::json!({ "data": data }).to_string()
}

fn declared_config(
    toml: &str,
    env: &[(&str, &str)],
    codex: Option<Arc<CodexCredential>>,
) -> LlmConfig {
    let access = parse_declared_access_for_test(toml).expect("valid access");
    let env: Vec<(String, String)> = env
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    LlmConfig {
        plan_credentials: resolve_plan_credentials(&access, |name| {
            env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        }),
        access: Some(access),
        codex_credential: codex,
        ..LlmConfig::default()
    }
}

fn direct_toml(base: &str) -> String {
    format!(
        r#"
[access.direct]
auth = {{ kind = "env", var = "DIRECT_KEY", header = "bearer" }}
headers = {{ "X-Org" = "eng" }}
endpoints = {{ anthropic = "{base}/v1/messages", openai_chat_completions = "{base}/v1/chat/completions" }}
models_url = "{base}/v1/models"
include = ["claude-sonnet-5-5", "claude-haiku-5-5", "google/gemini-4-neon", "google/gemini-4-carbon"]

[routing]
default = ["direct"]
"#
    )
}

fn plan(name: &str) -> AccessPlanName {
    AccessPlanName::parse(name).unwrap()
}

fn route(model: &str, name: &str) -> RouteId {
    RouteId::new(model, plan(name))
}

fn advertised_models(registry: &ModelRegistry, plan_name: &str) -> Vec<String> {
    registry
        .available_execution_routes()
        .into_iter()
        .filter(|r| r.connection == plan_name)
        .map(|r| r.model)
        .collect()
}

fn direct_registry(mock: &MockListing) -> ModelRegistry {
    ModelRegistry::new(&declared_config(
        &direct_toml(&mock.base),
        &[("DIRECT_KEY", "k-direct")],
        None,
    ))
}

#[tokio::test]
async fn listing_filters_advertising_but_not_pinned_execution() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5", "google/gemini-4-neon"])).await;
    let registry = direct_registry(&mock);
    registry.refresh_listings().await;

    assert!(matches!(
        registry.listing_state("direct"),
        Some(ListingState::Listed { .. })
    ));
    let advertised = advertised_models(&registry, "direct");
    assert!(advertised.contains(&"claude-sonnet-5-5".to_owned()));
    assert!(!advertised.contains(&"claude-haiku-5-5".to_owned()));
    assert!(!registry.route_is_advertised(&route("claude-haiku-5-5", "direct")));
    assert!(registry.get("claude-haiku-5-5").is_none());
    assert!(registry
        .validate_execution_route("claude-haiku-5-5", "direct", None)
        .is_err());
    assert!(!registry
        .available_model_info()
        .iter()
        .any(|m| m.id == "claude-haiku-5-5"));
    // An already-pinned route keeps executing.
    assert!(registry
        .get_execution_service("claude-haiku-5-5", "direct")
        .is_some());
    assert!(registry
        .context_window_for_route(&route("claude-haiku-5-5", "direct"))
        .is_some());
    // A persisted model that still executes is never replaced by a listing.
    assert_eq!(
        registry.resolve_model_id("claude-haiku-5-5").as_deref(),
        Ok("claude-haiku-5-5")
    );
    assert_eq!(
        registry.registered_default_plan_for("claude-haiku-5-5"),
        Some(plan("direct"))
    );
}

#[tokio::test]
async fn unhelpful_listing_falls_back_per_protocol() {
    // Matches an anthropic model only: chat-completions routes fall back.
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5", "unrelated-model"])).await;
    let registry = direct_registry(&mock);
    registry.refresh_listings().await;

    let advertised = advertised_models(&registry, "direct");
    assert!(advertised.contains(&"claude-sonnet-5-5".to_owned()));
    assert!(!advertised.contains(&"claude-haiku-5-5".to_owned()));
    assert!(advertised.contains(&"google/gemini-4-neon".to_owned()));
    assert!(advertised.contains(&"google/gemini-4-carbon".to_owned()));
}

#[tokio::test]
async fn failure_before_first_success_leaves_routes_advertised() {
    let mock = MockListing::start("{}").await;
    mock.set(500, "{}");
    let registry = direct_registry(&mock);
    let before = advertised_models(&registry, "direct");
    registry.refresh_listings().await;

    assert!(matches!(
        registry.listing_state("direct"),
        Some(ListingState::Failed {
            last_good: None,
            ..
        })
    ));
    assert_eq!(advertised_models(&registry, "direct"), before);
    assert_eq!(
        registry.listing_statuses().get("direct"),
        Some(&ListingStatus::Failed)
    );
}

#[tokio::test]
async fn failed_listing_waits_before_retrying() {
    let mock = MockListing::start("{}").await;
    mock.set(500, "{}");
    let registry = direct_registry(&mock);
    registry.refresh_listings().await;
    registry.refresh_listings().await;
    assert_eq!(mock.request_count(), 1);
    {
        let mut states = registry.listings.write().unwrap();
        let Some(ListingState::Failed {
            last_good,
            error,
            at,
        }) = states.remove("direct")
        else {
            panic!("failed");
        };
        states.insert(
            plan("direct"),
            ListingState::Failed {
                last_good,
                error,
                at: at.checked_sub(Duration::from_secs(61)).unwrap(),
            },
        );
    }
    registry.refresh_listings().await;
    assert_eq!(mock.request_count(), 2);
}

#[tokio::test]
async fn failure_after_success_keeps_last_good_filtering() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5", "google/gemini-4-neon"])).await;
    let registry = direct_registry(&mock);
    registry.refresh_listings().await;
    mock.set(503, "{}");
    // Not stale yet: Listed plans are not refetched.
    registry.refresh_listings().await;
    assert_eq!(mock.request_count(), 1);
    // Age the listing past the staleness window so the next pass refetches.
    {
        let mut states = registry.listings.write().unwrap();
        let Some(ListingState::Listed { ids, fetched_at }) = states.remove("direct") else {
            panic!("listed");
        };
        states.insert(
            plan("direct"),
            ListingState::Listed {
                ids,
                fetched_at: fetched_at
                    .checked_sub(Duration::from_secs(16 * 60))
                    .unwrap(),
            },
        );
    }
    registry.refresh_listings().await;
    assert_eq!(mock.request_count(), 2);
    assert!(matches!(
        registry.listing_state("direct"),
        Some(ListingState::Failed {
            last_good: Some(_),
            ..
        })
    ));
    let advertised = advertised_models(&registry, "direct");
    assert!(advertised.contains(&"claude-sonnet-5-5".to_owned()));
    assert!(!advertised.contains(&"claude-haiku-5-5".to_owned()));
    assert!(!advertised.contains(&"google/gemini-4-carbon".to_owned()));
}

#[tokio::test]
async fn cold_helper_makes_no_request_until_a_credential_is_cached() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5"])).await;
    let toml = format!(
        r#"
[access.gw]
auth = {{ kind = "helper", command = "echo helper-token", ttl_ms = 3600000, header = "bearer" }}
endpoints = {{ anthropic = "{base}/v1/messages" }}
models_url = "{base}/v1/models"
include = ["claude-sonnet-5-5", "claude-haiku-5-5"]

[routing]
default = ["gw"]
"#,
        base = mock.base
    );
    let registry = ModelRegistry::new(&declared_config(&toml, &[], None));
    registry.refresh_listings().await;
    assert_eq!(mock.request_count(), 0);
    assert_eq!(registry.listing_state("gw"), Some(ListingState::Pending));
    let helper = registry.credential_helper_for_plan("gw").expect("helper");
    assert_eq!(
        helper.credential_status().await,
        crate::CredentialStatus::Idle
    );

    assert!(helper.get().await.is_none());
    helper.wait_for_settlement().await;
    registry.refresh_listings().await;
    assert_eq!(mock.request_count(), 1);
    assert!(mock
        .last_request()
        .contains("authorization: bearer helper-token"));
    assert_eq!(
        advertised_models(&registry, "gw"),
        vec!["claude-sonnet-5-5"]
    );
}

#[tokio::test]
async fn construction_does_not_wait_for_listing() {
    // Accepts connections but never answers: the listing request hangs.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let toml = direct_toml(&format!("http://{}", silent.local_addr().unwrap()));
    let started = Instant::now();
    let registry = Arc::new(ModelRegistry::new(&declared_config(
        &toml,
        &[("DIRECT_KEY", "k")],
        None,
    )));
    let handle = registry.spawn_listing_refresh();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(
        registry.listing_state("direct"),
        Some(ListingState::Pending)
    );
    assert_eq!(
        registry.listing_statuses().get("direct"),
        Some(&ListingStatus::Pending)
    );
    assert!(registry.route_is_advertised(&route("claude-haiku-5-5", "direct")));
    assert!(registry.has_models());
    handle.abort();
}

#[tokio::test]
async fn google_models_prefix_is_stripped_and_codex_is_never_filtered() {
    let mock = MockListing::start(&listed(&["models/gemini-4-neon"])).await;
    let dir = tempfile::tempdir().unwrap();
    let toml = format!(
        r#"
[access.codex]
auth = {{ kind = "codex_oauth" }}

[access.google]
auth = {{ kind = "env", var = "GOOGLE_API_KEY", header = "bearer" }}
endpoints = {{ openai_chat_completions = "{base}/v1beta/openai/chat/completions" }}
models_url = "{base}/v1beta/openai/models"
names = {{ strip_prefix = "google/" }}
include = ["google/*"]

[routing]
default = ["codex", "google"]
"#,
        base = mock.base
    );
    let registry = ModelRegistry::new(&declared_config(
        &toml,
        &[("GOOGLE_API_KEY", "g-test")],
        Some(super::tests::fake_codex_credential(&dir)),
    ));
    let codex_before = advertised_models(&registry, "codex");
    assert!(!codex_before.is_empty());
    registry.refresh_listings().await;

    assert!(registry.route_is_advertised(&route("google/gemini-4-neon", "google")));
    assert!(!registry.route_is_advertised(&route("google/gemini-4-carbon", "google")));
    assert_eq!(advertised_models(&registry, "codex"), codex_before);
    let statuses = registry.listing_statuses();
    assert_eq!(statuses.get("codex"), Some(&ListingStatus::NotConfigured));
    assert_eq!(statuses.get("google"), Some(&ListingStatus::Listed));
}

#[tokio::test]
async fn listing_request_carries_plan_headers_and_auth() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5"])).await;
    let registry = direct_registry(&mock);
    registry.refresh_listings().await;
    let request = mock.last_request();
    assert!(request.starts_with("get /v1/models "), "{request}");
    assert!(request.contains("x-org: eng"), "{request}");
    assert!(
        request.contains("authorization: bearer k-direct"),
        "{request}"
    );
}

#[tokio::test]
async fn legacy_base_url_listing_filters_through_the_same_mechanism() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5"])).await;
    let config = LlmConfig {
        anthropic_api_key: Some("a-key".to_owned()),
        anthropic_base_url: Some(format!("{}/v1/messages", mock.base)),
        ..LlmConfig::default()
    };
    let registry = ModelRegistry::new_with_discovery(&config).await;
    assert_eq!(
        registry.listing_statuses().get("anthropic"),
        Some(&ListingStatus::Listed)
    );
    assert_eq!(
        advertised_models(&registry, "anthropic"),
        vec!["claude-sonnet-5-5"]
    );
    assert!(registry
        .get_execution_service("claude-haiku-5-5", "anthropic")
        .is_some());
    let request = mock.last_request();
    assert!(request.contains("x-api-key: a-key"), "{request}");
    assert!(request.contains("provider: anthropic"), "{request}");
}

// Matching rules over legacy (base-URL) plans: one plan per backend, so a
// listing only filters routes of its own backend.

fn set_listing(registry: &ModelRegistry, plan_name: &str, ids: &[&str]) {
    registry.listings.write().unwrap().insert(
        plan(plan_name),
        ListingState::Listed {
            ids: ids.iter().map(|id| (*id).to_owned()).collect(),
            fetched_at: Instant::now(),
        },
    );
}

fn legacy_key_config() -> LlmConfig {
    LlmConfig {
        anthropic_api_key: Some("a-key".to_owned()),
        openai_api_key: Some("o-key".to_owned()),
        external_models: vec![
            super::tests::external_gateway_model(),
            super::tests::external_openai_model(),
        ],
        ..LlmConfig::default()
    }
}

#[test]
fn listing_matches_backend_prefixed_configured_model_id() {
    let registry = ModelRegistry::new(&legacy_key_config());
    set_listing(
        &registry,
        "anthropic",
        &["anthropic/gateway-provider/example-org/Chat-Model"],
    );
    assert!(registry.route_is_advertised(&route(
        "gateway-provider/example-org/Chat-Model",
        "anthropic"
    )));
    assert!(!registry.route_is_advertised(&route("claude-haiku-5-5", "anthropic")));
}

#[test]
fn listing_matches_resolved_request_name_only_on_its_backend() {
    let config = LlmConfig {
        anthropic_api_key: Some("a-key".to_owned()),
        openai_api_key: Some("o-key".to_owned()),
        request_models: RequestModelOverrides::parse(
            r#"{"anthropic":{"claude-sonnet-5-5":"gateway/sonnet-alias"}}"#,
            &all_models(),
        )
        .unwrap(),
        ..LlmConfig::default()
    };
    let registry = ModelRegistry::new(&config);
    set_listing(&registry, "anthropic", &["gateway/sonnet-alias"]);
    assert!(registry.route_is_advertised(&route("claude-sonnet-5-5", "anthropic")));
    assert!(!registry.route_is_advertised(&route("claude-haiku-5-5", "anthropic")));

    // The alias listed by another backend's plan does not match.
    set_listing(&registry, "anthropic", &["claude-haiku-5-5"]);
    set_listing(&registry, "openai_responses", &["gateway/sonnet-alias"]);
    assert!(registry.route_is_advertised(&route("claude-haiku-5-5", "anthropic")));
    assert!(!registry.route_is_advertised(&route("claude-sonnet-5-5", "anthropic")));
}

#[test]
fn listing_matches_openai_prefixed_wire_name() {
    let registry = ModelRegistry::new(&legacy_key_config());
    set_listing(&registry, "openai_responses", &["openai/gpt-6.2-sol"]);
    assert!(registry.route_is_advertised(&route("gpt-6.2-sol", "openai_responses")));
    assert!(!registry.route_is_advertised(&route("openai-compatible/custom", "openai_responses")));
}

#[test]
fn pruned_builtins_cannot_be_reintroduced_by_listing() {
    let registry = ModelRegistry::new(&legacy_key_config());
    let before = advertised_models(&registry, "openai_responses");
    assert!(!before.is_empty());
    set_listing(
        &registry,
        "openai_responses",
        &["gpt-5.4-mini", "gpt-5.4", "gpt-5.5"],
    );
    // Nothing configured matched: the plan falls back to all its routes,
    // and the retired IDs never become routes.
    let after = advertised_models(&registry, "openai_responses");
    assert_eq!(after, before);
    for retired in ["gpt-5.4-mini", "gpt-5.4", "gpt-5.5"] {
        assert!(!after.iter().any(|model| model == retired), "{retired}");
    }
}

#[test]
fn listing_strips_a_leading_models_segment_from_listed_ids() {
    let config = LlmConfig {
        openai_api_key: Some("o-key".to_owned()),
        openai_chat_completions_base_url: Some(
            "https://gateway.example/v1/chat/completions".to_owned(),
        ),
        ..LlmConfig::default()
    };
    let registry = ModelRegistry::new(&config);
    set_listing(
        &registry,
        "openai_chat_completions",
        &["models/google/gemini-4-neon"],
    );
    assert!(registry.route_is_advertised(&route("google/gemini-4-neon", "openai_chat_completions")));
    assert!(
        !registry.route_is_advertised(&route("google/gemini-4-carbon", "openai_chat_completions"))
    );

    set_listing(
        &registry,
        "openai_chat_completions",
        &["models/gemini-4-carbon", "models/google/gemini-4-hydrogen"],
    );
    assert!(registry.route_is_advertised(&route(
        "google/gemini-4-hydrogen",
        "openai_chat_completions"
    )));
    assert!(
        !registry.route_is_advertised(&route("google/gemini-4-neon", "openai_chat_completions"))
    );
}

#[test]
fn helium_legacy_gateway_requires_an_override_and_matches_its_listed_spelling() {
    let id = BuiltinModelId::GoogleGeminiHelium.as_str();
    let mut config = LlmConfig {
        openai_api_key: Some("synthetic-key".into()),
        openai_chat_completions_base_url: Some(
            "https://gateway.example.test/v1/chat/completions".into(),
        ),
        ..LlmConfig::default()
    };
    let plan = "openai_chat_completions";
    let helium = route(id, plan);
    let unconfigured = ModelRegistry::new(&config);
    set_listing(
        &unconfigured,
        plan,
        &["gemini-helium", "google/gemini-4-neon"],
    );
    assert!(!unconfigured.route_is_advertised(&helium));

    let override_name = "provider-test/helium-wire";
    config.request_models = RequestModelOverrides::parse(
        &serde_json::json!({(plan): {(id): override_name}}).to_string(),
        &all_models(),
    )
    .unwrap();
    let opted_in = ModelRegistry::new(&config);
    let service = opted_in.get_execution_service(id, plan).unwrap();
    assert_eq!(service.outbound_model_name(), Some(override_name));
    set_listing(&opted_in, plan, &["gemini-helium", "google/gemini-4-neon"]);
    assert!(!opted_in.route_is_advertised(&helium));
    set_listing(&opted_in, plan, &[override_name, "google/gemini-4-neon"]);
    assert!(opted_in.route_is_advertised(&helium));

    for endpoint in [
        None,
        Some("https://api.openai.com/v1/chat/completions"),
        Some("https://aiplatform.googleapis.com/v1/projects/example/locations/global/endpoints/openapi/chat/completions"),
        Some("https://us-central1-aiplatform.googleapis.com/v1/projects/example/locations/us-central1/endpoints/openapi/chat/completions"),
        Some("https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"),
    ] {
        config.openai_chat_completions_base_url = endpoint.map(str::to_owned);
        assert!(ModelRegistry::new(&config).get_execution_service(id, plan).is_none(), "{endpoint:?}");
    }
}

#[test]
fn listing_does_not_match_across_backend_plans() {
    let registry = ModelRegistry::new(&legacy_key_config());
    set_listing(&registry, "anthropic", &["claude-sonnet-5-5"]);
    set_listing(
        &registry,
        "openai_responses",
        &["gateway-provider/example-org/Chat-Model"],
    );
    assert!(!registry.route_is_advertised(&route(
        "gateway-provider/example-org/Chat-Model",
        "anthropic"
    )));
}

#[test]
fn unhelpful_listing_fallback_is_per_backend_plan() {
    let registry = ModelRegistry::new(&legacy_key_config());
    let anthropic_before = advertised_models(&registry, "anthropic");
    set_listing(&registry, "anthropic", &["unmatched-anthropic"]);
    set_listing(&registry, "openai_responses", &["openai-compatible/custom"]);

    assert_eq!(advertised_models(&registry, "anthropic"), anthropic_before);
    assert_eq!(
        advertised_models(&registry, "openai_responses"),
        vec!["openai-compatible/custom"]
    );
}

// Legacy listing requests: URL derivation and auth header choice.

async fn cached_helper(command: &str) -> Arc<crate::CredentialHelper> {
    let helper = crate::CredentialHelper::new(command.to_owned(), Duration::from_hours(1));
    assert!(helper.get().await.is_none());
    helper.wait_for_settlement().await;
    helper
}

#[tokio::test]
async fn legacy_listing_does_not_start_idle_credential_helper() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5"])).await;
    let helper =
        crate::CredentialHelper::new("echo test-token".to_owned(), Duration::from_hours(1));
    let registry = ModelRegistry::new(&LlmConfig {
        credential_helper: Some(helper.clone()),
        anthropic_base_url: Some(format!("{}/v1/messages", mock.base)),
        ..LlmConfig::default()
    });
    registry.refresh_listings().await;
    assert_eq!(mock.request_count(), 0);
    assert_eq!(
        registry.listing_state("anthropic"),
        Some(ListingState::Pending)
    );
    assert_eq!(
        helper.credential_status().await,
        crate::CredentialStatus::Idle
    );
}

#[tokio::test]
async fn legacy_listing_uses_cached_helper_token_at_derived_url() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5"])).await;
    let registry = ModelRegistry::new(&LlmConfig {
        credential_helper: Some(cached_helper("echo test-token").await),
        anthropic_base_url: Some(format!("{}/v1/messages", mock.base)),
        ..LlmConfig::default()
    });
    registry.refresh_listings().await;
    let request = mock.last_request();
    assert!(request.starts_with("get /v1/models "), "{request}");
    assert!(request.contains("x-api-key: test-token"), "{request}");
}

#[tokio::test]
async fn legacy_listing_uses_static_provider_keys_per_backend() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5", "gpt-6.2-sol"])).await;
    let registry = ModelRegistry::new(&LlmConfig {
        anthropic_api_key: Some("anthropic-key".to_owned()),
        openai_api_key: Some("openai-key".to_owned()),
        anthropic_base_url: Some(format!("{}/v1/messages", mock.base)),
        openai_responses_base_url: Some(format!("{}/v1/responses", mock.base)),
        ..LlmConfig::default()
    });
    registry.refresh_listings().await;
    let requests = mock.requests.lock().unwrap().clone();
    let anthropic = requests
        .iter()
        .find(|r| r.contains("provider: anthropic"))
        .expect("anthropic listing request");
    assert!(
        anthropic.contains("x-api-key: anthropic-key"),
        "{anthropic}"
    );
    let openai = requests
        .iter()
        .find(|r| r.contains("provider: openai"))
        .expect("openai listing request");
    assert!(
        openai.contains("authorization: bearer openai-key"),
        "{openai}"
    );
}

#[tokio::test]
async fn legacy_listing_skips_backend_without_credentials() {
    let stale = MockListing::start(&listed(&["claude-sonnet-5-5"])).await;
    let proxy = MockListing::start(&listed(&["gpt-6.2-sol"])).await;
    let registry = ModelRegistry::new(&LlmConfig {
        anthropic_base_url: Some(format!("{}/v1/messages", stale.base)),
        openai_api_key: Some("openai-key".to_owned()),
        openai_responses_base_url: Some(format!("{}/v1/responses", proxy.base)),
        ..LlmConfig::default()
    });
    registry.refresh_listings().await;
    assert_eq!(stale.request_count(), 0);
    assert!(proxy.last_request().starts_with("get /v1/models "));
    assert_eq!(
        registry.listing_statuses().get("openai_responses"),
        Some(&ListingStatus::Listed)
    );
}

#[tokio::test]
async fn legacy_listing_prefers_cached_helper_over_static_key() {
    let mock = MockListing::start(&listed(&["claude-sonnet-5-5"])).await;
    let registry = ModelRegistry::new(&LlmConfig {
        credential_helper: Some(cached_helper("echo helper-token").await),
        anthropic_api_key: Some("static-key".to_owned()),
        anthropic_base_url: Some(format!("{}/v1/messages", mock.base)),
        ..LlmConfig::default()
    });
    registry.refresh_listings().await;
    let request = mock.last_request();
    assert!(request.contains("x-api-key: helper-token"), "{request}");
    assert!(!request.contains("static-key"), "{request}");
}

#[tokio::test]
async fn legacy_listing_preserves_bearer_for_helper_and_static_anthropic_key() {
    for (helper, key, token) in [
        (Some("echo bearer-token"), None, "bearer-token"),
        (None, Some("static-bearer"), "static-bearer"),
    ] {
        let mock = MockListing::start(&listed(&["claude-sonnet-5-5"])).await;
        let credential_helper = match helper {
            Some(command) => Some(cached_helper(command).await),
            None => None,
        };
        let registry = ModelRegistry::new(&LlmConfig {
            credential_helper,
            anthropic_api_key: key.map(str::to_owned),
            auth_style: AuthStyle::PlainBearer,
            anthropic_base_url: Some(format!("{}/v1/messages", mock.base)),
            ..LlmConfig::default()
        });
        registry.refresh_listings().await;
        let request = mock.last_request();
        assert!(
            request.contains(&format!("authorization: bearer {token}")),
            "{request}"
        );
        assert!(!request.contains("x-api-key"), "{request}");
    }
}

#[tokio::test]
async fn legacy_chat_base_url_lists_only_chat_completions() {
    let mock = MockListing::start(&listed(&["gateway-provider/example-org/Code-Model"])).await;
    let registry = ModelRegistry::new(&LlmConfig {
        openai_api_key: Some("gateway-token".to_owned()),
        openai_chat_completions_base_url: Some(format!("{}/v1/chat/completions", mock.base)),
        external_models: vec![super::tests::external_chat_completions_model()],
        ..LlmConfig::default()
    });
    registry.refresh_listings().await;
    assert_eq!(mock.request_count(), 1);
    let request = mock.last_request();
    assert!(request.starts_with("get /v1/models "), "{request}");
    assert!(
        request.contains("authorization: bearer gateway-token"),
        "{request}"
    );
    let statuses = registry.listing_statuses();
    assert_eq!(
        statuses.get("openai_chat_completions"),
        Some(&ListingStatus::Listed)
    );
    assert_ne!(
        statuses.get("openai_responses"),
        Some(&ListingStatus::Listed)
    );
}
