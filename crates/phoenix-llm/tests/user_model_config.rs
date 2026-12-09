use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use phoenix_core::runtime_env::PhoenixRuntimeEnvironment;
use phoenix_llm::{LlmConfig, ModelRegistry};

fn write_model(path: &Path, id: &str) {
    std::fs::write(
        path,
        format!(
            "version=1\n[[models]]\nid='{id}'\nbackend='openai_chat_completions'\n\
             description='Startup test model'\ncontext_window=1000\nmax_output_tokens=100\n\
             recommended=false\nsupports_tool_search=false\n"
        ),
    )
    .unwrap();
}

fn startup(root: &Path, environment_models: Option<&str>) -> Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "startup_probe", "--nocapture"])
        .env_clear()
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("PHOENIX_TEST_MODEL_CONFIG_PROBE", "1")
        .env("OPENAI_API_KEY", "test-only-not-a-credential");
    if let Some(models) = environment_models {
        command.env("PHOENIX_LLM_MODELS", models);
    }
    command.output().unwrap()
}

#[test]
fn startup_probe() {
    let Ok(_) = std::env::var("PHOENIX_TEST_MODEL_CONFIG_PROBE") else {
        return;
    };
    let config = LlmConfig::from_env(Arc::new(PhoenixRuntimeEnvironment::detect()));
    assert_eq!(config.external_models.len(), 1);
    let model = &config.external_models[0].id;
    assert!(ModelRegistry::new(&config).get(model).is_some());
    println!("REGISTERED_MODEL={model}");
}

#[test]
fn restart_loads_edited_toml_with_the_same_process_environment() {
    // REQ-LLM-003c: registry construction, not only the file parser, reads edits.
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("phoenix-ide");
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("config.toml");
    write_model(&path, "first-model");
    let first = startup(root.path(), None);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(String::from_utf8_lossy(&first.stdout).contains("REGISTERED_MODEL=first-model"));
    write_model(&path, "second-model");
    let second = startup(root.path(), None);
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(String::from_utf8_lossy(&second.stdout).contains("REGISTERED_MODEL=second-model"));

    let conflict = startup(root.path(), Some("[]"));
    assert!(!conflict.status.success());
    let error = String::from_utf8_lossy(&conflict.stderr);
    assert!(error.contains("PHOENIX_LLM_MODELS"));
    assert!(error.contains(path.to_str().unwrap()));
}

#[test]
fn startup_llm_toml_probe() {
    let Ok(_) = std::env::var("PHOENIX_TEST_LLM_TOML_PROBE") else {
        return;
    };
    let config = LlmConfig::from_env(Arc::new(PhoenixRuntimeEnvironment::detect()));
    assert!(config.credential_helper.is_some());
    assert_eq!(config.auth_style, phoenix_llm::AuthStyle::PlainBearer);
    assert_eq!(
        config.openai_chat_completions_base_url.as_deref(),
        Some("https://gateway.example.test/v1/chat/completions")
    );
    assert_eq!(
        config.default_model.as_deref(),
        std::env::var("EXPECTED_DEFAULT_MODEL").ok().as_deref()
    );
    assert_eq!(
        config.custom_headers,
        vec![("X-Gateway".to_string(), "phoenix".to_string())]
    );
    assert_eq!(
        config.request_tags.get("team").map(String::as_str),
        Some("ide")
    );
    let registry = ModelRegistry::new(&config);
    assert!(registry.get("google/gemini-4-neon").is_some());
}

#[test]
fn llm_toml_populates_from_env_and_env_overrides_per_field() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("phoenix-ide");
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("config.toml");
    std::fs::write(
        &path,
        r#"
version = 1

[llm]
api_key_helper = "echo test-token"
auth_header = "bearer"
default_model = "google/gemini-4-neon"
openai_chat_completions_base_url = "https://gateway.example.test/v1/chat/completions"

[llm.custom_headers]
X-Gateway = "phoenix"

[llm.request_tags]
team = "ide"
"#,
    )
    .unwrap();

    // Pure TOML config (simulates Finder-launched Phoenix.app with no shell env)
    let toml_only = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "startup_llm_toml_probe", "--nocapture"])
        .env_clear()
        .env("HOME", root.path())
        .env("XDG_CONFIG_HOME", root.path())
        .env("PHOENIX_TEST_LLM_TOML_PROBE", "1")
        .env("EXPECTED_DEFAULT_MODEL", "google/gemini-4-neon")
        .output()
        .unwrap();
    assert!(
        toml_only.status.success(),
        "{}",
        String::from_utf8_lossy(&toml_only.stderr)
    );

    // Env overrides DEFAULT_MODEL while inheriting helper, URL, headers, tags from TOML;
    // whitespace-only helper/URL env vars fall back to TOML and padded bearer is trimmed.
    let env_override = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "startup_llm_toml_probe", "--nocapture"])
        .env_clear()
        .env("HOME", root.path())
        .env("XDG_CONFIG_HOME", root.path())
        .env("PHOENIX_TEST_LLM_TOML_PROBE", "1")
        .env("LLM_API_KEY_HELPER", "   ")
        .env("OPENAI_CHAT_COMPLETIONS_BASE_URL", "  ")
        .env("LLM_AUTH_HEADER", " bearer ")
        .env("DEFAULT_MODEL", " claude-sonnet-5-5 ")
        .env("EXPECTED_DEFAULT_MODEL", "claude-sonnet-5-5")
        .output()
        .unwrap();
    assert!(
        env_override.status.success(),
        "{}",
        String::from_utf8_lossy(&env_override.stderr)
    );
}

