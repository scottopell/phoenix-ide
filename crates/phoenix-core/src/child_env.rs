//! Explicit environment for agent-reachable child processes (REQ-BASH-019,
//! REQ-MCP-021): Work bash and stdio MCP servers.

use std::ffi::{OsStr, OsString};

/// Non-secret variables copied from the server process when present.
pub const CHILD_ENV_PASSTHROUGH: &[&str] = &[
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
pub const CHILD_ENV_PASSTHROUGH_VAR: &str = "PHOENIX_CHILD_ENV_PASSTHROUGH";

/// Passthrough set plus `granted` names, read from the server process environment.
#[must_use]
pub fn child_env(granted: &[&str]) -> Vec<(OsString, OsString)> {
    child_env_from(granted, |key| std::env::var_os(key))
}

/// [`child_env`] against an arbitrary lookup.
pub fn child_env_from(
    granted: &[&str],
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let extra: Vec<String> = lookup(CHILD_ENV_PASSTHROUGH_VAR)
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
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    let names = CHILD_ENV_PASSTHROUGH
        .iter()
        .copied()
        .chain(extra.iter().map(String::as_str))
        .chain(granted.iter().copied());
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
    fn ungranted_child_receives_only_passthrough_vars() {
        let env = child_env_from(&[], lookup(SERVER));
        assert_eq!(keys(&env), ["HOME", "PATH", "TMPDIR", "SSH_AUTH_SOCK"]);
    }

    #[test]
    fn granted_names_are_added_only_when_configured() {
        let env = child_env_from(&["PHOENIX_PASSWORD"], lookup(SERVER));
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
        let env = child_env_from(&["PHOENIX_PASSWORD"], lookup(&[("HOME", "/h")]));
        assert_eq!(keys(&env), ["HOME"]);
    }

    #[test]
    fn operator_passthrough_names_extend_the_set_without_duplicates() {
        let env = child_env_from(
            &[],
            lookup(&[
                ("HOME", "/h"),
                ("GOPATH", "/go"),
                (
                    "PHOENIX_CHILD_ENV_PASSTHROUGH",
                    " GOPATH, ,HOME,BAD=X,MISSING ",
                ),
            ]),
        );
        assert_eq!(keys(&env), ["HOME", "GOPATH"]);
    }

    #[test]
    fn passthrough_list_names_no_secret_bearing_variable() {
        for name in CHILD_ENV_PASSTHROUGH {
            let upper = name.to_ascii_uppercase();
            for marker in ["KEY", "TOKEN", "SECRET", "PASSWORD", "PHOENIX_"] {
                assert!(!upper.contains(marker), "{name} looks secret-bearing");
            }
        }
    }
}
