use super::*;
use crate::access::parse_declared_access_for_test;
use phoenix_core::domain::llm_types::ServiceTier;

const HOME: &str = r#"
[access.codex]
auth = { kind = "codex_oauth" }

[access.openai]
auth = { kind = "env", var = "OPENAI_API_KEY" }
endpoints = { openai_responses = "https://api.openai.com/v1/responses" }

[access.google]
auth = { kind = "env", var = "GOOGLE_API_KEY", header = "bearer" }
endpoints = { openai_chat_completions = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions" }
names = { strip_prefix = "google/" }
include = ["google/*"]

[access.anthropic]
auth = { kind = "env", var = "ANTHROPIC_API_KEY" }
endpoints = { anthropic = "https://api.anthropic.com/v1/messages" }

[routing]
default = ["codex", "anthropic", "google", "openai"]
"#;

const WORK: &str = r#"
[access.gateway]
auth = { kind = "helper", command = "my-auth-helper token", ttl_ms = 7200000, header = "bearer" }
headers = { "X-Org" = "eng" }
request_tags = { team = "ide" }

[access.gateway.endpoints]
anthropic = "https://gateway.example.test/anthropic/v1/messages"
openai_responses = "https://gateway.example.test/openai/v1/responses"
openai_chat_completions = "https://gateway.example.test/v1/chat/completions"

[access.gateway.names]
add_prefix = { anthropic = "anthropic/", openai_responses = "openai/" }
overrides = { "claude-haiku-5-5" = "claude-haiku-5-5" }

[access.gateway.max_output_caps]
"claude-opus-5-5" = 64000

[access.other]
auth = { kind = "helper", command = "my-auth-helper token", ttl_ms = 7200000, header = "bearer" }
headers = { "X-Org" = "other" }
endpoints = { anthropic = "https://other.example.test/v1/messages" }

[routing]
default = ["gateway", "other"]
models = { "claude-haiku-5-5" = ["other", "gateway"] }
"#;

fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    }
}

fn declared(
    toml: &str,
    env: &'static [(&'static str, &'static str)],
    codex: Option<Arc<CodexCredential>>,
) -> LlmConfig {
    let access = parse_declared_access_for_test(toml).expect("valid access");
    LlmConfig {
        plan_credentials: resolve_plan_credentials(&access, env_of(env)),
        access: Some(access),
        codex_credential: codex,
        ..LlmConfig::default()
    }
}

fn plan(name: &str) -> AccessPlanName {
    AccessPlanName::parse(name).unwrap()
}

fn route(model: &str, name: &str) -> RouteId {
    RouteId::new(model, plan(name))
}

fn names(plans: &[AccessPlanName]) -> Vec<&str> {
    plans.iter().map(AccessPlanName::as_str).collect()
}

fn home(dir: &tempfile::TempDir) -> ModelRegistry {
    ModelRegistry::new(&declared(
        HOME,
        &[("OPENAI_API_KEY", "sk-test"), ("GOOGLE_API_KEY", "g-test")],
        Some(super::tests::fake_codex_credential(dir)),
    ))
}

#[test]
fn home_example_routes_gpt_through_codex_then_openai() {
    let dir = tempfile::tempdir().unwrap();
    let registry = home(&dir);
    assert_eq!(
        names(&registry.plans_for_model("gpt-6.2-sol")),
        ["codex", "openai"]
    );
    assert_eq!(
        registry.default_plan_for("gpt-6.2-sol"),
        Some(plan("codex"))
    );
    assert!(registry.get("gpt-6.2-sol").unwrap().uses_codex_bridge());
    assert!(!registry
        .get_execution_service("gpt-6.2-sol", "openai")
        .unwrap()
        .uses_codex_bridge());
    let routes: Vec<_> = registry
        .available_execution_routes()
        .into_iter()
        .filter(|route| route.model == "gpt-6.2-sol")
        .map(|route| route.connection)
        .collect();
    assert_eq!(routes, ["codex", "openai"]);
    let info = registry
        .available_model_info()
        .into_iter()
        .find(|info| info.id == "gpt-6.2-sol")
        .unwrap();
    assert_eq!(info.default_access_plan, "codex");
    assert_eq!(info.access_plans.len(), 2);
    // Anthropic key absent: plan unavailable with a reason, no routes.
    let anthropic = registry
        .plan_statuses()
        .into_iter()
        .find(|status| status.name.as_str() == "anthropic")
        .unwrap();
    assert_eq!(anthropic.auth_kind, AccessPlanAuthKind::Env);
    assert!(anthropic
        .unavailable_reason
        .unwrap()
        .contains("ANTHROPIC_API_KEY"));
    assert!(registry.get("claude-sonnet-5-5").is_none());
}