#[test]
fn invalid_toml_request_models_fails_even_when_env_override_is_set() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("phoenix-ide");
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("config.toml");
    std::fs::write(
        &path,
        r#"
version = 1

[llm]
api_key_helper = "echo test-token"

[llm.request_models.codex]
"gpt-6.2-sol" = ""
"#,
    )
    .unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "startup_llm_toml_probe", "--nocapture"])
        .env_clear()
        .env("HOME", root.path())
        .env("XDG_CONFIG_HOME", root.path())
        .env("PHOENIX_TEST_LLM_TOML_PROBE", "1")
        .env("PHOENIX_LLM_REQUEST_MODELS", "{}")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("llm.request_models"),
        "expected path-specific llm.request_models error, got: {stderr}"
    );
    assert!(
        stderr.contains(path.to_str().unwrap()),
        "expected config path in error, got: {stderr}"
    );
}

#[test]
fn validate_user_config_file_rejects_unknown_request_model_alias_and_accepts_valid() {
    let root = tempfile::tempdir().unwrap();
    let bad_path = root.path().join("bad.toml");
    std::fs::write(
        &bad_path,
        r#"
version = 1

[llm]
api_key_helper = "echo tok"

[llm.request_models.anthropic]
"definitely-not-a-configured-model" = "gateway-model"
"#,
    )
    .unwrap();

    let err = phoenix_llm::validate_user_config_file(&bad_path, None).unwrap_err();
    assert!(
        err.contains("llm.request_models"),
        "unexpected error: {err}"
    );
    assert!(
        err.contains("definitely-not-a-configured-model"),
        "unexpected error: {err}"
    );

    let good_path = root.path().join("good.toml");
    std::fs::write(
        &good_path,
        r#"
version = 1

[llm]
api_key_helper = "echo tok"

[llm.request_models.openai_chat_completions]
"google/gemini-4-neon" = "google/gemini-4-neon"
"#,
    )
    .unwrap();
    phoenix_llm::validate_user_config_file(&good_path, None).unwrap();
}

const ACCESS_CONFIG: &str = r#"
version = 1

[access.codex]
auth = { kind = "codex_oauth" }

[access.gateway]
auth = { kind = "env", var = "GATEWAY_KEY_FOR_TEST" }
endpoints = { anthropic = "https://gateway.example.test/v1/messages" }

[routing]
default = ["gateway", "codex"]
default_model = "claude-sonnet-5-5"
"#;

#[test]
fn startup_access_probe() {
    let Ok(_) = std::env::var("PHOENIX_TEST_ACCESS_PROBE") else {
        return;
    };
    let config = LlmConfig::from_env(Arc::new(PhoenixRuntimeEnvironment::detect()));
    let access = config.access.as_ref().expect("declared access is stored");
    assert!(access.plan("gateway").is_some());
    assert_eq!(
        config.default_model.as_deref(),
        std::env::var("EXPECTED_DEFAULT_MODEL").ok().as_deref()
    );
    println!("ACCESS_PLANS={}", access.plans().len());
}

fn access_startup(root: &Path, extra: &[(&str, &str)]) -> Output {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "startup_access_probe", "--nocapture"])
        .env_clear()
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("PHOENIX_TEST_ACCESS_PROBE", "1")
        .env("EXPECTED_DEFAULT_MODEL", "claude-sonnet-5-5")
        // Keys and mock flag stay valid alongside [access].
        .env("ANTHROPIC_API_KEY", "test-only-not-a-credential")
        .env("OPENAI_API_KEY", "test-only-not-a-credential")
        .env("PHOENIX_ENABLE_MOCK_MODEL", "1");
    for (name, value) in extra {
        command.env(name, value);
    }
    command.output().unwrap()
}

