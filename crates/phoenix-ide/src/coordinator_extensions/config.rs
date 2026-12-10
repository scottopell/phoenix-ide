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
}

/// One scope's explicit activation of definitions for one identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeActivation {
    pub mcp_servers: BTreeSet<String>,
    pub skills: BTreeSet<String>,
    pub mcp_tools: BTreeMap<String, BTreeSet<String>>,
}

/// Validated contents of one scope's policy file.
#[derive(Debug, Default)]
pub struct ScopeConfig {
    pub servers: BTreeMap<String, McpServerConfig>,
    pub activations: BTreeMap<ProductConversationId, ScopeActivation>,
}

/// A parse diagnostic that never echoes file content: the parser's own message
/// (quoted values redacted, length capped) plus the line number. `toml`'s
/// `Display` renders source excerpts, which can hold credentials from `env`.
fn safe_parse_error(content: &str, error: &toml::de::Error) -> String {
    let mut message = String::new();
    let mut quoted = false;
    for c in error.message().chars() {
        match (c, quoted) {
            ('"', false) => {
                quoted = true;
                message.push_str("\"…\"");
            }
            ('"', true) => quoted = false,
            (_, true) => {}
            (c, false) => message.push(c),
        }
    }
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
    let mut config = ScopeConfig::default();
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
            },
        );
    }
    Ok(config)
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
