//! Golden route table for legacy (`[llm]` / env / Codex auth file) configs.
//!
//! The fixture `legacy_golden.json` records, per scenario and per registered
//! model, every route-visible fact a legacy config produces. Regenerate it with
//! `PHOENIX_BLESS_GOLDEN=1 cargo test -p phoenix-llm legacy_golden` only when a
//! legacy route change is intended.
//!
//! The mock model is excluded: it registers from `PHOENIX_ENABLE_MOCK_MODEL`
//! in the process environment, which tests do not control.

use super::tests::fake_codex_credential;
use super::*;
use crate::parse_external_models;
use phoenix_core::domain::llm_types::ServiceTier;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

const FIXTURE: &str = include_str!("legacy_golden.json");
const FIXTURE_PATH: &str = "src/registry/legacy_golden.json";
const GATEWAY_ANTHROPIC: &str = "https://gateway.example.test/anthropic/v1/messages";
const GATEWAY_RESPONSES: &str = "https://gateway.example.test/openai/v1/responses";
const GATEWAY_CHAT: &str = "https://gateway.example.test/v1/chat/completions";

fn external_models() -> Vec<crate::ModelSpec> {
    parse_external_models(
        r#"[
            {"id":"gateway-provider/example-org/Chat-Model","backend":"anthropic","description":"Gateway chat","context_window":262000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false},
            {"id":"openai-compatible/custom","api_name":"custom-wire","backend":"openai_responses","description":"Responses compatible","context_window":128000,"max_output_tokens":32000,"recommended":false,"supports_tool_search":false,"effort_capabilities":{"support":"supported","levels":["low","high"],"native_default":"low"}},
            {"id":"gateway-provider/example-org/Code-Model","backend":"openai_chat_completions","family":"Example","description":"Chat completions","context_window":128000,"max_output_tokens":16000,"recommended":true,"supports_tool_search":false}
        ]"#,
    )
    .unwrap()
}

fn helper() -> Arc<crate::CredentialHelper> {
    crate::CredentialHelper::new("echo golden-token".to_string(), Duration::from_hours(1))
}

fn gateway_config() -> LlmConfig {
    LlmConfig {
        credential_helper: Some(helper()),
        auth_style: AuthStyle::PlainBearer,
        anthropic_base_url: Some(GATEWAY_ANTHROPIC.into()),
        openai_responses_base_url: Some(GATEWAY_RESPONSES.into()),
        openai_chat_completions_base_url: Some(GATEWAY_CHAT.into()),
        custom_headers: vec![
            ("X-Org".into(), "eng".into()),
            ("X-Trace".into(), "on".into()),
        ],
        request_tags: BTreeMap::from([("team".into(), "ide".into()), ("env".into(), "dev".into())]),
        ..Default::default()
    }
}

fn request_models(specs: &[crate::ModelSpec]) -> RequestModelOverrides {
    RequestModelOverrides::parse(
        r#"{
            "anthropic":{"claude-sonnet-5-5":"anthropic/claude-sonnet-5-5","claude-haiku-5-5":"anthropic/claude-haiku-5-5-gw"},
            "openai_responses":{"gpt-6.2-sol":"gateway/gpt-sol","gpt-6-luna":"openai/gpt-6-luna"},
            "openai_chat_completions":{"google/gemini-4-neon":"gemini-4-neon"}
        }"#,
        specs,
    )
    .unwrap()
}

