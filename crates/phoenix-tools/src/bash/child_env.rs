//! Explicit environment for Work-authority bash children (REQ-BASH-019).

use std::ffi::{OsStr, OsString};

/// Non-secret variables copied from the server process when present.
pub(crate) const BASH_ENV_PASSTHROUGH: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "TMPDIR",
    "TERM",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "SSH_AUTH_SOCK",
    "SSH_CONNECTION",
    "XDG_RUNTIME_DIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
];

/// Operator-chosen extra variable names, comma separated.
pub(crate) const BASH_ENV_PASSTHROUGH_VAR: &str = "PHOENIX_BASH_ENV_PASSTHROUGH";

/// Local Phoenix API credential documented for Coordinator API recipes.
pub(crate) const COORDINATOR_API_CREDENTIAL_VAR: &str = "PHOENIX_PASSWORD";

/// Credentials a bash child receives beyond the passthrough set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BashCredentialGrant {
    None,
    LocalPhoenixApi,
}

/// Build the child environment from the current server process environment.
pub(crate) fn bash_child_env(grant: BashCredentialGrant) -> Vec<(OsString, OsString)> {
    bash_child_env_from(grant, |key| std::env::var_os(key))
}

fn bash_child_env_from(
    grant: BashCredentialGrant,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let extra: Vec<String> = lookup(BASH_ENV_PASSTHROUGH_VAR)
        .as_deref()
        .and_then(OsStr::to_str)
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty() && !name.contains('='))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let credential = match grant {
        BashCredentialGrant::None => None,
        BashCredentialGrant::LocalPhoenixApi => Some(COORDINATOR_API_CREDENTIAL_VAR),
    };
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    let names = BASH_ENV_PASSTHROUGH
        .iter()
        .copied()
        .chain(extra.iter().map(String::as_str))
        .chain(credential);
    for name in names {
        if env.iter().any(|(key, _)| key == name) {
            continue;
        }
        if let Some(value) = lookup(name) {
            env.push((name.into(), value));
        }
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), OsString::from(*v)))
            .collect();
        move |key| map.get(key).cloned()
    }

    fn keys(env: &[(OsString, OsString)]) -> Vec<String> {
        env.iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect()
    }

    const SERVER: &[(&str, &str)] = &[
        ("HOME", "/Users/u"),
        ("PATH", "/usr/bin"),
        ("TMPDIR", "/var/folders/x"),
        ("SSH_AUTH_SOCK", "/tmp/agent"),
        ("PHOENIX_PASSWORD", "server-secret"),
        ("OPENAI_API_KEY", "sk-secret"),
        ("ANTHROPIC_API_KEY", "sk-ant-secret"),
        ("LLM_API_KEY_HELPER", "helper-cmd"),
        ("PHOENIX_DB_PATH", "/Users/u/.phoenix-ide/prod.db"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://otel"),
        ("GITHUB_TOKEN", "ghp-secret"),
    ];

    #[test]
    fn ordinary_bash_receives_only_passthrough_vars() {
        let env = bash_child_env_from(BashCredentialGrant::None, lookup(SERVER));
        assert_eq!(keys(&env), ["HOME", "PATH", "TMPDIR", "SSH_AUTH_SOCK"]);
    }

    #[test]
    fn coordinator_grant_adds_only_the_local_api_credential() {
        let env = bash_child_env_from(BashCredentialGrant::LocalPhoenixApi, lookup(SERVER));
        assert_eq!(
            keys(&env),
            [
                "HOME",
                "PATH",
                "TMPDIR",
                "SSH_AUTH_SOCK",
                "PHOENIX_PASSWORD"
            ]
        );
        assert!(!keys(&env).iter().any(|k| k.contains("API_KEY")));
    }

    #[test]
    fn coordinator_grant_without_configured_password_adds_nothing() {
        let env = bash_child_env_from(
            BashCredentialGrant::LocalPhoenixApi,
            lookup(&[("HOME", "/h")]),
        );
        assert_eq!(keys(&env), ["HOME"]);
    }

    #[test]
    fn operator_passthrough_names_extend_the_set_without_duplicates() {
        let env = bash_child_env_from(
            BashCredentialGrant::None,
            lookup(&[
                ("HOME", "/h"),
                ("GOPATH", "/go"),
                (
                    "PHOENIX_BASH_ENV_PASSTHROUGH",
                    " GOPATH, ,HOME,BAD=X,MISSING ",
                ),
            ]),
        );
        assert_eq!(keys(&env), ["HOME", "GOPATH"]);
    }

    #[test]
    fn passthrough_list_names_no_secret_bearing_variable() {
        for name in BASH_ENV_PASSTHROUGH {
            let upper = name.to_ascii_uppercase();
            for marker in ["KEY", "TOKEN", "SECRET", "PASSWORD", "PHOENIX_"] {
                assert!(!upper.contains(marker), "{name} looks secret-bearing");
            }
        }
    }
}