#[test]
fn per_route_capabilities_differ_between_codex_and_direct() {
    let dir = tempfile::tempdir().unwrap();
    let registry = home(&dir);
    let codex = route("gpt-6.2-sol", "codex");
    let direct = route("gpt-6.2-sol", "openai");
    let codex_window = registry.context_window_for_route(&codex).unwrap();
    let direct_window = registry.context_window_for_route(&direct).unwrap();
    assert!(codex_window <= direct_window);
    assert_eq!(registry.context_window("gpt-6.2-sol"), codex_window);
    // Fast: codex and the official direct API, never a gateway.
    assert!(registry.supports_service_tier_for_route(&codex, ServiceTier::Fast));
    assert!(registry.supports_service_tier_for_route(&direct, ServiceTier::Fast));
    let gateway = ModelRegistry::new(&declared(WORK, &[], None));
    assert!(!gateway
        .supports_service_tier_for_route(&route("gpt-6.2-sol", "gateway"), ServiceTier::Fast));
    let direct_service = registry
        .get_execution_service("gpt-6.2-sol", "openai")
        .unwrap();
    assert!(direct_service.uses_official_openai_responses());
    assert_eq!(
        direct_service.diagnostic_route_class(),
        phoenix_core::domain::request_capacity::SafeRouteClass::OpenAiResponsesDirect
    );
    let debug = direct_service.route_debug().unwrap();
    assert_eq!(
        debug.openai_responses_base_url, None,
        "official endpoint normalised to direct"
    );
}

#[test]
fn helium_picker_and_exact_routes_use_plan_specific_efforts_and_limits() {
    let home_config = HOME.replace(
        "\"openai\"]",
        "\"openai\", \"helium_gateway\", \"unmapped\", \"excluded\"]",
    );
    let config = format!(
        r#"{home_config}
[access.helium_gateway]
    auth = {{ kind = "env", var = "GATEWAY_KEY" }}
    endpoints = {{ openai_chat_completions = "https://gateway.example.test/v1/chat/completions" }}
    include = ["google/gemini-helium"]
    names = {{ overrides = {{ "google/gemini-helium" = "provider-test/helium-wire" }} }}
    max_output_caps = {{ "google/gemini-helium" = 32768 }}

[access.unmapped]
    auth = {{ kind = "env", var = "GATEWAY_KEY" }}
    endpoints = {{ openai_chat_completions = "https://gateway.example.test/v1/chat/completions" }}
    include = ["google/*"]
    names = {{ add_prefix = "provider-test/" }}

[access.excluded]
    auth = {{ kind = "env", var = "GATEWAY_KEY" }}
    endpoints = {{ openai_chat_completions = "https://gateway.example.test/v1/chat/completions" }}
    exclude = ["google/gemini-helium"]
    names = {{ overrides = {{ "google/gemini-helium" = "provider-test/helium-wire" }} }}
"#
    );
    let dir = tempfile::tempdir().unwrap();
    let registry = ModelRegistry::new(&declared(
        &config,
        &[
            ("OPENAI_API_KEY", "sk-test"),
            ("GOOGLE_API_KEY", "g-test"),
            ("GATEWAY_KEY", "gateway-test"),
        ],
        Some(super::tests::fake_codex_credential(&dir)),
    ));
    let id = BuiltinModelId::GoogleGeminiHelium.as_str();
    let info = registry
        .available_model_info()
        .into_iter()
        .find(|m| m.id == id)
        .unwrap();
    assert_eq!(info.provider, "Google");
    assert_eq!(info.context_window, 1_048_576);
    assert_eq!(info.access_plans.len(), 2);
    assert!(!info.service_tier_capabilities.supports(ServiceTier::Fast));
    assert_eq!(registry.default_model_id(), home(&dir).default_model_id());

    for (plan, wire, max, efforts) in [
        (
            "google",
            "gemini-helium",
            65_536,
            crate::models::HELIUM_DEVELOPER_EFFORTS,
        ),
        (
            "helium_gateway",
            "provider-test/helium-wire",
            32_768,
            crate::models::HELIUM_GATEWAY_EFFORTS,
        ),
    ] {
        let access = info.access_plans.iter().find(|m| m.plan == plan).unwrap();
        assert_eq!(
            access.effort_capabilities,
            crate::EffortCapabilities::supported_known(efforts, crate::ModelEffort::High)
        );
        let service = registry.get_execution_service(id, plan).unwrap();
        assert_eq!(service.outbound_model_name(), Some(wire));
        assert_eq!(
            registry.output_token_limit_for_route(&route(id, plan)),
            Some(max)
        );
        for effort in crate::ModelEffort::ALL {
            assert_eq!(
                registry
                    .validate_execution_route(id, plan, Some(effort))
                    .is_ok(),
                efforts.contains(&effort)
            );
        }
    }
    for plan in ["unmapped", "excluded", "openai", "codex"] {
        assert!(registry.get_execution_service(id, plan).is_none());
    }
}