/// Every legacy scenario in the golden table, in fixture order.
#[allow(clippy::too_many_lines)]
fn scenarios(codex_dir: &tempfile::TempDir) -> Vec<(&'static str, ModelRegistry)> {
    let codex = || Some(fake_codex_credential(codex_dir));
    let builtins = all_models();
    let with_external = merge_model_specs(all_models(), &external_models());
    let codex_catalog = HashSet::from(["gpt-6-luna".to_owned(), "gpt-6.2-sol".to_owned()]);
    vec![
        (
            "a_anthropic_key_only",
            ModelRegistry::new(&LlmConfig {
                anthropic_api_key: Some("anthropic-key".into()),
                ..Default::default()
            }),
        ),
        (
            "b_openai_key_only",
            ModelRegistry::new(&LlmConfig {
                openai_api_key: Some("openai-key".into()),
                ..Default::default()
            }),
        ),
        (
            "c_both_keys",
            ModelRegistry::new(&LlmConfig {
                anthropic_api_key: Some("anthropic-key".into()),
                openai_api_key: Some("openai-key".into()),
                ..Default::default()
            }),
        ),
        (
            "c2_both_keys_configured_default",
            ModelRegistry::new(&LlmConfig {
                anthropic_api_key: Some("anthropic-key".into()),
                openai_api_key: Some("openai-key".into()),
                default_model: Some("claude-sonnet-5-5".into()),
                ..Default::default()
            }),
        ),
        (
            "c3_unavailable_configured_default",
            ModelRegistry::new(&LlmConfig {
                anthropic_api_key: Some("anthropic-key".into()),
                default_model: Some("gpt-6.2-sol".into()),
                ..Default::default()
            }),
        ),
        (
            "d_codex_and_openai_key",
            ModelRegistry::new_with_codex_catalog(
                &LlmConfig {
                    openai_api_key: Some("openai-key".into()),
                    use_codex_auth: true,
                    codex_credential: codex(),
                    ..Default::default()
                },
                None,
            ),
        ),
        (
            "d2_codex_with_catalog_and_both_keys",
            ModelRegistry::new_with_codex_catalog(
                &LlmConfig {
                    anthropic_api_key: Some("anthropic-key".into()),
                    openai_api_key: Some("openai-key".into()),
                    use_codex_auth: true,
                    codex_credential: codex(),
                    custom_headers: vec![("X-Org".into(), "eng".into())],
                    request_tags: BTreeMap::from([("team".into(), "ide".into())]),
                    ..Default::default()
                },
                Some(&codex_catalog),
            ),
        ),
        (
            "d3_codex_intent_without_credential",
            ModelRegistry::new(&LlmConfig {
                openai_api_key: Some("openai-key".into()),
                use_codex_auth: true,
                ..Default::default()
            }),
        ),
        (
            "d4_codex_with_request_models_and_gateway",
            ModelRegistry::new_with_codex_catalog(
                &LlmConfig {
                    use_codex_auth: true,
                    codex_credential: codex(),
                    request_models: request_models(&builtins),
                    ..gateway_config()
                },
                None,
            ),
        ),
        (
            "e_helper_bearer_gateway",
            ModelRegistry::new(&gateway_config()),
        ),
        (
            "e2_helper_api_key_style_gateway",
            ModelRegistry::new(&LlmConfig {
                auth_style: AuthStyle::ApiKey,
                ..gateway_config()
            }),
        ),
        (
            "e3_keys_with_bearer_base_urls",
            ModelRegistry::new(&LlmConfig {
                anthropic_api_key: Some("anthropic-key".into()),
                openai_api_key: Some("openai-key".into()),
                credential_helper: None,
                ..gateway_config()
            }),
        ),
        (
            "e4_anthropic_key_with_official_urls_and_tags",
            ModelRegistry::new(&LlmConfig {
                anthropic_api_key: Some("anthropic-key".into()),
                openai_api_key: Some("openai-key".into()),
                anthropic_base_url: Some("https://api.anthropic.com/v1/messages".into()),
                openai_responses_base_url: Some("https://api.openai.com/v1/responses".into()),
                openai_chat_completions_base_url: Some(
                    "https://api.openai.com/v1/chat/completions".into(),
                ),
                auth_style: AuthStyle::PlainBearer,
                request_tags: BTreeMap::from([("team".into(), "ide".into())]),
                ..Default::default()
            }),
        ),
        (
            "f_chat_only_gateway",
            ModelRegistry::new(&LlmConfig {
                openai_api_key: Some("openai-key".into()),
                openai_chat_completions_base_url: Some(GATEWAY_CHAT.into()),
                ..Default::default()
            }),
        ),
        (
            "f2_legacy_openai_base_url_chat_only",
            ModelRegistry::new(&LlmConfig {
                openai_api_key: Some("openai-key".into()),
                openai_base_url: Some(GATEWAY_CHAT.into()),
                openai_chat_completions_base_url: Some(GATEWAY_CHAT.into()),
                ..Default::default()
            }),
        ),
        (
            "g_request_models_direct",
            ModelRegistry::new(&LlmConfig {
                anthropic_api_key: Some("anthropic-key".into()),
                openai_api_key: Some("openai-key".into()),
                openai_chat_completions_base_url: Some(GATEWAY_CHAT.into()),
                request_models: request_models(&builtins),
                ..Default::default()
            }),
        ),
        (
            "g2_request_models_gateway",
            ModelRegistry::new(&LlmConfig {
                request_models: request_models(&builtins),
                ..gateway_config()
            }),
        ),
        (
            "h_external_models_gateway",
            ModelRegistry::new(&LlmConfig {
                external_models: external_models(),
                default_model: Some("gateway-provider/example-org/Code-Model".into()),
                ..gateway_config()
            }),
        ),
        (
            "h2_external_models_keys_and_codex",
            ModelRegistry::new_with_codex_catalog(
                &LlmConfig {
                    anthropic_api_key: Some("anthropic-key".into()),
                    openai_api_key: Some("openai-key".into()),
                    use_codex_auth: true,
                    codex_credential: codex(),
                    external_models: external_models(),
                    request_models: RequestModelOverrides::parse(
                        r#"{"openai_responses":{"openai-compatible/custom":"override-wire"}}"#,
                        &with_external,
                    )
                    .unwrap(),
                    ..Default::default()
                },
                None,
            ),
        ),
    ]
}

