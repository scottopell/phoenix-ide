//! The opt-in broker's only policy source. No ordinary MCP configuration participates.

use super::local::socket_address;
use crate::coordinator_extensions::{PathTrust, TrustError};
use phoenix_db::McpOAuthGrantId;
use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use subtle::{ConditionallySelectable as _, ConstantTimeEq as _};

const FILE: &str = "mcp-broker.toml";
const MAX_BYTES: usize = 64 * 1024;
type Verifier = [u8; 32];

#[derive(Debug, thiserror::Error)]
pub(crate) enum PolicyError {
    #[error("broker user config location unavailable")]
    ConfigRoot,
    #[error("unsafe or unreadable broker configuration")]
    Untrusted,
    #[error("invalid mcp-broker.toml at line {0}")]
    Syntax(usize),
    #[error("unsupported broker configuration version")]
    Version,
    #[error("invalid broker socket path")]
    SocketPath,
    #[error("invalid broker server definition")]
    Server,
    #[error("invalid broker client definition")]
    Client,
    #[error("invalid broker tool grant")]
    Grant,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Denial {
    Unauthenticated,
    Denied,
}

pub(crate) struct Policy {
    socket_path: PathBuf,
    servers: BTreeMap<String, Server>,
    clients: Vec<Client>,
}

pub(crate) struct AuthorizedGrant<'a> {
    pub(crate) principal: &'a str,
    pub(crate) alias: &'a str,
    pub(crate) endpoint: &'a Url,
    pub(crate) slot: &'a str,
    pub(crate) scopes: &'a BTreeSet<String>,
    pub(crate) grant_id: &'a McpOAuthGrantId,
    pub(crate) tools: &'a BTreeSet<String>,
}

struct Server {
    endpoint: Url,
    slot: String,
    scopes: BTreeSet<String>,
}

struct Client {
    principal: String,
    verifier: Verifier,
    grants: BTreeMap<String, ToolGrant>,
}