#[test]
fn declared_google_endpoint_is_direct_gemini() {
    let dir = tempfile::tempdir().unwrap();
    let registry = home(&dir);
    let service = registry
        .get_execution_service("google/gemini-4-neon", "google")
        .expect("google route");
    assert_eq!(service.outbound_model_name(), Some("gemini-4-neon"));
    let debug = service.route_debug().unwrap();
    let spec = crate::all_models()
        .into_iter()
        .find(|spec| spec.id == "google/gemini-4-neon")
        .unwrap();
    assert_eq!(
        crate::openai::ChatRoute::for_model(
            &spec,
            debug.openai_chat_completions_base_url.as_deref()
        )
        .unwrap(),
        crate::openai::ChatRoute::GeminiDirect
    );
}

#[test]
fn route_key_has_access_suffix_only_in_declared_mode() {
    let dir = tempfile::tempdir().unwrap();
    let registry = home(&dir);
    let key = registry
        .get_execution_service("gpt-6.2-sol", "openai")
        .unwrap()
        .continuation_route_key();
    assert!(key.ends_with(":access=openai"), "{key}");
    let codex_key = registry
        .get("gpt-6.2-sol")
        .unwrap()
        .continuation_route_key();
    assert!(codex_key.ends_with(":access=codex"), "{codex_key}");
    let legacy = ModelRegistry::new(&LlmConfig {
        openai_api_key: Some("sk".into()),
        ..LlmConfig::default()
    });
    let legacy_key = legacy.get("gpt-6.2-sol").unwrap().continuation_route_key();
    assert!(!legacy_key.contains(":access="), "{legacy_key}");
}

#[test]
fn gateway_names_headers_tags_caps_and_shared_helpers() {
    let registry = ModelRegistry::new(&declared(WORK, &[], None));
    let opus = registry
        .get_execution_service("claude-opus-5-5", "gateway")
        .unwrap();
    assert_eq!(
        opus.outbound_model_name(),
        Some("anthropic/claude-opus-5-5")
    );
    let haiku = registry
        .get_execution_service("claude-haiku-5-5", "gateway")
        .unwrap();
    assert_eq!(haiku.outbound_model_name(), Some("claude-haiku-5-5"));
    // Routing precedence: models list beats default order.
    assert_eq!(
        names(&registry.plans_for_model("claude-haiku-5-5")),
        ["other", "gateway"]
    );
    assert_eq!(
        names(&registry.plans_for_model("claude-opus-5-5")),
        ["gateway", "other"]
    );
    // Per-plan headers and tags are isolated.
    let gateway_debug = opus.route_debug().unwrap();
    assert_eq!(
        gateway_debug.headers,
        [("X-Org".to_owned(), "eng".to_owned())]
    );
    assert_eq!(
        gateway_debug.request_tags.get("team").map(String::as_str),
        Some("ide")
    );
    let other_debug = registry
        .get_execution_service("claude-opus-5-5", "other")
        .unwrap()
        .route_debug()
        .unwrap();
    assert_eq!(
        other_debug.headers,
        [("X-Org".to_owned(), "other".to_owned())]
    );
    assert!(other_debug.request_tags.is_empty());
    // Output caps apply per route without mutating the catalog spec.
    let catalog = crate::all_models()
        .into_iter()
        .find(|spec| spec.id == "claude-opus-5-5")
        .unwrap()
        .output_token_limit();
    assert_eq!(
        registry.output_token_limit_for_route(&route("claude-opus-5-5", "gateway")),
        Some(catalog.min(64_000))
    );
    assert_eq!(
        registry.output_token_limit_for_route(&route("claude-opus-5-5", "other")),
        Some(catalog)
    );
    // Identical helper commands share one Arc.
    let gateway = registry.credential_helper_for_plan("gateway").unwrap();
    let other = registry.credential_helper_for_plan("other").unwrap();
    assert!(Arc::ptr_eq(&gateway, &other));
    let unique = registry.unique_credential_helpers();
    assert_eq!(unique.len(), 1);
    assert_eq!(names(&unique[0].1), ["gateway", "other"]);
}

