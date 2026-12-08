use super::*;
use crate::all_models;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Doc {
    #[serde(rename = "version")]
    _version: Option<u32>,
    access: Option<BTreeMap<String, RawPlan>>,
    routing: Option<RawRouting>,
}

fn parse(content: &str) -> Result<DeclaredAccess, String> {
    let doc: Doc = toml::from_str(content).map_err(|error| error.message().to_owned())?;
    validate_declared_access(doc.access.unwrap_or_default(), doc.routing, &all_models())
}

fn err(content: &str) -> String {
    parse(content).expect_err(&format!("accepted invalid access config:\n{content}"))
}

fn assert_err(content: &str, expected: &str) {
    let error = err(content);
    assert!(
        error.contains(expected),
        "expected '{expected}' in error '{error}' for:\n{content}"
    );
}

fn spec(id: &str) -> ModelSpec {
    all_models()
        .into_iter()
        .find(|spec| spec.id == id)
        .unwrap_or_else(|| panic!("built-in {id}"))
}

fn names(plans: &[AccessPlanName]) -> Vec<&str> {
    plans.iter().map(AccessPlanName::as_str).collect()
}

const GATEWAY: &str = r#"
[access.gw]
auth = { kind = "env", var = "GW_KEY" }
endpoints = { anthropic = "https://gw.example.test/v1/messages", openai_responses = "https://gw.example.test/v1/responses" }
"#;

const HOME_EXAMPLE: &str = r#"version = 1

[access.codex]
auth = { kind = "codex_oauth" }

[access.openai]
auth = { kind = "env", var = "OPENAI_API_KEY" }
endpoints = { openai_responses = "https://api.openai.com/v1/responses" }
models_url = "https://api.openai.com/v1/models"