/// Scenarios where no preferred or configured default is registered, so today's
/// registry picks an arbitrary (hash-ordered) registered model.
const ARBITRARY_DEFAULT: &[&str] = &["f_chat_only_gateway", "f2_legacy_openai_base_url_chat_only"];

fn snapshot_registry(name: &str, registry: &ModelRegistry) -> Value {
    let mut models = BTreeMap::new();
    for route in registry.available_execution_routes() {
        if route.connection == "mock" {
            continue;
        }
        let model = route.model.as_str();
        let service = registry.get(model).expect("route has a service");
        let wire = service
            .route_wire_snapshot()
            .expect("registered provider services expose wire facts");
        models.insert(
            route.model.clone(),
            json!({
                "connection": route.connection,
                "route_efforts": route.supported_efforts,
                "outbound_model_name": service.outbound_model_name(),
                "continuation_route_key": service.continuation_route_key(),
                "diagnostic_route_class": service.diagnostic_route_class(),
                "uses_codex_bridge": service.uses_codex_bridge(),
                "uses_official_openai_responses": service.uses_official_openai_responses(),
                "uses_official_anthropic": service.uses_official_anthropic(),
                "tool_discovery_mode": format!("{:?}", service.tool_discovery_mode()),
                "continuation_request_limits": format!("{:?}", service.continuation_request_limits()),
                "context_window": registry.context_window(model),
                "effort_capabilities": registry.effort_capabilities(model),
                "supports_fast": registry.supports_service_tier(model, ServiceTier::Fast),
                "output_token_limit": registry.output_token_limit(model),
                "provider_display_name": registry.provider_display_name(model),
                "endpoint": wire.endpoint,
                "auth_style": wire.auth_style,
                "headers": wire.headers,
                "request_tags": wire.request_tags,
            }),
        );
    }
    let default_model = registry.default_model_id();
    let default_model = if ARBITRARY_DEFAULT.contains(&name) {
        assert!(
            models.contains_key(&default_model),
            "{name}: {default_model}"
        );
        "<any registered model>".to_owned()
    } else {
        default_model
    };
    json!({
        "default_model": default_model,
        "models": models,
    })
}

fn current_table() -> String {
    let codex_dir = tempfile::tempdir().unwrap();
    let table: BTreeMap<&str, Value> = scenarios(&codex_dir)
        .into_iter()
        .map(|(name, registry)| (name, snapshot_registry(name, &registry)))
        .collect();
    let mut rendered = serde_json::to_string_pretty(&table).unwrap();
    rendered.push('\n');
    rendered
}

#[test]
fn legacy_golden_route_table_is_unchanged() {
    let actual = current_table();
    if std::env::var("PHOENIX_BLESS_GOLDEN").is_ok_and(|value| value == "1") {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_PATH);
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    if actual != FIXTURE {
        let expected: Value = serde_json::from_str(FIXTURE).unwrap();
        let actual_value: Value = serde_json::from_str(&actual).unwrap();
        let expected = expected.as_object().unwrap();
        let actual_value = actual_value.as_object().unwrap();
        for (scenario, value) in actual_value {
            assert_eq!(
                Some(value),
                expected.get(scenario),
                "legacy golden route table changed for scenario {scenario}"
            );
        }
        assert_eq!(
            actual_value.len(),
            expected.len(),
            "legacy golden scenario set changed"
        );
        panic!("legacy golden route table formatting changed");
    }
}