#[test]
fn routing_families_beat_default() {
    let toml = r#"
[access.a]
auth = { kind = "env", var = "A_KEY" }
endpoints = { anthropic = "https://a.example.test/v1/messages" }

[access.b]
auth = { kind = "env", var = "B_KEY" }
endpoints = { anthropic = "https://b.example.test/v1/messages" }

[routing]
default = ["a", "b"]
families = { Anthropic = ["b"] }
models = { "claude-haiku-5-5" = ["a"] }
"#;
    let registry = ModelRegistry::new(&declared(toml, &[("A_KEY", "a"), ("B_KEY", "b")], None));
    let family = registry.specs.read().unwrap()["claude-opus-5-5"]
        .family
        .clone();
    assert_eq!(
        family, "Anthropic",
        "fixture assumes the Anthropic family name"
    );
    assert_eq!(
        names(&registry.plans_for_model("claude-opus-5-5")),
        ["b", "a"]
    );
    assert_eq!(
        names(&registry.plans_for_model("claude-haiku-5-5")),
        ["a", "b"]
    );
}

#[test]
fn blank_env_key_makes_plan_unavailable() {
    let registry = ModelRegistry::new(&declared(HOME, &[("OPENAI_API_KEY", "  ")], None));
    let statuses = registry.plan_statuses();
    for name in ["openai", "codex", "google"] {
        let status = statuses.iter().find(|s| s.name.as_str() == name).unwrap();
        assert!(status.unavailable_reason.is_some(), "{name}");
    }
    assert!(registry.get("gpt-6.2-sol").is_none());
}

#[test]
fn codex_reload_in_declared_mode_only_touches_codex_plan() {
    let dir = tempfile::tempdir().unwrap();
    let registry = home(&dir);
    let before_openai = registry
        .get_execution_service("gpt-6.2-sol", "openai")
        .unwrap();
    let outcome = registry.reload_codex_credential_with(None);
    assert!(!outcome.credential_loaded);
    assert!(registry
        .get_execution_service("gpt-6.2-sol", "codex")
        .is_none());
    let after_openai = registry
        .get_execution_service("gpt-6.2-sol", "openai")
        .unwrap();
    assert!(Arc::ptr_eq(&before_openai, &after_openai));
    assert_eq!(
        registry.default_plan_for("gpt-6.2-sol"),
        Some(plan("openai"))
    );
    let codex_reason = |registry: &ModelRegistry| {
        registry
            .plan_statuses()
            .into_iter()
            .find(|status| status.name.as_str() == "codex")
            .unwrap()
            .unavailable_reason
    };
    assert!(codex_reason(&registry).is_some());
    // Re-login restores the codex plan as default and clears its status.
    let path = dir.path().join("auth.json");
    registry.reload_codex_credential_with(Some(path));
    assert_eq!(
        registry.default_plan_for("gpt-6.2-sol"),
        Some(plan("codex"))
    );
    assert_eq!(codex_reason(&registry), None);
    assert!(registry
        .get_execution_service("google/gemini-4-neon", "google")
        .is_some());
}

#[test]
fn connectivity_checkers_are_built_once_per_plan_with_a_probe() {
    let probe = "connectivity_probe = { kind = \"tcp\", address = \"gw.example.test:443\" }\n";
    let toml = format!(
        "[access.codex]\nauth = {{ kind = \"codex_oauth\" }}\n{probe}\n\
         [access.gateway]\nauth = {{ kind = \"env\", var = \"GW_KEY\" }}\n\
         endpoints = {{ anthropic = \"https://gw.example.test/v1/messages\" }}\n"
    );
    let registry = ModelRegistry::for_test_declared(&toml, &[("GW_KEY", "k")]);
    let first = registry
        .connectivity_checker_for_plan("codex")
        .expect("codex has a probe");
    let again = registry.connectivity_checker_for_plan("codex").unwrap();
    assert!(Arc::ptr_eq(&first, &again));
    assert_eq!(first.plan().as_str(), "codex");
    assert!(registry.connectivity_checker_for_plan("gateway").is_none());
    assert!(registry.connectivity_checker_for_plan("missing").is_none());

    let legacy = ModelRegistry::new(&LlmConfig::default());
    assert!(legacy.connectivity_checker_for_plan("codex").is_none());
}