[access.google]
auth = { kind = "env", var = "GOOGLE_API_KEY", header = "bearer" }
endpoints = { openai_chat_completions = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions" }
models_url = "https://generativelanguage.googleapis.com/v1beta/openai/models"
names = { strip_prefix = "google/" }
include = ["google/*"]

[access.anthropic]
auth = { kind = "env", var = "ANTHROPIC_API_KEY" }
endpoints = { anthropic = "https://api.anthropic.com/v1/messages" }

[routing]
default = ["codex", "anthropic", "google", "openai"]
"#;

const WORK_EXAMPLE: &str = r#"[access.gateway]
auth = { kind = "helper", command = "my-auth-helper token", ttl_ms = 7200000, header = "bearer" }
models_url = "https://gateway.example.test/v1/models"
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

[routing]
default = ["codex", "gateway"]
families = { Google = ["gateway"] }
models = { "gpt-6-luna" = ["gateway", "codex"] }
default_model = "gpt-6.2-sol"
"#;

#[test]
fn home_example_parses_against_builtin_catalog() {
    let access = parse(HOME_EXAMPLE).unwrap();
    assert_eq!(
        names(access.routing().default_order()),
        ["codex", "anthropic", "google", "openai"]
    );
    let codex = access.plan("codex").unwrap();
    assert_eq!(codex.auth_kind(), AuthKind::CodexOauth);
    assert!(codex.statically_serves(&spec("gpt-6.2-sol")));
    assert!(!codex.statically_serves(&spec("claude-sonnet-5-5")));
    let google = access.plan("google").unwrap();
    assert_eq!(google.auth_kind(), AuthKind::Env);
    let gemini = spec("google/gemini-4-neon");
    assert!(google.statically_serves(&gemini));
    assert_eq!(google.request_name(&gemini).as_str(), "gemini-4-neon");
    assert_eq!(gemini.id, "google/gemini-4-neon");
    assert!(!google.statically_serves(&spec("gpt-6.2-sol")));
    let PlanRoute::Provider(route) = google.route() else {
        panic!("google is a provider plan");
    };
    assert_eq!(route.auth().header(), AuthHeader::Bearer);
    assert_eq!(
        route.models_url(),
        Some("https://generativelanguage.googleapis.com/v1beta/openai/models")
    );
    assert!(access
        .plan("openai")
        .unwrap()
        .statically_serves(&spec("gpt-6.2-sol")));
    assert!(access
        .plan("anthropic")
        .unwrap()
        .statically_serves(&spec("claude-sonnet-5-5")));
}

/// The work example verbatim, preceded by the `codex` plan its routing names.
#[test]
fn work_example_parses_against_builtin_catalog() {
    let content = format!("[access.codex]\nauth = {{ kind = \"codex_oauth\" }}\n\n{WORK_EXAMPLE}");
    let access = parse(&content).unwrap();
    let gateway = access.plan("gateway").unwrap();
    assert_eq!(gateway.auth_kind(), AuthKind::Helper);
    let PlanRoute::Provider(route) = gateway.route() else {
        panic!("gateway is a provider plan");
    };
    assert_eq!(
        route.auth(),
        &ProviderAuth::Helper {
            command: "my-auth-helper token".into(),
            ttl_ms: NonZeroU64::new(7_200_000).unwrap(),
            header: AuthHeader::Bearer,
        }
    );
    assert_eq!(gateway.headers()["X-Org"], "eng");
    assert_eq!(route.request_tags()["team"], "ide");
    for (id, expected) in [
        ("claude-sonnet-5-5", "anthropic/claude-sonnet-5-5"),
        ("claude-haiku-5-5", "claude-haiku-5-5"),
        ("gpt-6.2-sol", "openai/gpt-6.2-sol"),
        ("google/gemini-4-neon", "google/gemini-4-neon"),
    ] {
        assert_eq!(gateway.request_name(&spec(id)).as_str(), expected, "{id}");
    }
    let opus = spec("claude-opus-5-5");
    assert_eq!(gateway.output_token_limit(&opus), 64_000);
    assert_eq!(
        access.plan("codex").unwrap().output_token_limit(&opus),
        opus.output_token_limit()
    );
    let routing = access.routing();
    assert_eq!(routing.default_model(), Some("gpt-6.2-sol"));
    assert_eq!(
        names(&routing.order_for("gpt-6-luna", "OpenAI")),
        ["gateway", "codex"]
    );
    assert_eq!(
        names(&routing.order_for("google/gemini-4-neon", "Google")),
        ["gateway", "codex"]
    );
    assert_eq!(
        names(&routing.order_for("claude-sonnet-5-5", "Anthropic")),
        ["codex", "gateway"]
    );
}

#[test]
fn work_example_alone_names_the_undeclared_codex_plan() {
    assert_err(WORK_EXAMPLE, "routing.default: unknown access plan 'codex'");
}

#[test]
fn unknown_and_secret_looking_fields_are_rejected_for_every_auth_kind() {
    let auths = [
        r#"{ kind = "codex_oauth" "#,
        r#"{ kind = "env", var = "K" "#,
        r#"{ kind = "helper", command = "c" "#,
    ];
    for auth in auths {
        let endpoints = if auth.contains("codex_oauth") {
            ""
        } else {
            "endpoints = { anthropic = \"https://gw.example.test/v1/messages\" }\n"
        };
        let valid = format!("[access.p]\nauth = {auth}}}\n{endpoints}");
        parse(&valid).unwrap();
        for secret in ["key", "api_key", "value", "token"] {
            let in_auth = format!("[access.p]\nauth = {auth}, {secret} = \"s\" }}\n{endpoints}");
            assert_err(&in_auth, secret);
            let in_plan = format!("{valid}{secret} = \"s\"\n");
            assert_err(&in_plan, secret);
        }
    }
    assert_err("[access.p]\nauth = { kind = \"keychain\" }\n", "keychain");
    assert_err("[access.p]\nendpoints = {}\n", "auth");
    assert_err(&format!("{GATEWAY}endpoints_typo = 1\n"), "endpoints_typo");
    assert_err(
        "[access.p]\nauth = { kind = \"env\", var = \"K\" }\nendpoints = { anthropc = \"https://x/v1\" }\n",
        "anthropc",
    );
    assert_err(
        "[routing]\ndefualt = []\n[access.c]\nauth = { kind = \"codex_oauth\" }\n",
        "defualt",
    );
}

#[test]
fn at_most_one_codex_oauth_plan() {
    assert_err(
        "[access.a]\nauth = { kind = \"codex_oauth\" }\n[access.b]\nauth = { kind = \"codex_oauth\" }\n",
        "access.b.auth: only one plan may use kind 'codex_oauth' (already used by 'a')",
    );
}

#[test]
fn codex_oauth_rejects_route_fields_but_allows_headers_filters_and_caps() {
    for (field, value) in [
        (
            "endpoints",
            "{ openai_responses = \"https://x.test/v1/responses\" }",
        ),
        ("models_url", "\"https://x.test/v1/models\""),
        ("names", "{ add_prefix = \"openai/\" }"),
        ("request_tags", "{}"),
    ] {
        assert_err(
            &format!("[access.codex]\nauth = {{ kind = \"codex_oauth\" }}\n{field} = {value}\n"),
            &format!("access.codex.{field} is not allowed with auth kind 'codex_oauth'"),
        );
    }
    let access = parse(
        "[access.codex]\nauth = { kind = \"codex_oauth\" }\nheaders = { \"X-Org\" = \"eng\" }\n\
         include = [\"gpt-6*\"]\nexclude = [\"gpt-6-luna\"]\nmax_output_caps = { \"gpt-6.2-sol\" = 1000 }\n",
    )
    .unwrap();
    let codex = access.plan("codex").unwrap();
    assert!(codex.statically_serves(&spec("gpt-6.2-sol")));
    assert!(!codex.statically_serves(&spec("gpt-6-luna")));
    assert!(!codex.statically_serves(&spec("claude-sonnet-5-5")));
    assert_eq!(codex.output_token_limit(&spec("gpt-6.2-sol")), 1000);
}

#[test]
fn plan_names_are_validated_and_mock_is_reserved() {
    assert_err(
        "[access.mock]\nauth = { kind = \"codex_oauth\" }\n",
        "access.mock: 'mock' is reserved",
    );
    let long = format!("a{}", "b".repeat(64));
    for bad in [
        "Gateway",
        "1abc",
        "a b",
        "-a",
        "_a",
        "a.b",
        "",
        long.as_str(),
    ] {
        assert_err(
            &format!("[access.\"{bad}\"]\nauth = {{ kind = \"codex_oauth\" }}\n"),
            "invalid access plan name",
        );
        assert!(AccessPlanName::parse(bad).is_err(), "{bad}");
    }
    let max = format!("a{}", "b".repeat(63));
    for good in ["a", "my-plan_2", max.as_str()] {
        parse(&format!(
            "[access.\"{good}\"]\nauth = {{ kind = \"codex_oauth\" }}\n"
        ))
        .unwrap();
    }
    let mock = AccessPlanName::parse("mock").unwrap();
    assert!(mock.is_mock());
    assert_eq!(mock, AccessPlanName::mock());
    assert_err("", "access must declare at least one plan");
}

#[test]
fn access_plan_name_serde_validates() {
    let name: AccessPlanName = serde_json::from_str("\"gateway\"").unwrap();
    assert_eq!(name.to_string(), "gateway");
    assert_eq!(name.as_ref(), "gateway");
    assert_eq!(serde_json::to_string(&name).unwrap(), "\"gateway\"");
    assert!(serde_json::from_str::<AccessPlanName>("\"Not Valid\"").is_err());
}

#[test]
fn env_and_helper_plans_require_endpoints_and_nonblank_values() {
    for auth in [
        r#"{ kind = "env", var = "K" }"#,
        r#"{ kind = "helper", command = "c" }"#,
    ] {
        for endpoints in ["", "endpoints = {}\n"] {
            assert_err(
                &format!("[access.p]\nauth = {auth}\n{endpoints}"),
                "access.p.endpoints must declare at least one",
            );
        }
        assert_err(
            &format!("[access.p]\nauth = {auth}\nendpoints = {{ anthropic = \"  \" }}\n"),
            "access.p.endpoints.anthropic must not be blank",
        );
        assert_err(
            &format!(
                "[access.p]\nauth = {auth}\nendpoints = {{ anthropic = \"https://gw.test/v1/messages\" }}\nmodels_url = \" \"\n"
            ),
            "access.p.models_url must not be blank",
        );
    }
    for (auth, path) in [
        (
            r#"{ kind = "env", var = " " }"#,
            "access.p.auth.var must not be blank",
        ),
        (
            r#"{ kind = "helper", command = "" }"#,
            "access.p.auth.command must not be blank",
        ),
        (
            r#"{ kind = "helper", command = "c", ttl_ms = 0 }"#,
            "access.p.auth.ttl_ms must be greater than 0",
        ),
        (r#"{ kind = "env", var = "K", header = "basic" }"#, "basic"),
    ] {
        assert_err(
            &format!("[access.p]\nauth = {auth}\nendpoints = {{ anthropic = \"https://gw.test/v1/messages\" }}\n"),
            path,
        );
    }
    let access = parse(
        "[access.p]\nauth = { kind = \"helper\", command = \" run-me \" }\nendpoints = { anthropic = \"https://gw.test/v1/messages\" }\n",
    )
    .unwrap();
    let PlanRoute::Provider(route) = access.plan("p").unwrap().route() else {
        panic!("provider plan");
    };
    assert_eq!(
        route.auth(),
        &ProviderAuth::Helper {
            command: "run-me".into(),
            ttl_ms: NonZeroU64::new(DEFAULT_HELPER_TTL_MS).unwrap(),
            header: AuthHeader::ApiKey,
        }
    );
    assert_eq!(AuthStyle::from(AuthHeader::ApiKey), AuthStyle::ApiKey);
    assert_eq!(AuthStyle::from(AuthHeader::Bearer), AuthStyle::PlainBearer);
}

#[test]
fn header_and_tag_keys_are_validated() {
    for name in [
        "Authorization",
        "authorization",
        "X-API-KEY",
        "x-api-key",
        "api-key",
        "X-Goog-Api-Key",
        "Proxy-Authorization",
    ] {
        assert_err(
            &format!("{GATEWAY}headers = {{ \"{name}\" = \"v\" }}\n"),
            &format!("access.gw.headers: '{name}' carries a credential"),
        );
        assert_err(
            &format!("[access.c]\nauth = {{ kind = \"codex_oauth\" }}\nheaders = {{ \"{name}\" = \"v\" }}\n"),
            "carries a credential",
        );
    }
    assert_err(
        &format!("{GATEWAY}headers = {{ \"X-Org\" = \"a\", \"x-org\" = \"b\" }}\n"),
        "is set more than once",
    );
    assert_err(
        &format!("{GATEWAY}headers = {{ \"bad header\" = \"v\" }}\n"),
        "is not a valid header name",
    );
    assert_err(
        &format!("{GATEWAY}headers = {{ \" \" = \"v\" }}\n"),
        "access.gw.headers: header keys must not be blank",
    );
    assert_err(
        &format!("{GATEWAY}request_tags = {{ \"\" = \"v\" }}\n"),
        "access.gw.request_tags: tag keys must not be blank",
    );
    let access = parse(&format!(
        "{GATEWAY}headers = {{ \" X-Org \" = \" eng \" }}\nrequest_tags = {{ team = \"ide\" }}\n"
    ))
    .unwrap();
    assert_eq!(access.plan("gw").unwrap().headers()["X-Org"], "eng");
}

#[test]
fn request_tags_are_rejected_on_official_provider_urls() {
    for (protocol, url) in [
        ("anthropic", "https://api.anthropic.com/v1/messages"),
        ("openai_responses", "https://api.openai.com/v1/responses"),
        (
            "openai_chat_completions",
            "https://api.openai.com/v1/chat/completions",
        ),
    ] {
        let base = format!(
            "[access.p]\nauth = {{ kind = \"env\", var = \"K\" }}\nendpoints = {{ {protocol} = \"{url}\" }}\n"
        );
        parse(&base).unwrap();
        assert_err(
            &format!("{base}request_tags = {{ team = \"ide\" }}\n"),
            &format!("access.p.request_tags: not allowed because endpoints.{protocol} is an official provider URL"),
        );
        parse(&format!("{base}request_tags = {{}}\n")).unwrap();
    }
    let google = "[access.google]\nauth = { kind = \"env\", var = \"K\" }\n\
        endpoints = { openai_chat_completions = \"https://generativelanguage.googleapis.com/v1beta/openai/chat/completions\" }\n\
        request_tags = { team = \"ide\" }\n";
    parse(google).unwrap();
}

#[test]
fn name_overrides_reference_served_catalog_models() {
    assert_err(
        &format!("{GATEWAY}names = {{ overrides = {{ \"x\" = \"y\" }} }}\n"),
        "access.gw.names.overrides: unknown model 'x'",
    );
    assert_err(
        &format!("{GATEWAY}names = {{ overrides = {{ \"google/gemini-4-neon\" = \"g\" }} }}\n"),
        "access.gw.names.overrides: model 'google/gemini-4-neon' uses a protocol this plan has no endpoint for",
    );
    assert_err(
        &format!("{GATEWAY}names = {{ overrides = {{ \"claude-sonnet-5-5\" = \" \" }} }}\n"),
        "must not be blank",
    );
    for prefix in ["strip_prefix = \"\"", "add_prefix = { anthropic = \" \" }"] {
        assert_err(
            &format!("{GATEWAY}names = {{ {prefix} }}\n"),
            "must not be blank",
        );
    }
    assert!(parse(&format!(
        "{GATEWAY}names = {{ add_prefix = {{ bogus = \"x/\" }} }}\n"
    ))
    .is_err());
    let access = parse(&format!(
        "{GATEWAY}names = {{ add_prefix = \"gw/\", overrides = {{ \"claude-sonnet-5-5\" = \"exact\" }} }}\n"
    ))
    .unwrap();
    let plan = access.plan("gw").unwrap();
    assert_eq!(
        plan.request_name(&spec("claude-sonnet-5-5")).as_str(),
        "exact"
    );
    let haiku = spec("claude-haiku-5-5");
    assert_eq!(
        plan.request_name(&haiku).as_str(),
        format!("gw/{}", haiku.default_request_name.as_str())
    );
    assert_eq!(
        plan.request_name(&spec("gpt-6.2-sol")).as_str(),
        "gw/gpt-6.2-sol"
    );
}

#[test]
fn include_and_exclude_distinguish_exact_and_wildcard_entries() {
    assert_err(
        &format!("{GATEWAY}include = [\"claude-nope\"]\n"),
        "access.gw.include: unknown model 'claude-nope'",
    );
    assert_err(
        &format!("{GATEWAY}exclude = [\"gpt-nope\"]\n"),
        "access.gw.exclude: unknown model 'gpt-nope'",
    );
    assert_err(
        &format!("{GATEWAY}include = []\n"),
        "access.gw.include must not be empty",
    );
    assert_err(
        &format!("{GATEWAY}include = [\"claude-*\", \"claude-*\"]\n"),
        "duplicate entry",
    );
    // A wildcard that matches nothing only warns.
    parse(&format!(
        "{GATEWAY}include = [\"nothing-*\"]\nexclude = [\"zzz*\"]\n"
    ))
    .unwrap();

    let access = parse(&format!(
        "{GATEWAY}include = [\"claude-*\", \"gpt-6.2-sol\"]\nexclude = [\"claude-haiku-*\"]\n"
    ))
    .unwrap();
    let plan = access.plan("gw").unwrap();
    assert!(plan.statically_serves(&spec("claude-sonnet-5-5")));
    assert!(!plan.statically_serves(&spec("claude-haiku-5-5")));
    assert!(plan.statically_serves(&spec("gpt-6.2-sol")));
    assert!(!plan.statically_serves(&spec("gpt-6-luna")));
    // No chat endpoint: never served even when included.
    let access = parse(&format!("{GATEWAY}include = [\"google/*\"]\n")).unwrap();
    assert!(!access
        .plan("gw")
        .unwrap()
        .statically_serves(&spec("google/gemini-4-neon")));
}

#[test]
fn glob_matching_is_anchored_with_star_runs() {
    for (pattern, text, expected) in [
        ("google/*", "google/gemini-4-neon", true),
        ("google/*", "google/", true),
        ("google/*", "xgoogle/a", false),
        ("*-luna", "gpt-6-luna", true),
        ("*-luna", "gpt-6-luna-x", false),
        ("gpt-*-sol", "gpt-6.2-sol", true),
        ("a*a", "a", false),
        ("a*b*c", "abc", true),
        ("a*b*c", "acb", false),
        ("*", "", true),
        ("exact", "exact", true),
        ("exact", "exactly", false),
    ] {
        assert_eq!(glob_matches(pattern, text), expected, "{pattern} vs {text}");
    }
}

#[test]
fn output_caps_must_be_positive_known_and_within_catalog_max() {
    let opus = spec("claude-opus-5-5");
    let max = opus.output_token_limit();
    assert_err(
        &format!("{GATEWAY}max_output_caps = {{ \"nope\" = 10 }}\n"),
        "access.gw.max_output_caps: unknown model 'nope'",
    );
    assert_err(
        &format!("{GATEWAY}max_output_caps = {{ \"claude-opus-5-5\" = 0 }}\n"),
        "must be greater than 0",
    );
    assert_err(
        &format!(
            "{GATEWAY}max_output_caps = {{ \"claude-opus-5-5\" = {} }}\n",
            max + 1
        ),
        "exceeds the catalog max_output_tokens",
    );
    assert!(parse(&format!(
        "{GATEWAY}max_output_caps = {{ \"claude-opus-5-5\" = -1 }}\n"
    ))
    .is_err());
    let access = parse(&format!(
        "{GATEWAY}max_output_caps = {{ \"claude-opus-5-5\" = {max} }}\n"
    ))
    .unwrap();
    assert_eq!(access.plan("gw").unwrap().output_token_limit(&opus), max);
}

const TWO_PLANS: &str = "[access.codex]\nauth = { kind = \"codex_oauth\" }\n\
    [access.gw]\nauth = { kind = \"env\", var = \"K\" }\n\
    endpoints = { anthropic = \"https://gw.test/v1/messages\" }\n\
    [access.alt]\nauth = { kind = \"env\", var = \"K2\" }\n\
    endpoints = { anthropic = \"https://alt.test/v1/messages\" }\n";

#[test]
fn routing_references_and_duplicates_are_validated() {
    for (routing, expected) in [
        (
            "default = [\"nope\"]",
            "routing.default: unknown access plan 'nope'",
        ),
        (
            "default = [\"mock\"]",
            "routing.default: unknown access plan 'mock'",
        ),
        (
            "default = [\"gw\", \"gw\"]",
            "routing.default: duplicate access plan 'gw'",
        ),
        (
            "families = { Nope = [\"gw\"] }",
            "routing.families: unknown family 'Nope'",
        ),
        (
            "families = { Anthropic = [\"nope\"] }",
            "routing.families.\"Anthropic\": unknown access plan 'nope'",
        ),
        (
            "families = { Anthropic = [\"gw\", \"gw\"] }",
            "duplicate access plan 'gw'",
        ),
        (
            "models = { \"nope\" = [\"gw\"] }",
            "routing.models: unknown model 'nope'",
        ),
        (
            "models = { \"claude-sonnet-5-5\" = [\"nope\"] }",
            "routing.models.\"claude-sonnet-5-5\": unknown access plan 'nope'",
        ),
        (
            "models = { \"claude-sonnet-5-5\" = [\"alt\", \"alt\"] }",
            "duplicate access plan 'alt'",
        ),
        (
            "default_model = \"nope\"",
            "routing.default_model: unknown model 'nope'",
        ),
        (
            "default_model = \" \"",
            "routing.default_model must not be blank",
        ),
    ] {
        assert_err(&format!("{TWO_PLANS}[routing]\n{routing}\n"), expected);
    }
}

#[test]
fn routing_precedence_is_models_then_families_then_default() {
    let access = parse(&format!(
        "{TWO_PLANS}[routing]\ndefault = [\"gw\"]\n\
         families = {{ Anthropic = [\"alt\"] }}\n\
         models = {{ \"claude-sonnet-5-5\" = [\"codex\", \"alt\"] }}\n"
    ))
    .unwrap();
    let routing = access.routing();
    // Listed default first, then unlisted declared plans in name order.
    assert_eq!(names(routing.default_order()), ["gw", "alt", "codex"]);
    assert_eq!(
        names(&routing.order_for("claude-sonnet-5-5", "Anthropic")),
        ["codex", "alt", "gw"]
    );
    assert_eq!(
        names(&routing.order_for("claude-haiku-5-5", "Anthropic")),
        ["alt", "gw", "codex"]
    );
    assert_eq!(
        names(&routing.order_for("gpt-6.2-sol", "OpenAI")),
        ["gw", "alt", "codex"]
    );
    let unrouted = parse(TWO_PLANS).unwrap();
    assert_eq!(
        names(unrouted.routing().default_order()),
        ["alt", "codex", "gw"]
    );
    assert_eq!(unrouted.routing().default_model(), None);
}

#[test]
fn connections_accept_declared_plans_and_mock() {
    let access = parse(TWO_PLANS).unwrap();
    for connection in ["codex", "gw", "alt", "mock"] {
        assert!(access.accepts_connection(connection), "{connection}");
    }
    for connection in ["anthropic", "openai_responses", ""] {
        assert!(!access.accepts_connection(connection), "{connection}");
    }
}

#[test]
fn each_legacy_env_var_conflicts_with_access_and_names_its_replacement() {
    assert!(legacy_env_conflicts(|_| None).is_empty());
    assert!(legacy_env_conflicts(|_| Some("  ".into())).is_empty());
    for (var, replacement) in LEGACY_ENV_REPLACEMENTS {
        let conflicts = legacy_env_conflicts(|name| (name == *var).then(|| "value".into()));
        assert_eq!(conflicts, [*var]);
        let message = format_legacy_env_conflicts(&conflicts);
        assert!(
            message.contains(&format!("{var} -> {replacement}")),
            "{message}"
        );
    }
    let all = legacy_env_conflicts(|_| Some("x".into()));
    assert_eq!(all.len(), 10);
    let expected = [
        "LLM_API_KEY_HELPER",
        "LLM_API_KEY_HELPER_TTL_MS",
        "LLM_AUTH_HEADER",
        "LLM_CUSTOM_HEADERS",
        "LLM_REQUEST_TAGS",
        "ANTHROPIC_BASE_URL",
        "OPENAI_BASE_URL",
        "OPENAI_RESPONSES_BASE_URL",
        "OPENAI_CHAT_COMPLETIONS_BASE_URL",
        "PHOENIX_LLM_REQUEST_MODELS",
    ];
    assert_eq!(all, expected);
    for allowed in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "PHOENIX_LLM_MODELS",
        "DEFAULT_MODEL",
        "PHOENIX_ENABLE_MOCK_MODEL",
    ] {
        assert!(legacy_env_conflicts(|name| (name == allowed).then(|| "x".into())).is_empty());
    }
}

#[test]
fn listing_matches_strip_a_leading_models_segment() {
    let gemini = spec("google/gemini-4-neon");
    let request = RequestModelName::from("gemini-4-neon");
    let backend = ModelBackend::OpenAIChatCompletions;
    let listed = |ids: &[&str]| {
        ids.iter()
            .map(|id| (*id).to_owned())
            .collect::<HashSet<_>>()
    };
    assert!(listing_id_matches(
        &listed(&["models/gemini-4-neon", "models/gemini-2.0-flash"]),
        &gemini,
        &request,
        backend
    ));
    assert!(listing_id_matches(
        &listed(&["gemini-4-neon"]),
        &gemini,
        &request,
        backend
    ));
    assert!(listing_id_matches(
        &listed(&["models/google/gemini-4-neon"]),
        &gemini,
        &request,
        backend
    ));
    assert!(listing_id_matches(
        &listed(&["openai/gemini-4-neon"]),
        &gemini,
        &request,
        backend
    ));
    assert!(!listing_id_matches(
        &listed(&["models/gemini-4-carbon", "xmodels/gemini-4-neon"]),
        &gemini,
        &request,
        backend
    ));
}

#[test]
fn output_caps_must_name_a_model_the_plan_serves() {
    assert_err(
        "[access.c]\nauth = { kind = \"codex_oauth\" }\nmax_output_caps = { \"claude-opus-5-5\" = 1000 }\n",
        "access.c.max_output_caps: the plan does not serve model 'claude-opus-5-5'",
    );
}

#[test]
fn retired_model_entries_do_not_fail_validation() {
    let access = parse(&format!(
        "{GATEWAY}include = [\"claude-*\", \"claude-haiku-4-5\"]\nexclude = [\"gpt-6-sol\"]\nnames = {{ overrides = {{ \"claude-haiku-4-5\" = \"anthropic/claude-haiku-4-5-20251001\" }} }}\nmax_output_caps = {{ \"claude-opus-4-8\" = 64000 }}\n\n[routing]\nmodels = {{ \"claude-sonnet-5\" = [\"gw\"] }}\ndefault_model = \"claude-sonnet-5\"\n"
    ))
    .expect("retired IDs are ignored, not fatal");
    assert_eq!(access.routing().default_model(), Some("claude-sonnet-5-5"));
    let plan = access.plan("gw").unwrap();
    let haiku = spec("claude-haiku-5-5");
    assert_eq!(
        plan.request_name(&haiku).as_str(),
        haiku.default_request_name.as_str(),
        "an override for the retired ID must not leak onto its replacement"
    );
    assert!(plan.statically_serves(&haiku));
    assert_err(
        &format!("{GATEWAY}include = [\"claude-nope\"]\n"),
        "access.gw.include: unknown model 'claude-nope'",
    );
}

#[test]
fn include_of_only_retired_models_fails_closed() {
    let access = parse(&format!("{GATEWAY}include = [\"claude-haiku-4-5\"]\n")).unwrap();
    let plan = access.plan("gw").unwrap();
    for model in all_models() {
        assert!(!plan.statically_serves(&model), "{}", model.id);
    }
}