#[test]
fn declared_access_loads_and_rejects_each_legacy_env_var_at_startup() {
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("phoenix-ide");
    std::fs::create_dir(&directory).unwrap();
    std::fs::write(directory.join("config.toml"), ACCESS_CONFIG).unwrap();

    let ok = access_startup(root.path(), &[("LLM_API_KEY_HELPER", "   ")]);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert!(String::from_utf8_lossy(&ok.stdout).contains("ACCESS_PLANS=2"));

    let overridden = access_startup(
        root.path(),
        &[
            ("DEFAULT_MODEL", "gpt-6.2-sol"),
            ("EXPECTED_DEFAULT_MODEL", "gpt-6.2-sol"),
        ],
    );
    assert!(
        overridden.status.success(),
        "{}",
        String::from_utf8_lossy(&overridden.stderr)
    );

    for (var, replacement) in phoenix_llm::access::LEGACY_ENV_REPLACEMENTS {
        let output = access_startup(root.path(), &[(var, "set")]);
        assert!(!output.status.success(), "{var} was accepted with [access]");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("{var} -> {replacement}")),
            "{var}: {stderr}"
        );
    }
    let both = access_startup(
        root.path(),
        &[("ANTHROPIC_BASE_URL", "x"), ("LLM_REQUEST_TAGS", "a=b")],
    );
    let stderr = String::from_utf8_lossy(&both.stderr);
    assert!(stderr.contains("ANTHROPIC_BASE_URL") && stderr.contains("LLM_REQUEST_TAGS"));
}

#[test]
fn validate_user_config_file_checks_worker_connections_against_declared_plans() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let workers = |connection: &str| {
        format!(
            "{ACCESS_CONFIG}\n[agents.reviewer]\ndescription = 'Review'\ninstructions = 'Find defects'\n\
             execution = [{{ model = 'claude-sonnet-5-5', connection = 'gateway' }}]\n\
             [tiers.fast]\nexecution = [{{ model = 'gpt-6-luna', connection = 'codex' }}, \
             {{ model = 'mock', connection = '{connection}' }}]\n"
        )
    };
    for accepted in ["mock", "gateway", "codex"] {
        std::fs::write(&path, workers(accepted)).unwrap();
        phoenix_llm::validate_user_config_file(&path, None).unwrap();
    }
    std::fs::write(&path, workers("anthropic")).unwrap();
    let error = phoenix_llm::validate_user_config_file(&path, None).unwrap_err();
    assert!(
        error.contains(
            "tiers.fast.execution[1].connection: 'anthropic' is not a declared access plan"
        ),
        "{error}"
    );
    assert!(error.contains(path.to_str().unwrap()), "{error}");

    let agent_error = format!(
        "{ACCESS_CONFIG}\n[agents.reviewer]\ndescription = 'Review'\ninstructions = 'Find defects'\n\
         execution = [{{ model = 'claude-sonnet-5-5', connection = 'openai_responses' }}]\n"
    );
    std::fs::write(&path, agent_error).unwrap();
    let error = phoenix_llm::validate_user_config_file(&path, None).unwrap_err();
    assert!(
        error.contains("agents.reviewer.execution[0].connection: 'openai_responses'"),
        "{error}"
    );

    // Legacy mode keeps accepting any connection name.
    std::fs::write(
        &path,
        "version = 1\n[tiers.fast]\nexecution = [{ model = 'x', connection = 'anything' }]\n",
    )
    .unwrap();
    phoenix_llm::validate_user_config_file(&path, None).unwrap();

    // Schema, mixing and reference errors surface with the file path.
    for (content, expected) in [
        (
            format!("{ACCESS_CONFIG}\n[llm]\napi_key_helper = 'x'\n"),
            "[access] and [llm] cannot be combined",
        ),
        (
            ACCESS_CONFIG.replace("\"gateway\", \"codex\"", "\"gateway\", \"nope\""),
            "routing.default: unknown access plan 'nope'",
        ),
        (
            ACCESS_CONFIG.replace("var = \"GATEWAY_KEY_FOR_TEST\"", "key = \"sk-secret\""),
            "key",
        ),
    ] {
        std::fs::write(&path, content).unwrap();
        let error = phoenix_llm::validate_user_config_file(&path, None).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn validate_user_config_file_checks_connectivity_probe() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let with_probe =
        |probe: &str| format!("{ACCESS_CONFIG}\n[access.gateway.connectivity_probe]\n{probe}\n");
    std::fs::write(
        &path,
        with_probe("kind = 'http'\nurl = 'https://gateway.example.test/health'\nmessage = 'Connect the VPN.'"),
    )
    .unwrap();
    phoenix_llm::validate_user_config_file(&path, None).unwrap();

    for (probe, expected) in [
        (
            "kind = 'http'\nurl = 'https://user:pw@gateway.example.test/health'",
            "access.gateway.connectivity_probe.url must not contain user:password@",
        ),
        (
            "kind = 'tcp'\naddress = 'gateway.example.test:443'\ntimeout_ms = 50",
            "access.gateway.connectivity_probe.timeout_ms must be between 100 and 10000",
        ),
        (
            "kind = 'command'\ncommand = 'true'\nexpect_status = [200]",
            "expect_status",
        ),
    ] {
        std::fs::write(&path, with_probe(probe)).unwrap();
        let error = phoenix_llm::validate_user_config_file(&path, None).unwrap_err();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains(path.to_str().unwrap()), "{error}");
        assert!(!error.contains("user:pw"), "{error}");
    }
}