struct ToolGrant {
    grant_id: McpOAuthGrantId,
    tools: BTreeSet<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u32,
    enabled: bool,
    socket_path: Option<PathBuf>,
    #[serde(default)]
    servers: BTreeMap<String, ServerConfig>,
    #[serde(default)]
    clients: BTreeMap<String, ClientConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerConfig {
    endpoint: String,
    slot: String,
    scopes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientConfig {
    token_sha256: String,
    grants: BTreeMap<String, GrantConfig>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantConfig {
    grant_id: String,
    tools: Vec<String>,
}

impl Policy {
    pub(crate) fn load() -> Result<Option<Self>, PolicyError> {
        let config_path = phoenix_agents::config_path().map_err(|_| PolicyError::ConfigRoot)?;
        let root = config_path.parent().ok_or(PolicyError::ConfigRoot)?;
        Self::load_from(root, &PathTrust::production())
    }

    fn load_from(root: &Path, trust: &PathTrust) -> Result<Option<Self>, PolicyError> {
        match trust
            .resolve_dir(root)
            .and_then(|root| trust.read_file(&root, FILE, MAX_BYTES as u64))
        {
            Ok(content) => Self::parse(&content),
            Err(TrustError::Missing) => Ok(None),
            Err(TrustError::Unsafe(_)) => Err(PolicyError::Untrusted),
        }
    }

    pub(crate) fn parse(content: &str) -> Result<Option<Self>, PolicyError> {
        if content.len() > MAX_BYTES {
            return Err(PolicyError::Untrusted);
        }
        let config: Config = toml::from_str(content).map_err(|error: toml::de::Error| {
            let line = error.span().map_or(1, |span| {
                1 + content
                    .bytes()
                    .take(span.start)
                    .filter(|byte| *byte == b'\n')
                    .count()
            });
            PolicyError::Syntax(line)
        })?;
        if config.version != 1 {
            return Err(PolicyError::Version);
        }
        if !config.enabled {
            return Ok(None);
        }
        let socket_path = config
            .socket_path
            .filter(|path| socket_address(path).is_ok())
            .ok_or(PolicyError::SocketPath)?;

        if config.servers.is_empty() || config.clients.is_empty() {
            return Err(if config.servers.is_empty() {
                PolicyError::Server
            } else {
                PolicyError::Client
            });
        }
        let servers = config
            .servers
            .into_iter()
            .map(|(alias, server)| {
                let server = parse_server(&alias, server)?;
                Ok((alias, server))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let mut verifiers = BTreeSet::new();
        let mut clients = Vec::with_capacity(config.clients.len());
        for (principal, client) in config.clients {
            let verifier = decode_hex(&client.token_sha256).ok_or(PolicyError::Client)?;
            if !valid_id(&principal) || !verifiers.insert(verifier) || client.grants.is_empty() {
                return Err(PolicyError::Client);
            }
            let grants = client
                .grants
                .into_iter()
                .map(|(alias, grant)| {
                    if !servers.contains_key(&alias) {
                        return Err(PolicyError::Grant);
                    }
                    let grant_id: McpOAuthGrantId =
                        grant.grant_id.parse().map_err(|_| PolicyError::Grant)?;
                    if grant_id.to_string() != grant.grant_id {
                        return Err(PolicyError::Grant);
                    }
                    let tools = exact_set(grant.tools, valid_literal).ok_or(PolicyError::Grant)?;
                    Ok((alias, ToolGrant { grant_id, tools }))
                })
                .collect::<Result<_, _>>()?;
            clients.push(Client {
                principal,
                verifier,
                grants,
            });
        }
        Ok(Some(Self {
            socket_path,
            servers,
            clients,
        }))
    }

    pub(crate) fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Authenticate before checking whether the alias and tool were explicitly granted.
    pub(crate) fn authorize(
        &self,
        token: &str,
        alias: &str,
        tool: Option<&str>,
    ) -> Result<AuthorizedGrant<'_>, Denial> {
        let key = decode_hex(token).ok_or(Denial::Unauthenticated)?;
        let digest = Verifier::from(Sha256::digest(key));
        let selected = (0u64..)
            .zip(&self.clients)
            .fold(u64::MAX, |selected, (index, client)| {
                u64::conditional_select(&selected, &index, digest.ct_eq(&client.verifier))
            });
        let client = usize::try_from(selected)
            .ok()
            .and_then(|index| self.clients.get(index))
            .ok_or(Denial::Unauthenticated)?;
        let grant = client.grants.get(alias).ok_or(Denial::Denied)?;
        if tool.is_some_and(|tool| !grant.tools.contains(tool)) {
            return Err(Denial::Denied);
        }
        let (alias, server) = self.servers.get_key_value(alias).ok_or(Denial::Denied)?;
        Ok(AuthorizedGrant {
            principal: &client.principal,
            alias,
            endpoint: &server.endpoint,
            slot: &server.slot,
            scopes: &server.scopes,
            grant_id: &grant.grant_id,
            tools: &grant.tools,
        })
    }
}

fn parse_server(alias: &str, server: ServerConfig) -> Result<Server, PolicyError> {
    if !valid_id(alias) || !valid_literal(&server.slot) {
        return Err(PolicyError::Server);
    }
    let endpoint = parse_endpoint(&server.endpoint).ok_or(PolicyError::Server)?;
    let scopes = exact_set(server.scopes, |scope| {
        // OAuth scope-token grammar (RFC 6749 §3.3), excluding wildcards.
        valid_literal(scope)
            && scope
                .bytes()
                .all(|byte| matches!(byte, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
    })
    .ok_or(PolicyError::Server)?;
    Ok(Server {
        endpoint,
        slot: server.slot,
        scopes,
    })
}

pub(super) fn parse_endpoint(value: &str) -> Option<Url> {
    let (_, authority_and_path) = value.split_once("://")?;
    let authority = authority_and_path.split(['/', '?', '#']).next()?;
    if authority.is_empty()
        || authority.contains('@')
        || value
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || b == b'\\')
    {
        return None;
    }
    let endpoint = Url::parse(value).ok()?;
    (endpoint.scheme() == "https"
        && endpoint.has_host()
        && endpoint.username().is_empty()
        && endpoint.password().is_none()
        && endpoint.fragment().is_none())
    .then_some(endpoint)
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn valid_literal(value: &str) -> bool {
    !value.is_empty()
        && value.trim() == value
        && !value.contains('*')
        && !value.chars().any(char::is_control)
}

fn exact_set(values: Vec<String>, valid: impl Fn(&str) -> bool) -> Option<BTreeSet<String>> {
    if values.is_empty() {
        return None;
    }
    let mut set = BTreeSet::new();
    for value in values {
        if !valid(&value) || !set.insert(value) {
            return None;
        }
    }
    Some(set)
}

fn decode_hex(value: &str) -> Option<Verifier> {
    fn nibble(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        }
    }

    let mut result = [0; 32];
    if value.len() != result.len() * 2 {
        return None;
    }
    for (output, pair) in result.iter_mut().zip(value.as_bytes().chunks_exact(2)) {
        *output = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, Permissions},
        os::unix::fs::{symlink, MetadataExt as _, PermissionsExt as _},
    };

    const ALICE_VERIFIER: &str = "52fe6094743bfd4f9be4321d98adc7e23c1ab622b0ba830e271d1ee1cbfd7850";
    const BOB_VERIFIER: &str = "f14dfc875b1ae75784112f7a93a97a236867a656502ffe4d7cefab60cfe7aed2";
    const FIRST_GRANT: &str = "01234567-89ab-4def-8123-456789abcdef";
    const SECOND_GRANT: &str = "abcdef01-2345-4789-8abc-def012345678";

    fn config() -> String {
        format!(
            r#"
version = 1
 enabled = true
 socket_path = "/fixture/private/broker.sock"
 [servers.calendar]
 endpoint = "https://Calendar.Example:443/mcp/?aud=calendar"
 slot = "exact Calendar Slot"
 scopes = ["calendar.read", "metadata.read"]
 [servers.inventory]
 endpoint = "https://inventory.example/mcp?aud=inventory"
 slot = "inventory"
 scopes = ["inventory.read"]
 [clients.alice]
 token_sha256 = "{ALICE_VERIFIER}"
 [clients.alice.grants.calendar]
 grant_id = "{FIRST_GRANT}"
 tools = ["list_events"]
 [clients.bob]
 token_sha256 = "{BOB_VERIFIER}"
 [clients.bob.grants.calendar]
 grant_id = "{SECOND_GRANT}"
 tools = ["read_public_events"]
 [clients.bob.grants.inventory]
 grant_id = "{SECOND_GRANT}"
 tools = ["list_items"]
"#
        )
    }

    #[test]
    fn accepts_only_exact_key_alias_and_tool_and_returns_pinned_grant() {
        let policy = Policy::parse(&config()).unwrap().unwrap();
        let alice = "a1".repeat(32);
        let bob = "b2".repeat(32);
        assert_eq!(
            policy.socket_path(),
            Path::new("/fixture/private/broker.sock")
        );
        let grant = policy
            .authorize(&alice, "calendar", Some("list_events"))
            .unwrap();
        assert_eq!(grant.principal, "alice");
        assert_eq!(grant.alias, "calendar");
        assert_eq!(
            grant.endpoint.as_str(),
            "https://calendar.example/mcp/?aud=calendar"
        );
        assert_eq!(grant.slot, "exact Calendar Slot");
        assert_eq!(
            grant.scopes,
            &BTreeSet::from(["calendar.read".into(), "metadata.read".into()])
        );
        assert_eq!(grant.grant_id.to_string(), FIRST_GRANT);
        assert_eq!(grant.tools, &BTreeSet::from(["list_events".into()]));
        let grant = policy.authorize(&bob, "calendar", None).unwrap();
        assert_eq!(grant.principal, "bob");
        assert_eq!(grant.grant_id.to_string(), SECOND_GRANT);
        assert_eq!(grant.tools, &BTreeSet::from(["read_public_events".into()]));
        assert!(policy
            .authorize(&bob, "inventory", Some("list_items"))
            .is_ok());
        assert_eq!(
            policy.authorize(&alice, "inventory", None).err(),
            Some(Denial::Denied)
        );
        assert_eq!(
            policy.authorize(&alice, "does-not-exist", None).err(),
            Some(Denial::Denied)
        );
        assert_eq!(
            policy
                .authorize(&alice, "calendar", Some("read_public_events"))
                .err(),
            Some(Denial::Denied)
        );
        assert_eq!(
            policy
                .authorize(&bob, "calendar", Some("list_events"))
                .err(),
            Some(Denial::Denied)
        );
        assert_eq!(
            policy
                .authorize(&bob, "calendar", Some("write_event"))
                .err(),
            Some(Denial::Denied)
        );
        for wrong in [
            "00".repeat(32),
            alice.to_uppercase(),
            String::from("a1"),
            ALICE_VERIFIER.into(),
        ] {
            assert_eq!(
                policy.authorize(&wrong, "calendar", None).err(),
                Some(Denial::Unauthenticated)
            );
            assert_eq!(
                policy.authorize(&wrong, "absent", None).err(),
                Some(Denial::Unauthenticated)
            );
        }
    }

    #[test]
    fn malformed_and_ambiguous_config_is_rejected_without_echoing_values() {
        let config = config();
        for (before, after) in [
            ("version = 1", "version = 2"),
            (
                "enabled = true",
                "enabled = true\n unknown = 'redaction-sentinel'",
            ),
            ("/fixture/private/broker.sock", "relative.sock"),
            (
                "/fixture/private/broker.sock",
                "/fixture/../private/broker.sock",
            ),
            (
                "https://Calendar.Example:443/mcp/?aud=calendar",
                "http://calendar.example/mcp",
            ),
            (
                "https://Calendar.Example:443/mcp/?aud=calendar",
                "https://secret@calendar.example/mcp",
            ),
            (
                "https://Calendar.Example:443/mcp/?aud=calendar",
                "https://@calendar.example/mcp",
            ),
            (
                "https://Calendar.Example:443/mcp/?aud=calendar",
                "https://calendar.example/mcp#secret",
            ),
            (
                "https://Calendar.Example:443/mcp/?aud=calendar",
                "https:calendar.example/mcp",
            ),
            ("[\"calendar.read\", \"metadata.read\"]", "[]"),
            ("metadata.read", "calendar.read"),
            ("metadata.read", "calendar.read other.read"),
            ("metadata.read", "calendar.*"),
            (BOB_VERIFIER, ALICE_VERIFIER),
            (ALICE_VERIFIER, "private-key-sentinel"),
            (
                "[clients.alice.grants.calendar]",
                "[clients.alice.grants.unknown]",
            ),
            (FIRST_GRANT, "not-a-grant"),
            ("[\"list_events\"]", "[]"),
            ("[\"list_events\"]", "[\"list_events\", \"list_events\"]"),
            ("[\"list_events\"]", "[\"list_*\"]"),
        ] {
            let result = Policy::parse(&config.replace(before, after));
            let error = result
                .err()
                .unwrap_or_else(|| panic!("accepted invalid edit: {after}"));
            let diagnostic = error.to_string();
            assert!(!diagnostic.contains("sentinel"));
            assert!(!diagnostic.contains("secret"));
        }
        assert!(Policy::parse("version=1\nenabled=false").unwrap().is_none());
        assert!(Policy::parse("version=1").is_err());
        assert!(Policy::parse(&"x".repeat(MAX_BYTES + 1)).is_err());
    }

    #[test]
    fn load_uses_only_fixed_trusted_config_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let uid = fs::metadata(&root).unwrap().uid();
        let trust = PathTrust::anchored(&root, vec![uid]);
        let path = root.join(FILE);
        fs::write(root.join("ordinary-mcp.toml"), config()).unwrap();
        assert!(Policy::load_from(&root, &trust).unwrap().is_none());
        symlink(root.join("ordinary-mcp.toml"), &path).unwrap();
        assert!(matches!(
            Policy::load_from(&root, &trust),
            Err(PolicyError::Untrusted)
        ));
        fs::remove_file(&path).unwrap();
        fs::write(&path, config()).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        assert!(Policy::load_from(&root, &trust).unwrap().is_some());
        fs::set_permissions(path, Permissions::from_mode(0o622)).unwrap();
        assert!(matches!(
            Policy::load_from(&root, &trust),
            Err(PolicyError::Untrusted)
        ));
    }
}
