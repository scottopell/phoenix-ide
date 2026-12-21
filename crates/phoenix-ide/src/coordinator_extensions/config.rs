//! Parsing of one scope's `coordinator-extensions.toml`.
//!
//! Server definitions are inert data. Only an `[extensions."<id>"]` entry in
//! the same file turns one on for a Coordinator identity.

use crate::tools::mcp::{HttpAuth, McpClientManager, McpServerConfig};
use phoenix_core::domain::product_conversation::ProductConversationId;
use phoenix_skills::external::is_valid_extension_name;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

pub const POLICY_FILE_NAME: &str = "coordinator-extensions.toml";
pub const MAX_POLICY_FILE_BYTES: u64 = 64 * 1024;
const SUPPORTED_VERSION: u32 = 1;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    version: u32,
    #[serde(default)]
    mcp_servers: BTreeMap<String, toml::Value>,
    #[serde(default)]
    extensions: BTreeMap<String, RawActivation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawActivation {
    #[serde(default)]
    mcp_servers: Vec<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    mcp_tools: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    native_http_oauth: BTreeMap<String, toml::Value>,
    #[serde(default)]
    named_native_http_oauth: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNativeOAuthServer {
    endpoint: String,
    grant_id: phoenix_db::McpOAuthGrantId,
    tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeOAuthServer {
    pub endpoint: String,
    pub grant_id: phoenix_db::McpOAuthGrantId,
    pub tools: BTreeSet<String>,
}

impl NativeOAuthServer {
    #[must_use]
    pub fn allows_tool(&self, tool: &str) -> bool {
        self.tools.contains(tool)
    }
}

/// One scope's explicit activation of definitions for one identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeActivation {
    pub mcp_servers: BTreeSet<String>,
    pub skills: BTreeSet<String>,
    pub mcp_tools: BTreeMap<String, BTreeSet<String>>,
    pub native_oauth: BTreeMap<String, NativeOAuthServer>,
    pub named_native_oauth: BTreeMap<String, NativeOAuthServer>,
}

/// Validated contents of one scope's policy file.
#[derive(Debug, Default)]
pub struct ScopeConfig {
    pub servers: BTreeMap<String, McpServerConfig>,
    pub declared_server_names: BTreeSet<String>,
    pub activations: BTreeMap<ProductConversationId, ScopeActivation>,
}

/// A parse diagnostic that never echoes file content. `toml`'s `Display`
/// renders source excerpts, and its message embeds offending values and key
/// names in double quotes (Debug-escaped, so a value may contain `\"`) or
/// backticks. Only the message text before the first quote or backtick is kept,
/// plus the line number.
fn safe_parse_error(content: &str, error: &toml::de::Error) -> String {
    let message: String = error
        .message()
        .chars()
        .take_while(|c| !matches!(c, '"' | '`' | '\''))
        .collect();
    let message = message.trim_end_matches([' ', ':', ',']).to_string();
    let message: String = message.chars().take(240).collect();
    match error.span() {
        Some(span) => {
            let line = content
                .as_bytes()
                .iter()
                .take(span.start)
                .filter(|byte| **byte == b'\n')
                .count()
                + 1;
            format!("invalid TOML at line {line}: {message}")
        }
        None => format!("invalid TOML: {message}"),
    }
}

/// Parse `content`; entry-level problems are recorded in `diagnostics` and
/// drop only that entry.
///
/// # Errors
/// Structural problems (TOML syntax, unknown fields, unsupported version).
pub fn parse_scope(content: &str, diagnostics: &mut Vec<String>) -> Result<ScopeConfig, String> {
    let raw: RawFile =
        toml::from_str(content).map_err(|error| safe_parse_error(content, &error))?;
    if raw.version != SUPPORTED_VERSION {
        return Err(format!("unsupported version {}", raw.version));
    }
    let mut config = ScopeConfig {
        declared_server_names: raw.mcp_servers.keys().cloned().collect(),
        ..ScopeConfig::default()
    };
    for (name, entry) in raw.mcp_servers {
        match parse_server(&name, &entry) {
            Ok(server) => {
                config.servers.insert(name, server);
            }
            Err(reason) => diagnostics.push(format!("MCP server '{name}' dropped: {reason}")),
        }
    }
    for (id, activation) in raw.extensions {
        let identity = match ProductConversationId::parse(id.clone()) {
            Ok(identity) => identity,
            Err(error) => {
                diagnostics.push(format!("extensions entry '{id}' dropped: {error}"));
                continue;
            }
        };
        let tools_without_server = activation
            .mcp_tools
            .keys()
            .find(|server| !activation.mcp_servers.contains(*server));
        if let Some(server) = tools_without_server {
            diagnostics.push(format!(
                "extensions entry '{id}' dropped: mcp_tools names '{server}', which it does not activate"
            ));
            continue;
        }
        config.activations.insert(
            identity,
            ScopeActivation {
                mcp_servers: activation.mcp_servers.into_iter().collect(),
                skills: activation.skills.into_iter().collect(),
                mcp_tools: activation
                    .mcp_tools
                    .into_iter()
                    .map(|(server, tools)| (server, tools.into_iter().collect()))
                    .collect(),
                native_oauth: parse_native_oauth(activation.native_http_oauth, diagnostics),
                named_native_oauth: parse_native_oauth(
                    activation.named_native_http_oauth,
                    diagnostics,
                ),
            },
        );
    }
    Ok(config)
}

fn parse_native_oauth(
    servers: BTreeMap<String, toml::Value>,
    diagnostics: &mut Vec<String>,
) -> BTreeMap<String, NativeOAuthServer> {
    let mut validated = BTreeMap::new();
    for (name, value) in servers {
        if !is_valid_extension_name(&name) {
            diagnostics.push("native OAuth reference dropped: invalid server name".into());
            continue;
        }
        let Ok(server) = value.try_into::<RawNativeOAuthServer>() else {
            diagnostics.push(format!(
                "native OAuth reference '{name}' dropped: malformed entry"
            ));
            continue;
        };
        if !reqwest::Url::parse(&server.endpoint)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
            || server.tools.is_empty()
            || !server.tools.iter().all(|tool| valid_tool_name(tool))
        {
            diagnostics.push(format!(
                "native OAuth reference '{name}' dropped: invalid HTTP endpoint or tool allowlist"
            ));
            continue;
        }
        validated.insert(
            name,
            NativeOAuthServer {
                endpoint: server.endpoint,
                grant_id: server.grant_id,
                tools: server.tools.into_iter().collect(),
            },
        );
    }
    validated
}

pub(super) fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn parse_server(name: &str, entry: &toml::Value) -> Result<McpServerConfig, String> {
    if !is_valid_extension_name(name) {
        return Err("name must be lowercase letters, digits and hyphens".into());
    }
    let json = serde_json::to_value(entry).map_err(|e| e.to_string())?;
    let config = McpClientManager::parse_server_entry(name, &json)
        .ok_or_else(|| "not a usable stdio or HTTP server definition".to_string())?;
    if matches!(
        config,
        McpServerConfig::Http {
            auth: HttpAuth::OAuth(_),
            ..
        }
    ) {
        return Err("OAuth-authorized servers are not supported for Coordinator extensions".into());
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_definitions_and_activations() {
        let mut diags = Vec::new();
        let config = parse_scope(
            r#"
version = 1
[mcp_servers.mock]
command = "/bin/mock"
args = ["--x"]
env = { A = "b" }
[mcp_servers.remote]
type = "http"
url = "http://127.0.0.1:1/mcp"
[extensions."coord-1"]
mcp_servers = ["mock"]
skills = ["tidy"]
mcp_tools = { mock = ["echo"] }
"#,
            &mut diags,
        )
        .unwrap();
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(config.servers.len(), 2);
        let id = ProductConversationId::parse("coord-1").unwrap();
        let act = &config.activations[&id];
        assert!(act.mcp_servers.contains("mock"));
        assert!(act.skills.contains("tidy"));
        assert!(act.mcp_tools["mock"].contains("echo"));
    }

    #[test]
    fn native_oauth_entries_are_typed_and_invalid_entries_are_dropped_individually() {
        let mut diags = Vec::new();
        let config = parse_scope(
            r#"
version = 1
[extensions."coord-1".native_http_oauth.trusted]
endpoint = "https://oauth.example/mcp"
grant_id = "00000000-0000-0000-0000-000000000001"
tools = ["read", "write"]
[extensions."coord-1".native_http_oauth.invalid]
endpoint = "https://oauth.example/mcp"
grant_id = "not-a-uuid"
tools = ["read"]
[extensions."coord-1".native_http_oauth.empty]
endpoint = "https://oauth.example/mcp"
grant_id = "00000000-0000-0000-0000-000000000001"
tools = []
[extensions."coord-1".native_http_oauth."bad__name"]
endpoint = "https://oauth.example/mcp"
grant_id = "00000000-0000-0000-0000-000000000001"
tools = ["read"]
[extensions."coord-1".native_http_oauth.wildcard]
endpoint = "https://oauth.example/mcp"
grant_id = "00000000-0000-0000-0000-000000000001"
tools = ["read", "*"]
"#,
            &mut diags,
        )
        .unwrap();
        let identity = ProductConversationId::parse("coord-1").unwrap();
        let servers = &config.activations[&identity].native_oauth;
        assert_eq!(servers.len(), 1);
        assert_eq!(servers["trusted"].endpoint, "https://oauth.example/mcp");
        assert!(servers["trusted"].allows_tool("read"));
        assert!(!servers["trusted"].allows_tool("admin"));
        assert_eq!(diags.len(), 4, "{diags:?}");
        assert!(diags.iter().all(|line| !line.contains("https://")));
    }

    #[test]
    fn structural_problems_reject_the_file() {
        for bad in [
            "version = 2",
            "version = 1\nsurprise = true",
            "not toml [",
            "version = 1\n[extensions.\"a\"]\nunknown = 1",
            "",
        ] {
            assert!(parse_scope(bad, &mut Vec::new()).is_err(), "{bad}");
        }
    }

    #[test]
    fn entry_problems_drop_only_the_entry() {
        let mut diags = Vec::new();
        let config = parse_scope(
            r#"
version = 1
[mcp_servers.ok]
command = "/bin/ok"
[mcp_servers.Bad_Name]
command = "/bin/x"
[mcp_servers."a__b"]
command = "/bin/x"
[mcp_servers.nothing]
args = []
[mcp_servers.oauth]
type = "http"
url = "http://127.0.0.1:1/mcp"
oauth = true
[extensions."a"]
mcp_servers = ["ok"]
mcp_tools = { other = ["t"] }
[extensions."b"]
mcp_servers = ["ok"]
"#,
            &mut diags,
        )
        .unwrap();
        assert_eq!(config.servers.keys().collect::<Vec<_>>(), ["ok"]);
        assert_eq!(config.activations.len(), 1);
        assert_eq!(diags.len(), 5, "{diags:?}");
    }
}
