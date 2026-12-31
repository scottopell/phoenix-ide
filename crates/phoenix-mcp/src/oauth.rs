//! OAuth 2.1 protocol layer for HTTP MCP servers (REQ-MCP-009..012).
//!
//! Pure protocol mechanics: `WWW-Authenticate` challenge parsing, Protected
//! Resource Metadata discovery (RFC 9728), Authorization Server Metadata
//! discovery (RFC 8414 + `OpenID` Connect Discovery), Dynamic Client
//! Registration (RFC 7591), PKCE, and the token-endpoint grants (code
//! exchange + refresh) with RFC 8707 resource indicators. The connection
//! lifecycle that drives these — when to discover, when to refresh, when to
//! re-prompt — lives in `mcp.rs`; persistence is behind the `OAuthStore`
//! trait so the manager is testable without a database.

use async_trait::async_trait;
use base64::Engine as _;
use phoenix_core::domain::mcp_consent::{
    exact_scope_tokens_v1, ConsentRequestV1, LegacyScopeSnapshot, ScopeObservation,
};
use phoenix_core::mcp_oauth_grant::{
    exact_gmail_desktop_scopes, GMAIL_DESKTOP_MANAGEMENT_SCOPES, GMAIL_DESKTOP_READ_SCOPES,
};
use phoenix_core::mcp_oauth_grant::{
    ReadyReplacementScopeCeiling, RemovableGmailDesktopGrant, RemovableGmailDesktopGrantKind,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// HTTP timeout for the OAuth flow's own requests (metadata fetches, DCR,
/// token grants). These are small JSON exchanges, never long-polls.
const OAUTH_HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// `expires_at` for a token response that carries no `expires_in`: such a
/// token lives until revoked, so it is persisted as unexpired far beyond any
/// realistic process lifetime rather than given an invented short expiry that
/// would trigger needless refreshes.
const NO_EXPIRY_LIFETIME_SECS: i64 = 10 * 365 * 24 * 60 * 60;

pub(super) fn now_unix() -> i64 {
    phoenix_time::utc_now().timestamp()
}

// ---------------------------------------------------------------------------
// Persistence boundary
// ---------------------------------------------------------------------------

/// A persisted OAuth client registration, keyed by authorization server
/// (REQ-MCP-010): MCP servers sharing one authorization server share it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthRegistrationRecord {
    pub auth_server: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub token_endpoint_auth_method: String,
    /// The `redirect_uri` this client was registered with, when known
    /// (REQ-MCP-020). `None` for a pre-configured client (the operator manages
    /// its redirect out of band) or a registration persisted before redirect
    /// tracking existed. A cached registration whose `redirect_uri` no longer
    /// matches the resolved redirect base is re-registered (REQ-MCP-011).
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackRegistration {
    pub id: i64,
    pub credentials: OAuthRegistrationRecord,
}

pub use phoenix_core::mcp_oauth_grant::{
    GmailDesktopBinding, GmailDesktopManagementUpgrade, McpOAuthGrantId, McpOAuthRefreshTarget,
    NativeOAuthGrantCandidate,
};

/// OAuth credentials for one MCP server, audience-bound to `resource`.
/// `expires_at` is Unix seconds.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthTokenWrite {
    pub consent_request: Option<ConsentRequestV1>,
    pub scope_observation: ScopeObservation,
    pub gmail_desktop_binding: Option<GmailDesktopBinding>,
    pub server_name: String,
    pub refresh_target: Option<McpOAuthRefreshTarget>,
    pub loopback_registration_id: Option<i64>,
    pub resource: String,
    pub scopes: Vec<String>,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: i64,
}

#[derive(Clone, PartialEq, Eq)]
pub struct OAuthTokenRecord {
    pub grant_id: McpOAuthGrantId,
    pub token: OAuthTokenWrite,
}

impl OAuthTokenRecord {
    #[must_use]
    pub fn is_expired(&self) -> bool {
        now_unix() >= self.token.expires_at
    }
}

/// The lifecycle that owns publication of a retained broker exchange.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrokerRotationSettlement {
    BrokerHandoff,
    OrdinaryRefresh,
}

/// Persistence for OAuth registrations and tokens. The production impl is
/// backed by `phoenix-db`; tests (and a manager constructed without a
/// database) use [`MemoryOAuthStore`]. Errors are display strings — OAuth
/// store failures surface as connection errors, not panics.
#[async_trait]
pub trait OAuthStore: Send + Sync {
    async fn registration(
        &self,
        auth_server: &str,
    ) -> Result<Option<OAuthRegistrationRecord>, String>;
    async fn upsert_registration(&self, record: &OAuthRegistrationRecord) -> Result<(), String>;
    async fn loopback_registration(
        &self,
        auth_server: &str,
        redirect_uri: &str,
    ) -> Result<Option<LoopbackRegistration>, String>;
    async fn loopback_registration_by_id(&self, id: i64) -> Result<LoopbackRegistration, String>;
    async fn retain_loopback_registration(
        &self,
        record: &OAuthRegistrationRecord,
    ) -> Result<LoopbackRegistration, String>;
    async fn token(&self, server_name: &str) -> Result<Option<OAuthTokenRecord>, String>;
    async fn native_grant_candidate(
        &self,
        server_name: &str,
        resource: &str,
    ) -> Result<Option<NativeOAuthGrantCandidate>, String>;
    async fn ember_desktop_candidate(
        &self,
        _server: &str,
        _resource: &str,
        _binding: GmailDesktopBinding,
        _target: &McpOAuthRefreshTarget,
        _scopes: &[String],
    ) -> Result<Option<NativeOAuthGrantCandidate>, String> {
        Ok(None)
    }
    async fn native_maintenance_candidate(
        &self,
        server_name: &str,
        resource: &str,
    ) -> Result<Option<NativeOAuthGrantCandidate>, String> {
        self.native_grant_candidate(server_name, resource).await
    }
    async fn replace_token(&self, token: &OAuthTokenWrite) -> Result<McpOAuthGrantId, String>;
    /// Raw, bounded legacy scope text; stores without exact evidence fail closed.
    async fn legacy_scope_snapshot(
        &self,
        _name: &str,
        _resource: &str,
        _grant: McpOAuthGrantId,
    ) -> Result<Option<LegacyScopeSnapshot>, String> {
        Ok(None)
    }

    /// Identify the exact row for owner replacement only, regardless of expiry.
    async fn ready_replacement_grant(
        &self,
        _server_name: &str,
        _resource: &str,
        _refresh_bound: bool,
    ) -> Result<Option<McpOAuthGrantId>, String> {
        Ok(None)
    }

    /// The synchronous guard runs at the final save boundary while the store
    /// owns the write. It must not reenter the store.
    #[allow(clippy::too_many_arguments)]
    async fn replace_ready_token(
        &self,
        _predecessor: McpOAuthGrantId,
        _ceiling: ReadyReplacementScopeCeiling<'_>,
        _expected_target: Option<&McpOAuthRefreshTarget>,
        _registration: &OAuthRegistrationRecord,
        _replacement: McpOAuthGrantId,
        _token: &OAuthTokenWrite,
        _can_commit: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool, String> {
        Err("Ready OAuth replacement is unsupported by this store".into())
    }

    #[cfg(feature = "ready-return-test-support")]
    async fn after_ready_save_failed_for_test(&self) {}

    /// Save a management grant only over the exact configured read-only predecessor.
    /// A mismatch, unsupported store, or rejected guard returns `false` without
    /// changing the saved row. The synchronous guard runs at the final save
    /// boundary while the store owns the write; it must not reenter the store.
    #[allow(clippy::too_many_arguments)]
    async fn upgrade_gmail_desktop_grant(
        &self,
        _predecessor: McpOAuthGrantId,
        _expected_scopes: &[String],
        _expected_target: &McpOAuthRefreshTarget,
        _upgrade: GmailDesktopManagementUpgrade,
        _replacement: McpOAuthGrantId,
        _token: &OAuthTokenWrite,
        _can_commit: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool, String> {
        Ok(false)
    }

    async fn refresh_token(
        &self,
        predecessor: McpOAuthGrantId,
        token: &OAuthTokenWrite,
    ) -> Result<bool, String>;
    async fn broker_scope_predecessor(
        &self,
        _slot: &str,
        _grant: McpOAuthGrantId,
    ) -> Result<Option<String>, String> {
        Err("Broker renewal is unsupported by this store".into())
    }
    async fn refresh_broker_grant(
        &self,
        _previous: &OAuthTokenRecord,
        _previous_scope_text: &str,
        _registration: &OAuthRegistrationRecord,
        _token: &OAuthTokenWrite,
        _settlement: BrokerRotationSettlement,
    ) -> Result<bool, String> {
        Err("Broker renewal is unsupported by this store".into())
    }
    async fn retire_broker_refresh(
        &self,
        _previous: &OAuthTokenRecord,
        _raw_scopes: &str,
    ) -> Result<bool, String> {
        Err("Broker renewal is unsupported by this store".into())
    }
    async fn broker_predecessor_current(
        &self,
        _current: &OAuthTokenRecord,
        _raw_scopes: &str,
        _registration: &OAuthRegistrationRecord,
    ) -> Result<bool, String> {
        Err("Broker renewal is unsupported by this store".into())
    }
    async fn accept_broker_rotation(
        &self,
        _current: &OAuthTokenRecord,
        _registration: &OAuthRegistrationRecord,
    ) -> Result<bool, String> {
        Err("Broker renewal is unsupported by this store".into())
    }
    async fn approved_broker_rotation_current(
        &self,
        _current: &OAuthTokenRecord,
        _registration: &OAuthRegistrationRecord,
    ) -> Result<bool, String> {
        Err("Broker renewal is unsupported by this store".into())
    }
    async fn delete_grant(
        &self,
        server_name: &str,
        predecessor: McpOAuthGrantId,
    ) -> Result<(), String>;
    async fn removable_gmail_desktop_grants(
        &self,
    ) -> Result<Vec<(String, RemovableGmailDesktopGrant)>, String> {
        Ok(Vec::new())
    }

    async fn remove_protected_gmail_desktop_grant(
        &self,
        _server_name: &str,
        _grant: RemovableGmailDesktopGrant,
    ) -> Result<bool, String> {
        Err("Protected Gmail Desktop grant removal is unsupported by this store".into())
    }

    /// Automatic slot cleanup; leaves protected Gmail Desktop grants intact.
    /// Configuration removal uses `record_removal` and `complete_removal`.
    async fn delete_token(&self, server_name: &str) -> Result<(), String>;
    async fn record_removal(&self, server_name: &str) -> Result<(), String>;
    async fn pending_removals(&self) -> Result<Vec<String>, String>;
    async fn cancel_removal(&self, server_name: &str) -> Result<(), String>;
    async fn complete_removal(&self, server_name: &str) -> Result<(), String>;
}

#[cfg(test)]
type ReadyWriteProbe = Box<dyn FnOnce() + Send>;

/// In-memory [`OAuthStore`]: the default for a manager constructed without a
/// database, and the store the transport tests script against.
#[derive(Default)]
pub struct MemoryOAuthStore {
    registrations: std::sync::Mutex<HashMap<String, OAuthRegistrationRecord>>,
    loopback: std::sync::Mutex<HashMap<(String, String), LoopbackRegistration>>,
    tokens: std::sync::Mutex<HashMap<String, OAuthTokenRecord>>,
    removals: std::sync::Mutex<std::collections::HashSet<String>>,
    #[cfg(test)]
    pub(crate) fail_next_token_read: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(crate) fail_next_refresh_write: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(crate) before_ready_write_guard: std::sync::Mutex<Option<ReadyWriteProbe>>,
}

#[cfg(test)]
impl MemoryOAuthStore {
    fn run_ready_write_probe(&self) {
        if let Some(probe) = self.before_ready_write_guard.lock().unwrap().take() {
            probe();
        }
    }
}

fn exact_management_scopes(scopes: &[String]) -> bool {
    exact_gmail_desktop_scopes(
        scopes.iter().map(String::as_str),
        &GMAIL_DESKTOP_MANAGEMENT_SCOPES,
    )
}

pub(super) fn protected_desktop_grant_kind(
    token: &OAuthTokenWrite,
) -> Option<RemovableGmailDesktopGrantKind> {
    match token.gmail_desktop_binding? {
        GmailDesktopBinding::SharedManagement(_) => {
            Some(RemovableGmailDesktopGrantKind::Management)
        }
        GmailDesktopBinding::Configured(_)
            if !crate::ember_desktop_read_only_scopes(&token.scopes) =>
        {
            Some(RemovableGmailDesktopGrantKind::BlockedLegacy)
        }
        GmailDesktopBinding::Configured(_) => None,
    }
}

fn protects_saved_desktop_grant(token: &OAuthTokenWrite) -> bool {
    protected_desktop_grant_kind(token).is_some()
}

#[async_trait]
impl OAuthStore for MemoryOAuthStore {
    async fn registration(
        &self,
        auth_server: &str,
    ) -> Result<Option<OAuthRegistrationRecord>, String> {
        Ok(self.registrations.lock().unwrap().get(auth_server).cloned())
    }

    async fn upsert_registration(&self, record: &OAuthRegistrationRecord) -> Result<(), String> {
        self.registrations
            .lock()
            .unwrap()
            .insert(record.auth_server.clone(), record.clone());
        Ok(())
    }

    async fn loopback_registration(
        &self,
        auth_server: &str,
        redirect_uri: &str,
    ) -> Result<Option<LoopbackRegistration>, String> {
        Ok(self
            .loopback
            .lock()
            .unwrap()
            .get(&(auth_server.to_string(), redirect_uri.to_string()))
            .cloned())
    }

    async fn loopback_registration_by_id(&self, id: i64) -> Result<LoopbackRegistration, String> {
        self.loopback
            .lock()
            .unwrap()
            .values()
            .find(|record| record.id == id)
            .cloned()
            .ok_or_else(|| "OAuth loopback registration missing".to_string())
    }

    async fn retain_loopback_registration(
        &self,
        record: &OAuthRegistrationRecord,
    ) -> Result<LoopbackRegistration, String> {
        let redirect_uri = record
            .redirect_uri
            .as_deref()
            .ok_or_else(|| "OAuth loopback registration needs a callback URI".to_string())?;
        let mut registrations = self.loopback.lock().unwrap();
        let id = i64::try_from(registrations.len()).map_err(|e| e.to_string())? + 1;
        Ok(registrations
            .entry((record.auth_server.clone(), redirect_uri.to_string()))
            .or_insert_with(|| LoopbackRegistration {
                id,
                credentials: record.clone(),
            })
            .clone())
    }

    async fn token(&self, server_name: &str) -> Result<Option<OAuthTokenRecord>, String> {
        #[cfg(test)]
        if self
            .fail_next_token_read
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err("synthetic token read failure".into());
        }
        Ok(self.tokens.lock().unwrap().get(server_name).cloned())
    }

    async fn native_grant_candidate(
        &self,
        server_name: &str,
        resource: &str,
    ) -> Result<Option<NativeOAuthGrantCandidate>, String> {
        if self.removals.lock().unwrap().contains(server_name) {
            return Ok(None);
        }
        let tokens = self.tokens.lock().unwrap();
        let Some(record) = tokens.get(server_name) else {
            return Ok(None);
        };
        if record.token.gmail_desktop_binding.is_some()
            || record.token.resource != resource
            || (record.is_expired() && record.token.refresh_token.is_none())
        {
            return Ok(None);
        }
        Ok(Some(if record.token.refresh_target.is_some() {
            NativeOAuthGrantCandidate::RefreshBound(record.grant_id)
        } else {
            NativeOAuthGrantCandidate::Legacy(record.grant_id)
        }))
    }

    async fn ember_desktop_candidate(
        &self,
        server: &str,
        resource: &str,
        binding: GmailDesktopBinding,
        target: &McpOAuthRefreshTarget,
        scopes: &[String],
    ) -> Result<Option<NativeOAuthGrantCandidate>, String> {
        let removals = self.removals.lock().unwrap();
        if removals.contains(server) {
            return Ok(None);
        }
        Ok(self.tokens.lock().unwrap().get(server).and_then(|record| {
            let token = &record.token;
            (token.resource == resource
                && token.gmail_desktop_binding == Some(binding)
                && token.refresh_target.as_ref() == Some(target)
                && token.loopback_registration_id.is_none()
                && (!record.is_expired() || token.refresh_token.is_some())
                && if binding.is_management() {
                    exact_management_scopes(&token.scopes) && exact_management_scopes(scopes)
                } else {
                    scopes.iter().all(|scope| token.scopes.contains(scope))
                        && token.scopes.iter().all(|scope| scopes.contains(scope))
                })
            .then_some(NativeOAuthGrantCandidate::RefreshBound(record.grant_id))
        }))
    }

    async fn replace_token(&self, token: &OAuthTokenWrite) -> Result<McpOAuthGrantId, String> {
        let mut tokens = self.tokens.lock().unwrap();
        if token
            .gmail_desktop_binding
            .is_some_and(GmailDesktopBinding::is_management)
            || tokens
                .get(&token.server_name)
                .is_some_and(|record| protects_saved_desktop_grant(&record.token))
        {
            return Err("Saved Gmail Desktop grant is protected from ordinary replacement".into());
        }
        let grant_id = McpOAuthGrantId::generate();
        tokens.insert(
            token.server_name.clone(),
            OAuthTokenRecord {
                grant_id,
                token: token.clone(),
            },
        );
        Ok(grant_id)
    }

    async fn ready_replacement_grant(
        &self,
        server_name: &str,
        resource: &str,
        refresh_bound: bool,
    ) -> Result<Option<McpOAuthGrantId>, String> {
        let removals = self.removals.lock().unwrap();
        let tokens = self.tokens.lock().unwrap();
        Ok(tokens
            .get(server_name)
            .filter(|record| {
                !removals.contains(server_name)
                    && record.token.resource == resource
                    && record.token.gmail_desktop_binding.is_none()
                    && record.token.refresh_target.is_some() == refresh_bound
            })
            .map(|record| record.grant_id))
    }

    #[allow(clippy::too_many_arguments)]
    async fn replace_ready_token(
        &self,
        predecessor: McpOAuthGrantId,
        ceiling: ReadyReplacementScopeCeiling<'_>,
        expected_target: Option<&McpOAuthRefreshTarget>,
        registration: &OAuthRegistrationRecord,
        replacement: McpOAuthGrantId,
        token: &OAuthTokenWrite,
        can_commit: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool, String> {
        let shared = self.registrations.lock().unwrap();
        let loopback = self.loopback.lock().unwrap();
        let registration_current = token.gmail_desktop_binding.is_some()
            || match token.loopback_registration_id {
                None => shared.get(&registration.auth_server) == Some(registration),
                Some(id) => loopback
                    .values()
                    .any(|row| row.id == id && row.credentials == *registration),
            };
        let removals = self.removals.lock().unwrap();
        let mut tokens = self.tokens.lock().unwrap();
        let Some(old) = tokens.get_mut(&token.server_name) else {
            return Ok(false);
        };
        let Some(target) = &token.refresh_target else {
            return Ok(false);
        };
        if !registration_current
            || target.issuer != registration.auth_server
            || target.client_id != registration.client_id
            || removals.contains(&token.server_name)
            || predecessor == replacement
            || old.grant_id != predecessor
            || old.token.resource != token.resource
            || old.token.loopback_registration_id != token.loopback_registration_id
            || token.expires_at <= now_unix()
            || token.scopes.is_empty()
            || !match ceiling {
                ReadyReplacementScopeCeiling::Literal(expected) => {
                    token.scopes.iter().all(|scope| expected.contains(scope))
                }
                ReadyReplacementScopeCeiling::LegacyGoogleIdentity(_) => {
                    expected_target.is_none()
                        && token.scope_observation == ScopeObservation::Reported
                        && !token.scopes.iter().any(|scope| scope.contains(' '))
                        && ceiling.covers(&token.scopes.join(" "))
                }
            }
            || old.token.refresh_target.as_ref() != expected_target
            || expected_target.is_some_and(|expected| {
                token.refresh_target.as_ref() != Some(expected)
                    || token
                        .refresh_token
                        .as_deref()
                        .is_none_or(|token| token.trim().is_empty())
            })
            || old.token.gmail_desktop_binding != token.gmail_desktop_binding
            || token.gmail_desktop_binding.is_some_and(|binding| {
                binding.is_management()
                    || expected_target.is_none()
                    || token.loopback_registration_id.is_some()
            })
            || old.token.scopes != ceiling.raw()
            || ceiling.raw().is_empty()
        {
            return Ok(false);
        }
        #[cfg(test)]
        self.run_ready_write_probe();
        if !can_commit() {
            return Ok(false);
        }
        *old = OAuthTokenRecord {
            grant_id: replacement,
            token: token.clone(),
        };
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    async fn upgrade_gmail_desktop_grant(
        &self,
        predecessor: McpOAuthGrantId,
        expected_scopes: &[String],
        expected_target: &McpOAuthRefreshTarget,
        upgrade: GmailDesktopManagementUpgrade,
        replacement: McpOAuthGrantId,
        token: &OAuthTokenWrite,
        can_commit: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool, String> {
        if predecessor == replacement
            || token.gmail_desktop_binding != Some(upgrade.target())
            || token.refresh_target.as_ref() != Some(expected_target)
            || token.loopback_registration_id.is_some()
            || token.expires_at <= now_unix()
            || token
                .refresh_token
                .as_deref()
                .is_none_or(|refresh| refresh.trim().is_empty())
            || !exact_gmail_desktop_scopes(
                expected_scopes.iter().map(String::as_str),
                &GMAIL_DESKTOP_READ_SCOPES,
            )
            || !exact_management_scopes(&token.scopes)
        {
            return Ok(false);
        }
        let removals = self.removals.lock().unwrap();
        let mut tokens = self.tokens.lock().unwrap();
        let Some(old) = tokens.get_mut(&token.server_name) else {
            return Ok(false);
        };
        if removals.contains(&token.server_name)
            || old.grant_id != predecessor
            || old.token.resource != token.resource
            || old.token.scopes != expected_scopes
            || old.token.gmail_desktop_binding != Some(upgrade.predecessor())
            || old.token.refresh_target.as_ref() != Some(expected_target)
            || old.token.loopback_registration_id.is_some()
        {
            return Ok(false);
        }
        #[cfg(test)]
        self.run_ready_write_probe();
        if !can_commit() {
            return Ok(false);
        }
        *old = OAuthTokenRecord {
            grant_id: replacement,
            token: token.clone(),
        };
        Ok(true)
    }

    async fn refresh_token(
        &self,
        predecessor: McpOAuthGrantId,
        token: &OAuthTokenWrite,
    ) -> Result<bool, String> {
        #[cfg(test)]
        if self
            .fail_next_refresh_write
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err("synthetic refresh write failure".into());
        }
        let mut tokens = self.tokens.lock().unwrap();
        let Some(current) = tokens.get_mut(&token.server_name) else {
            return Ok(false);
        };
        if current.grant_id != predecessor
            || current.token.resource != token.resource
            || current.token.loopback_registration_id != token.loopback_registration_id
            || current.token.gmail_desktop_binding != token.gmail_desktop_binding
            || (token.gmail_desktop_binding.is_some()
                && current.token.refresh_target != token.refresh_target)
        {
            return Ok(false);
        }
        if token
            .gmail_desktop_binding
            .is_some_and(GmailDesktopBinding::is_management)
        {
            if !exact_management_scopes(&token.scopes) {
                return Ok(false);
            }
            current.token.access_token.clone_from(&token.access_token);
            current.token.refresh_token.clone_from(&token.refresh_token);
            current.token.expires_at = token.expires_at;
        } else {
            current.token.clone_from(token);
        }
        Ok(true)
    }

    async fn delete_grant(
        &self,
        server_name: &str,
        predecessor: McpOAuthGrantId,
    ) -> Result<(), String> {
        let mut tokens = self.tokens.lock().unwrap();
        if tokens.get(server_name).is_some_and(|record| {
            record.grant_id == predecessor && !protects_saved_desktop_grant(&record.token)
        }) {
            tokens.remove(server_name);
        }
        Ok(())
    }

    async fn removable_gmail_desktop_grants(
        &self,
    ) -> Result<Vec<(String, RemovableGmailDesktopGrant)>, String> {
        let tokens = self.tokens.lock().unwrap();
        Ok(tokens
            .iter()
            .filter_map(|(name, record)| {
                let kind = protected_desktop_grant_kind(&record.token)?;
                Some((
                    name.clone(),
                    RemovableGmailDesktopGrant {
                        grant_id: record.grant_id,
                        kind,
                    },
                ))
            })
            .collect())
    }

    async fn remove_protected_gmail_desktop_grant(
        &self,
        server_name: &str,
        grant: RemovableGmailDesktopGrant,
    ) -> Result<bool, String> {
        let mut tokens = self.tokens.lock().unwrap();
        if tokens.get(server_name).is_some_and(|record| {
            record.grant_id == grant.grant_id
                && protected_desktop_grant_kind(&record.token) == Some(grant.kind)
        }) {
            tokens.remove(server_name);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn delete_token(&self, server_name: &str) -> Result<(), String> {
        let mut tokens = self.tokens.lock().unwrap();
        if tokens
            .get(server_name)
            .is_some_and(|record| !protects_saved_desktop_grant(&record.token))
        {
            tokens.remove(server_name);
        }
        Ok(())
    }

    async fn record_removal(&self, server_name: &str) -> Result<(), String> {
        self.removals.lock().unwrap().insert(server_name.to_owned());
        Ok(())
    }

    async fn pending_removals(&self) -> Result<Vec<String>, String> {
        Ok(self.removals.lock().unwrap().iter().cloned().collect())
    }

    async fn cancel_removal(&self, server_name: &str) -> Result<(), String> {
        self.removals.lock().unwrap().remove(server_name);
        Ok(())
    }

    async fn complete_removal(&self, server_name: &str) -> Result<(), String> {
        let mut removals = self.removals.lock().unwrap();
        self.tokens.lock().unwrap().retain(|name, record| {
            name != server_name || protects_saved_desktop_grant(&record.token)
        });
        removals.remove(server_name);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// WWW-Authenticate challenge
// ---------------------------------------------------------------------------

/// Parse the parameters of a `WWW-Authenticate: Bearer ...` challenge into a
/// key→value map (`resource_metadata`, `scope`, `error`, ...). Handles quoted
/// and unquoted values; keys are lowercased. A non-Bearer or malformed header
/// yields an empty map — discovery then falls back to the well-known
/// locations rather than failing on a header it cannot read.
#[must_use]
pub fn parse_bearer_challenge(header: &str) -> HashMap<String, String> {
    let mut params = HashMap::new();
    let Some(rest) = header
        .trim_start()
        .strip_prefix("Bearer")
        .or_else(|| header.trim_start().strip_prefix("bearer"))
    else {
        return params;
    };

    let mut chars = rest.chars().peekable();
    loop {
        // Skip separators between parameters.
        while matches!(chars.peek(), Some(' ' | ',' | '\t')) {
            chars.next();
        }
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' {
                break;
            }
            if c == ',' {
                break;
            }
            key.push(c);
            chars.next();
        }
        if chars.peek().is_none() && key.trim().is_empty() {
            break;
        }
        if chars.next() != Some('=') {
            // A bare token without '=' (e.g. another scheme name); skip it.
            continue;
        }
        let mut value = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            for c in chars.by_ref() {
                if c == '"' {
                    break;
                }
                value.push(c);
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c == ',' || c == ' ' {
                    break;
                }
                value.push(c);
                chars.next();
            }
        }
        let key = key.trim().to_ascii_lowercase();
        if !key.is_empty() {
            params.insert(key, value);
        }
        if chars.peek().is_none() {
            break;
        }
    }
    params
}

/// Accept only one unambiguous Bearer challenge for legacy replacement.
/// The ordinary compatibility parser deliberately accepts more inputs.
pub(super) fn exact_legacy_bearer_challenge(header: &str) -> Option<HashMap<String, String>> {
    if !starts_with_bearer(header.trim_start()) {
        return None;
    }
    let rest = header.trim_start().get(6..)?.trim();
    let mut result = HashMap::new();
    if rest.is_empty() {
        return Some(result);
    }
    let mut quoted = false;
    let params = rest.split(|ch| {
        if ch == '"' {
            quoted = !quoted;
        }
        ch == ',' && !quoted
    });
    for param in params {
        let (key, value) = param.split_once('=')?;
        let key = key.trim();
        let value = value.trim();
        if !http_token(key) {
            return None;
        }
        let value = if let Some(value) = value.strip_prefix('"') {
            let value = value.strip_suffix('"')?;
            if value
                .bytes()
                .any(|b| b == b'"' || b == b'\\' || b.is_ascii_control())
            {
                return None;
            }
            value
        } else if http_token(value) {
            value
        } else {
            return None;
        };
        if result
            .insert(key.to_ascii_lowercase(), value.to_owned())
            .is_some()
        {
            return None;
        }
    }
    Some(result)
}

fn http_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Whether a 403 challenge is an `insufficient_scope` step-up request
/// (REQ-MCP-012) rather than a plain authorization denial.
#[must_use]
pub fn is_insufficient_scope_challenge(www_authenticate: &str) -> bool {
    parse_bearer_challenge(www_authenticate)
        .get("error")
        .is_some_and(|e| e == "insufficient_scope")
}

/// Select the Bearer challenge from a response's `WWW-Authenticate` values.
/// A response may carry several challenges — across repeated headers and/or
/// comma-separated within one header value (RFC 9110 §11.6.1) — and the
/// Bearer one is not necessarily first (e.g. `Basic realm=…, Bearer
/// error="insufficient_scope"`). Returns the value from the Bearer scheme
/// token onward, so `parse_bearer_challenge` sees its parameters.
pub fn select_bearer_challenge<'a>(values: impl Iterator<Item = &'a str>) -> Option<String> {
    for value in values {
        let trimmed = value.trim_start();
        if starts_with_bearer(trimmed) {
            return Some(trimmed.to_string());
        }
        // A Bearer challenge after another scheme: scheme names appear as
        // bare tokens following a comma, unlike `key=value` parameters. A
        // quoted parameter value containing ", Bearer " would false-match,
        // but selecting it is still harmless — the parser just yields that
        // challenge's params.
        for (index, _) in trimmed.match_indices(',') {
            let Some(rest) = trimmed.get(index + 1..).map(str::trim_start) else {
                continue;
            };
            if starts_with_bearer(rest) {
                return Some(rest.to_string());
            }
        }
    }
    None
}

fn starts_with_bearer(value: &str) -> bool {
    let (Some(prefix), rest) = (value.get(..6), value.get(6..)) else {
        return value.eq_ignore_ascii_case("bearer");
    };
    prefix.eq_ignore_ascii_case("bearer")
        && rest
            .and_then(|r| r.chars().next())
            .is_none_or(|c| c == ' ' || c == '\t')
}

// ---------------------------------------------------------------------------
// Canonical resource URI (RFC 8707)
// ---------------------------------------------------------------------------

/// The canonical resource URI a token is audience-bound to: the MCP server's
/// URL with scheme and host lowercased and the default port and any fragment
/// dropped. Path bytes are preserved — `/mcp/` and `/mcp` are distinct
/// resources, and rewriting one to the other would request a token for an
/// audience the server does not accept; only the bare root path normalizes to
/// no path at all. Both the `resource` parameter on authorization/token
/// requests and the stored-token match at restore time use this form, so the
/// comparison is stable against cosmetic config edits while a real repoint
/// still mismatches.
#[must_use]
pub fn canonical_resource(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else {
        return url.to_string();
    };
    parsed.set_fragment(None);
    let scheme = parsed.scheme().to_ascii_lowercase();
    // host_str() keeps an IPv6 literal's brackets ("[::1]"), so the value is
    // splice-safe as-is.
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    let port = match (parsed.port(), scheme.as_str()) {
        (Some(443), "https") | (Some(80), "http") | (None, _) => String::new(),
        (Some(p), _) => format!(":{p}"),
    };
    let path = match parsed.path() {
        "/" => "",
        path => path,
    };
    let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
    format!("{scheme}://{host}{port}{path}{query}")
}

// ---------------------------------------------------------------------------
// Discovery (RFC 9728 + RFC 8414 / OIDC)
// ---------------------------------------------------------------------------

/// Protected Resource Metadata (RFC 9728): which authorization server(s)
/// protect the MCP endpoint, and what scopes the resource understands.
#[derive(Debug, Clone)]
pub struct ProtectedResourceMetadata {
    pub authorization_servers: Vec<String>,
    pub scopes_supported: Vec<String>,
}

/// How strictly the advertised `issuer` in fetched Authorization Server
/// Metadata must match the URL the metadata was fetched from (RFC 8414 §3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssuerTrust {
    /// The fetch URL is the issuer's own identifier: the advertised `issuer`
    /// MUST equal it. This is the RFC 8414 §3.3 / RFC 9207 mix-up defense for
    /// an issuer named directly (an operator-pinned authorization server).
    Strict,
    /// Compare the advertised identifier byte for byte before key normalization.
    Exact,
    /// The fetch URL came from the resource's own Protected Resource Metadata
    /// `authorization_servers` list — a hop already trusted by virtue of the
    /// resource being configured. Accept the metadata's self-declared `issuer`
    /// even when it differs from that URL: some providers serve their
    /// authorization server metadata from the resource host while issuing
    /// under a parent domain. The declared issuer (not the fetch URL) becomes
    /// the registration key and flow issuer.
    ResourceAdvertised,
}

/// Authorization Server Metadata (RFC 8414 / OIDC discovery): the endpoints
/// the flow drives plus the capability flags it dispatches on.
#[derive(Debug, Clone)]
pub struct AuthServerMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub iss_parameter_supported: bool,
}

/// Build the HTTP client for one OAuth flow's requests (metadata fetches,
/// DCR, token grants).
///
/// # Errors
/// Returns a display string when the TLS backend cannot be initialized.
pub fn oauth_http_client() -> Result<reqwest::Client, String> {
    #[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
    super::gmail_desktop::reject_non_desktop_fixture_http()?;
    reqwest::Client::builder()
        .timeout(OAUTH_HTTP_TIMEOUT)
        .build()
        .map_err(|e| format!("failed to build OAuth HTTP client: {e}"))
}

pub(crate) fn pinned_oauth_http_client() -> Result<reqwest::Client, String> {
    #[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
    super::gmail_desktop::reject_non_desktop_fixture_http()?;
    reqwest::Client::builder()
        .timeout(OAUTH_HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "failed to build pinned OAuth HTTP client".into())
}

pub(super) fn usable_broker_bearer(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic())
}

pub(crate) fn broker_oauth_http_client() -> Result<reqwest::Client, String> {
    #[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
    super::gmail_desktop::reject_non_desktop_fixture_http()?;
    reqwest::Client::builder()
        .timeout(OAUTH_HTTP_TIMEOUT)
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| "failed to build broker OAuth HTTP client".into())
}

async fn fetch_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, OAuthRequestError> {
    let response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(OAuthRequestError::request)?;
    if !response.status().is_success() {
        let status = response.status();
        let detail = format!("metadata HTTP {status}");
        return Err(
            if matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
                OAuthRequestError::Retryable {
                    detail,
                    minimum: response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(crate::http::parse_retry_after)
                        .unwrap_or_default(),
                }
            } else {
                OAuthRequestError::Permanent(detail)
            },
        );
    }
    response
        .json()
        .await
        .map_err(|_| OAuthRequestError::Permanent("metadata invalid JSON".into()))
}

fn origin_from_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let mut origin = parsed;
    origin.set_path("");
    origin.set_query(None);
    origin.set_fragment(None);
    Some(origin.to_string().trim_end_matches('/').to_string())
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The well-known URL candidates for a resource's Protected Resource
/// Metadata: the path-aware location for the endpoint path, then the host
/// root (RFC 9728 §3).
fn prm_well_known_candidates(mcp_url: &str) -> Vec<String> {
    let Ok(parsed) = reqwest::Url::parse(mcp_url) else {
        return Vec::new();
    };
    let origin = {
        let mut o = parsed.clone();
        o.set_path("");
        o.set_query(None);
        o.set_fragment(None);
        o.to_string().trim_end_matches('/').to_string()
    };
    let path = parsed.path().trim_end_matches('/');
    let mut candidates = Vec::new();
    if !path.is_empty() && path != "/" {
        candidates.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));
    candidates
}

fn auth_server_issuer_from_metadata(doc: &Value) -> Option<&str> {
    let issuer = doc.get("issuer").and_then(Value::as_str).unwrap_or("");
    let authorization_endpoint = doc
        .get("authorization_endpoint")
        .and_then(Value::as_str)
        .unwrap_or("");
    let token_endpoint = doc
        .get("token_endpoint")
        .and_then(Value::as_str)
        .unwrap_or("");
    if issuer.is_empty() || authorization_endpoint.is_empty() || token_endpoint.is_empty() {
        None
    } else {
        Some(issuer)
    }
}

#[derive(Clone, Copy)]
pub(super) enum ResourceMetadataDiscovery {
    AllowOriginFallback,
    AdvertisedOnly,
    BoundLegacyProxy,
}

/// Locate the Protected Resource Metadata for an MCP endpoint (REQ-MCP-009):
/// the `resource_metadata` URI from the 401's challenge when present,
/// otherwise the well-known locations.
///
/// # Errors
/// Returns a display string when no candidate yields a metadata document
/// naming at least one authorization server.
#[allow(clippy::implicit_hasher)] // challenge maps come straight from parse_bearer_challenge
pub async fn fetch_protected_resource_metadata(
    client: &reqwest::Client,
    mcp_url: &str,
    challenge: &HashMap<String, String>,
) -> Result<ProtectedResourceMetadata, OAuthRequestError> {
    discover_protected_resource_metadata(
        client,
        mcp_url,
        challenge,
        ResourceMetadataDiscovery::AllowOriginFallback,
    )
    .await
}

pub(super) async fn discover_protected_resource_metadata(
    client: &reqwest::Client,
    mcp_url: &str,
    challenge: &HashMap<String, String>,
    discovery: ResourceMetadataDiscovery,
) -> Result<ProtectedResourceMetadata, OAuthRequestError> {
    let mut candidates = Vec::new();
    if let Some(from_challenge) = challenge.get("resource_metadata") {
        candidates.push(from_challenge.clone());
    }
    candidates.extend(prm_well_known_candidates(mcp_url));
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|candidate| seen.insert(candidate.clone()));

    let mut errors = Vec::new();
    for candidate in &candidates {
        let result = if matches!(discovery, ResourceMetadataDiscovery::BoundLegacyProxy) {
            fetch_bound_legacy_resource_metadata(client, candidate, mcp_url).await
        } else {
            fetch_json::<Value>(client, candidate)
                .await
                .map(|doc| ProtectedResourceMetadata {
                    authorization_servers: string_list(doc.get("authorization_servers")),
                    scopes_supported: string_list(doc.get("scopes_supported")),
                })
        };
        match result {
            Ok(metadata) if !metadata.authorization_servers.is_empty() => return Ok(metadata),
            Ok(_) => errors.push(OAuthRequestError::Permanent(
                "protected resource metadata: no authorization_servers".to_owned(),
            )),
            Err(error @ OAuthRequestError::Rejected(_)) => return Err(error),
            Err(error) => errors.push(error),
        }
    }
    // Compatibility fallback for providers that protect an MCP resource with
    // OAuth but have not yet published RFC 9728 Protected Resource Metadata.
    // If the configured resource origin itself serves RFC 8414/OIDC
    // Authorization Server Metadata, treat that origin as the advertised AS.
    // The normal AS metadata resolver will then accept the metadata's declared
    // issuer as the registration key under resource-advertised trust. This
    // keeps PRM-first behavior while unblocking servers like Atlassian's hosted
    // MCP endpoint.
    let fallback_origin = match discovery {
        ResourceMetadataDiscovery::AllowOriginFallback => origin_from_url(mcp_url),
        ResourceMetadataDiscovery::AdvertisedOnly | ResourceMetadataDiscovery::BoundLegacyProxy => {
            None
        }
    };
    if let Some(origin) = fallback_origin {
        for candidate in as_metadata_candidates(&origin) {
            match fetch_json(client, &candidate).await {
                Ok(doc) => {
                    let Some(_) = auth_server_issuer_from_metadata(&doc) else {
                        errors.push(OAuthRequestError::Permanent(
                            "same-origin metadata: not authorization server metadata".to_string(),
                        ));
                        continue;
                    };
                    tracing::warn!(
                        "protected resource metadata missing; falling back to same-origin authorization server metadata"
                    );
                    return Ok(ProtectedResourceMetadata {
                        authorization_servers: vec![origin],
                        scopes_supported: Vec::new(),
                    });
                }
                Err(e) => errors.push(e),
            }
        }
    }

    Err(OAuthRequestError::metadata_failure(
        "protected resource metadata not found (RFC 9728)",
        &errors,
    ))
}

async fn fetch_bound_legacy_resource_metadata(
    client: &reqwest::Client,
    candidate: &str,
    mcp_url: &str,
) -> Result<ProtectedResourceMetadata, OAuthRequestError> {
    #[derive(serde::Deserialize)]
    struct BoundMetadata {
        resource: String,
        authorization_servers: Vec<String>,
        #[serde(default)]
        scopes_supported: Vec<String>,
    }
    let metadata = fetch_json::<BoundMetadata>(client, candidate).await?;
    if metadata.resource != canonical_resource(mcp_url) {
        return Err(OAuthRequestError::Rejected(
            "The configured legacy OAuth proxy's resource metadata does not match".into(),
        ));
    }
    Ok(ProtectedResourceMetadata {
        authorization_servers: metadata.authorization_servers,
        scopes_supported: metadata.scopes_supported,
    })
}

/// The identity of an authorization server as a registration key: trailing
/// slash dropped, so a configured issuer and the metadata-advertised one
/// differing only cosmetically still resolve to the same stored client
/// (REQ-MCP-010).
#[must_use]
pub fn normalize_issuer(issuer: &str) -> String {
    issuer.trim_end_matches('/').to_string()
}

/// The metadata URL candidates for an authorization server issuer: RFC 8414
/// path-insertion, then OIDC discovery in both its path-insertion and
/// path-appending forms (REQ-MCP-009 requires trying both families).
fn as_metadata_candidates(issuer: &str) -> Vec<String> {
    let Ok(parsed) = reqwest::Url::parse(issuer) else {
        return Vec::new();
    };
    let origin = {
        let mut o = parsed.clone();
        o.set_path("");
        o.set_query(None);
        o.set_fragment(None);
        o.to_string().trim_end_matches('/').to_string()
    };
    let path = parsed.path().trim_end_matches('/');
    if path.is_empty() || path == "/" {
        vec![
            format!("{origin}/.well-known/oauth-authorization-server"),
            format!("{origin}/.well-known/openid-configuration"),
        ]
    } else {
        vec![
            format!("{origin}/.well-known/oauth-authorization-server{path}"),
            format!("{origin}/.well-known/openid-configuration{path}"),
            format!("{origin}{path}/.well-known/openid-configuration"),
        ]
    }
}

/// Outcome of validating a fetched metadata document's `issuer` against the
/// URL it was fetched from, under a given [`IssuerTrust`].
#[derive(Debug, PartialEq, Eq)]
enum IssuerCheck {
    /// Advertised issuer present and equal to the fetch URL.
    Ok,
    /// Advertised issuer present but differs from the fetch URL, accepted
    /// because the fetch URL was resource-advertised (a trusted hop).
    Accepted,
    /// The candidate must be skipped, with this reason.
    Rejected(String),
}

/// Decide whether a fetched metadata document's advertised `issuer` is usable
/// for a fetch from `fetch_url`. An empty advertised issuer is always rejected
/// (it cannot key a registration); a mismatch is rejected under
/// [`IssuerTrust::Strict`] (RFC 8414 §3.3) and accepted under
/// [`IssuerTrust::ResourceAdvertised`].
fn check_advertised_issuer(advertised: &str, fetch_url: &str, trust: IssuerTrust) -> IssuerCheck {
    if advertised.is_empty() {
        return IssuerCheck::Rejected("metadata declares no issuer".to_string());
    }
    if advertised == fetch_url
        || (!matches!(trust, IssuerTrust::Exact)
            && advertised.trim_end_matches('/') == fetch_url.trim_end_matches('/'))
    {
        return IssuerCheck::Ok;
    }
    match trust {
        IssuerTrust::Strict | IssuerTrust::Exact => IssuerCheck::Rejected(
            "advertised issuer does not match the expected authorization server".to_string(),
        ),
        IssuerTrust::ResourceAdvertised => IssuerCheck::Accepted,
    }
}

/// Fetch and validate the Authorization Server Metadata for `issuer`
/// (REQ-MCP-009), refusing an authorization server that does not advertise
/// S256 PKCE support (REQ-MCP-011) — better to fail here than after the
/// browser round trip. `trust` governs whether the advertised `issuer` must
/// equal the fetch URL (see [`IssuerTrust`]).
///
/// # Errors
/// Returns a display string when no candidate yields usable metadata, a
/// [`IssuerTrust::Strict`] issuer mismatches, the advertised issuer is empty,
/// or PKCE support is absent.
pub async fn fetch_auth_server_metadata(
    client: &reqwest::Client,
    issuer: &str,
    trust: IssuerTrust,
) -> Result<AuthServerMetadata, OAuthRequestError> {
    let candidates = as_metadata_candidates(issuer);
    if candidates.is_empty() {
        return Err(OAuthRequestError::Permanent(
            "invalid authorization server URL".to_string(),
        ));
    }

    let mut errors = Vec::new();
    for candidate in &candidates {
        let doc = match fetch_json::<Value>(client, candidate).await {
            Ok(doc) => doc,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };

        let advertised_issuer = doc.get("issuer").and_then(Value::as_str).unwrap_or("");
        match check_advertised_issuer(advertised_issuer, issuer, trust) {
            IssuerCheck::Ok => {}
            IssuerCheck::Accepted => {
                tracing::debug!(
                    "authorization server metadata declares an issuer differing from its \
                     resource-advertised location; accepting the declared issuer"
                );
            }
            IssuerCheck::Rejected(reason) => {
                errors.push(OAuthRequestError::Permanent(reason));
                continue;
            }
        }

        let (Some(authorization_endpoint), Some(token_endpoint)) = (
            doc.get("authorization_endpoint").and_then(Value::as_str),
            doc.get("token_endpoint").and_then(Value::as_str),
        ) else {
            errors.push(OAuthRequestError::Permanent(
                "authorization server metadata: missing authorization_endpoint or token_endpoint"
                    .to_string(),
            ));
            continue;
        };

        let pkce_methods = string_list(doc.get("code_challenge_methods_supported"));
        if !pkce_methods.iter().any(|m| m == "S256") {
            return Err(OAuthRequestError::Permanent(
                "authorization server does not advertise S256 in \
                 code_challenge_methods_supported; refusing to authorize without PKCE \
                 (OAuth 2.1)"
                    .to_string(),
            ));
        }

        return Ok(AuthServerMetadata {
            // Normalized (no trailing slash) because the issuer is the key
            // registrations are stored and looked up under: a pre-configured
            // client seeded as `https://as.example` must be found when the
            // metadata advertises `https://as.example/`.
            issuer: normalize_issuer(advertised_issuer),
            authorization_endpoint: authorization_endpoint.to_string(),
            token_endpoint: token_endpoint.to_string(),
            registration_endpoint: doc
                .get("registration_endpoint")
                .and_then(Value::as_str)
                .map(str::to_string),
            iss_parameter_supported: doc
                .get("authorization_response_iss_parameter_supported")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    Err(OAuthRequestError::metadata_failure(
        "authorization server metadata not found (RFC 8414 / OIDC)",
        &errors,
    ))
}

// ---------------------------------------------------------------------------
// Client identity (RFC 7591)
// ---------------------------------------------------------------------------

/// Dynamically register a public client at the authorization server's
/// registration endpoint (REQ-MCP-010 fallback).
///
/// # Errors
/// Returns a display string when the endpoint rejects the registration or the
/// response carries no `client_id`.
pub async fn register_client(
    client: &reqwest::Client,
    metadata: &AuthServerMetadata,
    registration_endpoint: &str,
    redirect_uri: &str,
    strict_loopback: bool,
) -> Result<OAuthRegistrationRecord, String> {
    let body = serde_json::json!({
        "client_name": "Phoenix IDE",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    let response = client
        .post(registration_endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|_| "dynamic client registration request failed".to_owned())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!(
            "dynamic client registration rejected (HTTP {status})"
        ));
    }
    let doc: Value = response.json().await.map_err(|_| {
        format!("dynamic client registration: invalid JSON response (HTTP {status})")
    })?;
    if strict_loopback
        && doc.get("redirect_uris").is_some_and(|uris| {
            !uris
                .as_array()
                .is_some_and(|uris| uris.iter().any(|uri| uri.as_str() == Some(redirect_uri)))
        })
    {
        return Err(
            "dynamic client registration did not accept the configured OAuth callback URI".into(),
        );
    }
    let client_id = doc
        .get("client_id")
        .and_then(Value::as_str)
        .ok_or("dynamic client registration response missing client_id")?;
    Ok(OAuthRegistrationRecord {
        auth_server: metadata.issuer.clone(),
        client_id: client_id.to_string(),
        client_secret: doc
            .get("client_secret")
            .and_then(Value::as_str)
            .map(str::to_string),
        token_endpoint_auth_method: doc
            .get("token_endpoint_auth_method")
            .and_then(Value::as_str)
            .unwrap_or("none")
            .to_string(),
        redirect_uri: Some(redirect_uri.to_string()),
    })
}

// ---------------------------------------------------------------------------
// PKCE + authorization URL
// ---------------------------------------------------------------------------

pub struct PkcePair {
    pub verifier: String,
    pub challenge: String,
}

fn random_hex_256_bits() -> String {
    // Two v4 UUIDs = 2 × 122 bits of CSPRNG entropy, hex-encoded (valid PKCE
    // charset). uuid is already a dependency; no separate rand needed.
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Generate a PKCE verifier and its S256 challenge (REQ-MCP-011).
#[must_use]
pub fn generate_pkce() -> PkcePair {
    let verifier = random_hex_256_bits();
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    PkcePair {
        verifier,
        challenge,
    }
}

/// Generate the unguessable `state` nonce binding a callback to its pending
/// flow (REQ-MCP-011).
#[must_use]
pub fn generate_state_nonce() -> String {
    random_hex_256_bits()
}

/// Build the authorization-code URL the operator opens in a browser: PKCE
/// challenge, `state` nonce, RFC 8707 `resource` indicator, and the requested
/// scopes (REQ-MCP-011).
///
/// # Errors
/// Returns a display string when the authorization endpoint is not a valid
/// URL.
pub fn build_authorization_url(
    metadata: &AuthServerMetadata,
    registration: &OAuthRegistrationRecord,
    redirect_uri: &str,
    state_nonce: &str,
    pkce_challenge: &str,
    resource: &str,
    scopes: &[String],
) -> Result<String, String> {
    let mut url = reqwest::Url::parse(&metadata.authorization_endpoint)
        .map_err(|e| format!("invalid authorization_endpoint: {e}"))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", &registration.client_id);
        q.append_pair("redirect_uri", redirect_uri);
        q.append_pair("state", state_nonce);
        q.append_pair("code_challenge", pkce_challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("resource", resource);
        if !scopes.is_empty() {
            q.append_pair("scope", &scopes.join(" "));
        }
    }
    Ok(url.to_string())
}

// ---------------------------------------------------------------------------
// Token endpoint (code exchange + refresh)
// ---------------------------------------------------------------------------

pub(crate) fn is_exact_scope_token(scope: &str) -> bool {
    !scope.is_empty()
        && scope
            .bytes()
            .all(|b| matches!(b, b'!' | b'#'..=b'[' | b']'..=b'~'))
}

/// A successful token-endpoint response, with `expires_in` already resolved
/// to an absolute expiry.
#[derive(Clone)]
pub struct TokenResponse {
    pub(crate) scope_observation: ScopeObservation,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: i64,
    /// The granted scope set when the server returned one (RFC 6749 §5.1
    /// `scope`), otherwise `None` — the grant defaults to the requested set.
    pub scopes: Option<Vec<String>>,
    pub(crate) exact_scope_encoding: bool,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse").finish_non_exhaustive()
    }
}

/// Failure from OAuth discovery or a token-endpoint grant. The variant matters to the refresh
/// path: a definitive rejection discards the stored token (REQ-MCP-012),
/// while a transport failure is not evidence the token is stale.
#[derive(Debug)]
pub enum OAuthRequestError {
    /// The authorization server answered and rejected the grant.
    Rejected(String),
    /// The request never completed (connect/timeout) or the response was
    /// unreadable.
    Transport(String),
    /// Invalid configuration/protocol/TLS or explicit client/callback setup boundary.
    Permanent(String),
    /// The retained legacy path could not prove one challenge's parameters.
    AmbiguousLegacyChallenge,
    /// Temporary HTTP failure; preserve the server-directed delay.
    Retryable {
        detail: String,
        minimum: std::time::Duration,
    },
}

impl std::fmt::Display for OAuthRequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AmbiguousLegacyChallenge => {
                f.write_str("The legacy sign-in challenge is ambiguous")
            }
            Self::Rejected(detail)
            | Self::Transport(detail)
            | Self::Permanent(detail)
            | Self::Retryable { detail, .. } => {
                write!(f, "{detail}")
            }
        }
    }
}

impl OAuthRequestError {
    fn request(error: reqwest::Error) -> Self {
        match crate::http::HttpTransport::classify_request_error(
            error.without_url(),
            "OAuth request",
        ) {
            crate::TransportError::Timeout(_) => Self::Transport("OAuth request timed out".into()),
            crate::TransportError::Disconnected(_) => {
                Self::Transport("OAuth request did not complete".into())
            }
            crate::TransportError::Protocol(_)
            | crate::TransportError::Unauthorized { .. }
            | crate::TransportError::InsufficientScope { .. }
            | crate::TransportError::SessionExpired
            | crate::TransportError::RetryableHttp { .. }
            | crate::TransportError::Quiescence(_)
            | crate::TransportError::NotDispatched(_)
            | crate::TransportError::NativeEligibilityStoreUnavailable
            | crate::TransportError::Rpc { .. } => {
                Self::Permanent("OAuth request could not be completed under the HTTP policy".into())
            }
        }
    }

    pub(crate) fn metadata_failure(message: &str, errors: &[Self]) -> Self {
        let minimum = errors
            .iter()
            .filter_map(|error| match error {
                Self::Retryable { minimum, .. } => Some(*minimum),
                Self::Transport(_) => Some(std::time::Duration::ZERO),
                Self::Rejected(_) | Self::Permanent(_) | Self::AmbiguousLegacyChallenge => None,
            })
            .max();
        let detail = format!(
            "{message}: {}",
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        );
        match minimum {
            Some(minimum) => Self::Retryable { detail, minimum },
            None => Self::Permanent(detail),
        }
    }
}

/// Callback failures may be rendered to the browser and logged. They carry no
/// provider text, request data, or underlying errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthCallbackError {
    StateMismatch,
    MissingIssuer,
    IssuerMismatch,
    Transport,
    TokenEndpoint(TokenHttpClass, Option<StandardTokenError>),
    InvalidTokenResponse,
    GrantValidation,
    Persistence,
    Superseded,
    Reconnect,
    ReadyHandshake,
    ReadyReconnect,
    ReadyOutcomeUnknown,
}

impl std::fmt::Display for OAuthCallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let detail = match self {
            Self::StateMismatch => "No pending MCP sign-in matches this callback (state mismatch).",
            Self::MissingIssuer => {
                "The callback omitted the 'iss' required by the authorization server."
            }
            Self::IssuerMismatch => "The callback 'iss' does not match the authorization server.",
            Self::Transport => "Phoenix could not complete the OAuth token request over HTTP.",
            Self::TokenEndpoint(class, code) => {
                write!(
                    f,
                    "The authorization server rejected the token exchange (HTTP {})",
                    class.label()
                )?;
                if let Some(code) = code {
                    write!(f, ": {}", code.label())?;
                }
                return f.write_str(".");
            }
            Self::InvalidTokenResponse => "The token endpoint returned an unusable OAuth grant.",
            Self::GrantValidation => "Authorization did not grant the configured access.",
            Self::Persistence => "Phoenix could not save the OAuth grant.",
            Self::Superseded => "This MCP sign-in was superseded before it could complete.",
            Self::Reconnect => {
                "The OAuth grant was saved, but Phoenix could not restart the MCP connection."
            }
            Self::ReadyHandshake => {
                "Phoenix could not connect privately with the replacement OAuth grant."
            }
            Self::ReadyReconnect => {
                "The new MCP login was saved, but the connection is not ready. Phoenix will reconnect using the new login."
            }
            Self::ReadyOutcomeUnknown => {
                "Phoenix could not confirm the outcome of the replacement. Check MCP Connections before trying again."
            }
        };
        f.write_str(detail)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenHttpClass {
    Redirect,
    ClientError,
    ServerError,
    Unexpected,
}

impl TokenHttpClass {
    fn label(self) -> &'static str {
        match self {
            Self::Redirect => "3xx",
            Self::ClientError => "4xx",
            Self::ServerError => "5xx",
            Self::Unexpected => "unexpected status class",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StandardTokenError {
    InvalidRequest,
    InvalidClient,
    InvalidGrant,
    UnauthorizedClient,
    UnsupportedGrantType,
    InvalidScope,
    InvalidTarget,
    #[serde(skip)]
    ReportedMissingClientSecret,
}

impl StandardTokenError {
    fn label(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::InvalidClient => "invalid_client",
            Self::InvalidGrant => "invalid_grant",
            Self::UnauthorizedClient => "unauthorized_client",
            Self::UnsupportedGrantType => "unsupported_grant_type",
            Self::InvalidScope => "invalid_scope",
            Self::InvalidTarget => "invalid_target",
            Self::ReportedMissingClientSecret => {
                "invalid_request; token endpoint reported a missing client secret"
            }
        }
    }
}

async fn read_standard_token_error(mut response: reqwest::Response) -> Option<StandardTokenError> {
    #[derive(serde::Deserialize)]
    struct ErrorBody {
        error: StandardTokenError,
        error_description: Option<serde_json::Value>,
    }

    const MAX_ERROR_BYTES: usize = 4096;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_ERROR_BYTES - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let doc = serde_json::from_slice::<ErrorBody>(&body).ok()?;
    Some(
        if doc.error == StandardTokenError::InvalidRequest
            && doc.error_description.as_ref().and_then(Value::as_str)
                == Some("client_secret is missing.")
        {
            StandardTokenError::ReportedMissingClientSecret
        } else {
            doc.error
        },
    )
}

async fn send_token_grant(
    client: &reqwest::Client,
    token_endpoint: &str,
    registration: &OAuthRegistrationRecord,
    mut form: Vec<(&str, &str)>,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut request = client.post(token_endpoint);
    match &registration.client_secret {
        // Exactly one client-authentication method per request (RFC 6749
        // §2.3.1): a Basic-authenticated client must not also carry its
        // identity in the body, or a strict server rejects the grant as
        // invalid_client.
        Some(secret) if registration.token_endpoint_auth_method == "client_secret_basic" => {
            request = request.basic_auth(&registration.client_id, Some(secret));
        }
        // client_secret_post and any unrecognized method carrying a secret:
        // send both halves in the body, the most widely accepted form.
        Some(secret) => {
            form.push(("client_id", &registration.client_id));
            form.push(("client_secret", secret));
        }
        // Public client: body client_id only.
        None => {
            form.push(("client_id", &registration.client_id));
        }
    }
    request.form(&form).send().await
}

async fn refresh_token_response(
    response: reqwest::Response,
    policy: TokenResponsePolicy,
) -> Result<TokenResponse, OAuthRequestError> {
    let status = response.status();
    if matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504) {
        let minimum = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(crate::http::parse_retry_after)
            .unwrap_or_default();
        return Err(OAuthRequestError::Retryable {
            detail: format!("token endpoint temporarily unavailable (HTTP {status})"),
            minimum,
        });
    }
    if status.is_redirection() {
        return Err(OAuthRequestError::Permanent(
            "token endpoint returned a redirect".into(),
        ));
    }
    if !status.is_success() {
        return Err(OAuthRequestError::Rejected(format!(
            "token endpoint rejected the grant (HTTP {status})"
        )));
    }
    let body = response.bytes().await.map_err(|_| {
        OAuthRequestError::Transport("token response body could not be read".into())
    })?;
    decode_token_grant(&body, policy).map_err(|detail| OAuthRequestError::Permanent(detail.into()))
}

#[derive(Clone, Copy)]
enum TokenResponsePolicy {
    Ordinary,
    GmailDesktop,
}

pub(super) fn exact_scope_evidence(scope: &str) -> bool {
    exact_scope_tokens_v1(scope).is_some()
}

fn observe_response_scope(body: &[u8], scope: Option<&Value>) -> ScopeObservation {
    #[derive(serde::Deserialize)]
    struct UniqueScope {
        #[serde(rename = "scope")]
        _scope: Option<serde::de::IgnoredAny>,
    }
    match scope {
        None => ScopeObservation::Omitted,
        Some(Value::String(scope))
            if exact_scope_evidence(scope)
                && serde_json::from_slice::<UniqueScope>(body).is_ok() =>
        {
            ScopeObservation::Reported
        }
        Some(_) => ScopeObservation::Unproven,
    }
}

fn decode_token_grant(
    body: &[u8],
    policy: TokenResponsePolicy,
) -> Result<TokenResponse, &'static str> {
    let doc: Value =
        serde_json::from_slice(body).map_err(|_| "token endpoint returned invalid JSON")?;
    let access_token = doc
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or("token response missing access_token")?;
    // The token rides as `Authorization: Bearer …`; a non-Bearer grant (e.g.
    // DPoP) would be silently misused and surface as opaque 401/refresh
    // loops, so it fails the flow here instead. An omitted token_type is
    // noncompliant (RFC 6749 §5.1) but always means Bearer in practice.
    match doc.get("token_type").and_then(Value::as_str) {
        Some(token_type) if !token_type.eq_ignore_ascii_case("bearer") => {
            return Err("unsupported token_type; only Bearer tokens can be attached");
        }
        Some(_) => {}
        None => tracing::debug!("token response omitted token_type; assuming Bearer"),
    }
    let expiry = doc.get("expires_in").and_then(Value::as_i64);
    let lifetime = match policy {
        TokenResponsePolicy::Ordinary => expiry.unwrap_or(NO_EXPIRY_LIFETIME_SECS),
        TokenResponsePolicy::GmailDesktop => expiry
            .filter(|&lifetime| lifetime > 0)
            .ok_or("token response requires a positive integer expires_in")?,
    };
    let expires_at = now_unix()
        .checked_add(lifetime)
        .ok_or("token response expiry is out of range")?;
    let refresh_token = match (policy, doc.get("refresh_token")) {
        (_, None) => None,
        (TokenResponsePolicy::Ordinary, Some(value)) => value.as_str(),
        (TokenResponsePolicy::GmailDesktop, Some(value)) => Some(
            value
                .as_str()
                .filter(|token| !token.trim().is_empty())
                .ok_or("token response supplied an invalid refresh_token")?,
        ),
    };
    Ok(TokenResponse {
        scope_observation: observe_response_scope(body, doc.get("scope")),
        access_token: access_token.to_string(),
        refresh_token: refresh_token.map(str::to_string),
        expires_at,
        exact_scope_encoding: doc.get("scope").is_none_or(|value| {
            value
                .as_str()
                .is_some_and(|scope| scope.split(' ').all(is_exact_scope_token))
        }),
        scopes: doc
            .get("scope")
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().map(str::to_string).collect()),
    })
}

/// Exchange an authorization code (plus PKCE verifier and RFC 8707 resource
/// indicator) for tokens (REQ-MCP-011).
///
/// # Errors
/// Returns a redacted callback diagnostic when the grant fails.
pub(super) async fn exchange_code(
    client: &reqwest::Client,
    token_endpoint: &str,
    registration: &OAuthRegistrationRecord,
    redirect_uri: &str,
    code: &str,
    pkce_verifier: &str,
    resource: &str,
) -> Result<TokenResponse, OAuthCallbackError> {
    let response = send_token_grant(
        client,
        token_endpoint,
        registration,
        vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", pkce_verifier),
            ("resource", resource),
        ],
    )
    .await
    .map_err(|_| OAuthCallbackError::Transport)?;
    callback_token_response(response, TokenResponsePolicy::Ordinary).await
}

async fn callback_token_response(
    response: reqwest::Response,
    policy: TokenResponsePolicy,
) -> Result<TokenResponse, OAuthCallbackError> {
    let status = response.status();
    if !status.is_success() {
        let (class, code) = if status.is_redirection() {
            (TokenHttpClass::Redirect, None)
        } else if status.is_client_error() {
            (
                TokenHttpClass::ClientError,
                read_standard_token_error(response).await,
            )
        } else if status.is_server_error() {
            (
                TokenHttpClass::ServerError,
                read_standard_token_error(response).await,
            )
        } else {
            (TokenHttpClass::Unexpected, None)
        };
        return Err(OAuthCallbackError::TokenEndpoint(class, code));
    }
    let body = response
        .bytes()
        .await
        .map_err(|_| OAuthCallbackError::Transport)?;
    decode_token_grant(&body, policy).map_err(|_| OAuthCallbackError::InvalidTokenResponse)
}

/// Exchange a Gmail Desktop authorization code with the fixed first-party
/// token endpoint. This grant always uses `client_secret_post`; its client
/// secret is never sent in an Authorization header.
pub(super) async fn exchange_gmail_desktop_code(
    client_id: &str,
    secret: &str,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
) -> Result<TokenResponse, OAuthCallbackError> {
    gmail_desktop_code_request(
        gmail_desktop_token_client().map_err(|_| OAuthCallbackError::Transport)?,
        &gmail_desktop_token_endpoint(),
        client_id,
        secret,
        redirect_uri,
        code,
        verifier,
    )
    .await
}

/// Refresh a Gmail Desktop grant at its fixed first-party token endpoint.
pub(super) async fn refresh_gmail_desktop_grant(
    client_id: &str,
    secret: &str,
    refresh_token: &str,
) -> Result<TokenResponse, OAuthRequestError> {
    gmail_desktop_refresh_request(
        gmail_desktop_token_client()?,
        &gmail_desktop_token_endpoint(),
        client_id,
        secret,
        refresh_token,
    )
    .await
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT: String;
    pub(super) static GMAIL_DESKTOP_TEST_DISCOVERY_ORIGIN: String;
}

#[cfg(not(test))]
fn gmail_desktop_token_endpoint() -> String {
    #[cfg(feature = "gmail-desktop-test-support")]
    if let Some(url) = super::gmail_desktop::fixture_url(super::gmail_desktop::TOKEN_ENDPOINT) {
        return url.to_string();
    }
    super::gmail_desktop::TOKEN_ENDPOINT.to_owned()
}

#[cfg(test)]
fn gmail_desktop_token_endpoint() -> String {
    GMAIL_DESKTOP_TEST_TOKEN_ENDPOINT
        .try_with(|endpoint| gmail_desktop_test_url(endpoint).to_string())
        .expect("Gmail Desktop token tests must provide a synthetic endpoint")
}

#[cfg(test)]
pub(super) fn gmail_desktop_test_url(endpoint: &str) -> reqwest::Url {
    let url = reqwest::Url::parse(endpoint).expect("valid synthetic Gmail Desktop URL");
    assert!(
        url.scheme() == "http"
            && url
                .host_str()
                .and_then(|host| host.parse::<std::net::Ipv4Addr>().ok())
                .is_some_and(|ip| ip.is_loopback())
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "synthetic Gmail Desktop URL must use numeric IPv4 loopback"
    );
    url
}

async fn fetch_gmail_desktop_metadata(
    client: &reqwest::Client,
    url: &str,
) -> Result<Value, OAuthRequestError> {
    #[cfg(test)]
    let endpoint = GMAIL_DESKTOP_TEST_DISCOVERY_ORIGIN
        .try_with(|origin| {
            let mut endpoint = gmail_desktop_test_url(origin);
            assert_eq!(endpoint.path(), "/", "use a synthetic discovery origin");
            let pinned = reqwest::Url::parse(url).expect("valid pinned discovery URL");
            endpoint.set_path(pinned.path());
            endpoint
        })
        .expect("Gmail Desktop discovery tests must provide a synthetic origin");
    #[cfg(test)]
    let url = endpoint.as_str();
    #[cfg(all(not(test), feature = "gmail-desktop-test-support"))]
    if let Some(endpoint) = super::gmail_desktop::fixture_url(url) {
        return fetch_json(client, endpoint.as_str()).await;
    }
    fetch_json(client, url).await
}

pub(super) async fn fetch_gmail_desktop_resource_metadata(
    client: &reqwest::Client,
    challenge: &HashMap<String, String>,
) -> Result<ProtectedResourceMetadata, OAuthRequestError> {
    let candidates = prm_well_known_candidates(super::gmail_desktop::RESOURCE);
    let candidate = match challenge.get("resource_metadata") {
        Some(url) if candidates.contains(url) => url,
        None => candidates.first().ok_or_else(desktop_metadata_mismatch)?,
        Some(_) => return Err(desktop_metadata_mismatch()),
    };
    let doc = fetch_gmail_desktop_metadata(client, candidate).await?;
    parse_gmail_desktop_resource_metadata(&doc)
}

fn parse_gmail_desktop_resource_metadata(
    doc: &Value,
) -> Result<ProtectedResourceMetadata, OAuthRequestError> {
    let authorization_servers = string_list(doc.get("authorization_servers"));
    if doc.get("resource").and_then(Value::as_str) != Some(super::gmail_desktop::RESOURCE)
        || !authorization_servers.iter().any(|server| {
            server == super::gmail_desktop::ISSUER
                || server == super::gmail_desktop::ADVERTISED_AUTHORIZATION_SERVER
        })
    {
        return Err(desktop_metadata_mismatch());
    }
    Ok(ProtectedResourceMetadata {
        authorization_servers,
        scopes_supported: string_list(doc.get("scopes_supported")),
    })
}

pub(super) async fn fetch_gmail_desktop_auth_metadata(
    client: &reqwest::Client,
) -> Result<AuthServerMetadata, OAuthRequestError> {
    let doc = fetch_gmail_desktop_metadata(
        client,
        "https://accounts.google.com/.well-known/openid-configuration",
    )
    .await?;
    parse_gmail_desktop_auth_metadata(&doc)
}

fn parse_gmail_desktop_auth_metadata(doc: &Value) -> Result<AuthServerMetadata, OAuthRequestError> {
    use super::gmail_desktop as desktop;
    if doc.get("issuer").and_then(Value::as_str) != Some(desktop::ISSUER)
        || doc.get("authorization_endpoint").and_then(Value::as_str)
            != Some(desktop::AUTHORIZATION_ENDPOINT)
        || doc.get("token_endpoint").and_then(Value::as_str) != Some(desktop::TOKEN_ENDPOINT)
        || !string_list(doc.get("code_challenge_methods_supported"))
            .iter()
            .any(|m| m == "S256")
    {
        return Err(desktop_metadata_mismatch());
    }
    Ok(AuthServerMetadata {
        issuer: desktop::ISSUER.into(),
        authorization_endpoint: desktop::AUTHORIZATION_ENDPOINT.into(),
        token_endpoint: desktop::TOKEN_ENDPOINT.into(),
        registration_endpoint: None,
        iss_parameter_supported: doc
            .get("authorization_response_iss_parameter_supported")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn desktop_metadata_mismatch() -> OAuthRequestError {
    OAuthRequestError::Permanent(
        "Gmail Desktop authorization metadata does not match Google endpoints and PKCE".into(),
    )
}

pub(super) fn gmail_desktop_token_client() -> Result<reqwest::Client, OAuthRequestError> {
    super::gmail_desktop::http_client_builder()
        .timeout(OAUTH_HTTP_TIMEOUT)
        .build()
        .map_err(|_| OAuthRequestError::Permanent("could not initialize OAuth HTTP client".into()))
}

async fn gmail_desktop_code_request(
    client: reqwest::Client,
    endpoint: &str,
    client_id: &str,
    secret: &str,
    redirect_uri: &str,
    code: &str,
    verifier: &str,
) -> Result<TokenResponse, OAuthCallbackError> {
    let response = client
        .post(endpoint)
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("client_secret", secret),
            ("redirect_uri", redirect_uri),
            ("code", code),
            ("code_verifier", verifier),
            ("resource", super::gmail_desktop::RESOURCE),
        ])
        .send()
        .await
        .map_err(|_| OAuthCallbackError::Transport)?;
    callback_token_response(response, TokenResponsePolicy::GmailDesktop).await
}

async fn gmail_desktop_refresh_request(
    client: reqwest::Client,
    endpoint: &str,
    client_id: &str,
    secret: &str,
    refresh_token: &str,
) -> Result<TokenResponse, OAuthRequestError> {
    let response = client
        .post(endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("client_secret", secret),
            ("refresh_token", refresh_token),
            ("resource", super::gmail_desktop::RESOURCE),
        ])
        .send()
        .await
        .map_err(OAuthRequestError::request)?;
    refresh_token_response(response, TokenResponsePolicy::GmailDesktop).await
}

/// Exchange a refresh token for a new access token (REQ-MCP-012), with the
/// RFC 8707 resource indicator keeping the replacement audience-bound.
///
/// # Errors
/// Returns a [`OAuthRequestError`] when the grant fails.
pub async fn refresh_grant(
    client: &reqwest::Client,
    token_endpoint: &str,
    registration: &OAuthRegistrationRecord,
    refresh_token: &str,
    resource: &str,
) -> Result<TokenResponse, OAuthRequestError> {
    refresh_grant_with_policy(
        client,
        token_endpoint,
        registration,
        refresh_token,
        resource,
        false,
    )
    .await
}

pub(super) async fn refresh_grant_with_policy(
    client: &reqwest::Client,
    token_endpoint: &str,
    registration: &OAuthRegistrationRecord,
    refresh_token: &str,
    resource: &str,
    broker: bool,
) -> Result<TokenResponse, OAuthRequestError> {
    let response = send_token_grant(
        client,
        token_endpoint,
        registration,
        vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("resource", resource),
        ],
    )
    .await
    .map_err(OAuthRequestError::request)?;
    if broker && !response.status().is_success() {
        if response.status() == reqwest::StatusCode::BAD_REQUEST
            && read_standard_token_error(response).await == Some(StandardTokenError::InvalidGrant)
        {
            return Err(OAuthRequestError::Rejected("saved grant rejected".into()));
        }
        return Err(OAuthRequestError::Permanent(
            "saved token endpoint unavailable".into(),
        ));
    }
    if broker {
        let body = response.bytes().await.map_err(|_| {
            OAuthRequestError::Rejected("successful broker rotation could not be read".into())
        })?;
        return decode_broker_token_grant(&body)
            .map_err(|detail| OAuthRequestError::Rejected(detail.into()));
    }
    refresh_token_response(response, TokenResponsePolicy::Ordinary).await
}

fn decode_broker_token_grant(body: &[u8]) -> Result<TokenResponse, &'static str> {
    #[derive(serde::Deserialize)]
    struct BearerMembers {
        #[serde(rename = "access_token")]
        _access: Option<serde::de::IgnoredAny>,
        #[serde(rename = "token_type")]
        _kind: Option<serde::de::IgnoredAny>,
        #[serde(rename = "expires_in")]
        _expiry: Option<serde::de::IgnoredAny>,
        #[serde(rename = "scope")]
        _scope: Option<serde::de::IgnoredAny>,
    }
    #[derive(serde::Deserialize)]
    struct RefreshMember {
        #[serde(rename = "refresh_token")]
        _refresh: Option<serde::de::IgnoredAny>,
    }
    // A 2xx can spend a refresh token even when the returned bearer is unusable.
    // Decode a uniquely provided rotation independently; ambiguous refresh evidence
    // retires the predecessor rather than replaying a possibly consumed token.
    serde_json::from_slice::<RefreshMember>(body)
        .map_err(|_| "broker rotation credential is ambiguous")?;
    let doc: Value =
        serde_json::from_slice(body).map_err(|_| "broker rotation could not be decoded")?;
    let refresh_token = doc
        .get("refresh_token")
        .map(|value| {
            value
                .as_str()
                .filter(|token| !token.trim().is_empty())
                .ok_or("broker rotation credential is invalid")
                .map(str::to_owned)
        })
        .transpose()?;
    let unique_bearer_members = serde_json::from_slice::<BearerMembers>(body).is_ok();
    let bearer_fields_valid = doc.get("token_type").is_none_or(|value| {
        value
            .as_str()
            .is_some_and(|kind| kind.eq_ignore_ascii_case("bearer"))
    }) && doc
        .get("expires_in")
        .is_none_or(|value| value.as_i64().is_some_and(|expiry| expiry > 0));
    let mut token = match decode_token_grant(body, TokenResponsePolicy::Ordinary) {
        Ok(token) if bearer_fields_valid => token,
        Ok(_) | Err(_) => TokenResponse {
            scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
            access_token: String::new(),
            refresh_token: refresh_token.clone(),
            expires_at: now_unix(),
            exact_scope_encoding: false,
            scopes: None,
        },
    };
    token.exact_scope_encoding &= unique_bearer_members
        && token.scopes.as_ref().is_none_or(|scopes| {
            scopes
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == scopes.len()
        });
    if !token.exact_scope_encoding || !usable_broker_bearer(&token.access_token) {
        token.scope_observation = ScopeObservation::Unproven;
    }
    if !unique_bearer_members {
        token.access_token.clear();
    }
    if refresh_token.is_none()
        && (!usable_broker_bearer(&token.access_token) || !token.exact_scope_encoding)
    {
        return Err("malformed broker rotation has no verified replacement credential");
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_observation_does_not_change_compatible_token_decoding() {
        for (raw, expected) in [
            (r#"{"access_token":"fixture"}"#, ScopeObservation::Omitted),
            (
                r#"{"access_token":"fixture","scope":"read,write"}"#,
                ScopeObservation::Reported,
            ),
            (
                r#"{"access_token":"fixture","scope":null}"#,
                ScopeObservation::Unproven,
            ),
            (
                r#"{"access_token":"fixture","scope":null,"scope":"read"}"#,
                ScopeObservation::Unproven,
            ),
            (
                r#"{"access_token":"fixture","scope":"read read"}"#,
                ScopeObservation::Unproven,
            ),
            (
                r#"{"access_token":"fixture","scope":"read  write"}"#,
                ScopeObservation::Unproven,
            ),
        ] {
            let token = decode_token_grant(raw.as_bytes(), TokenResponsePolicy::Ordinary).unwrap();
            assert_eq!(token.scope_observation, expected);
        }
    }

    #[test]
    fn broker_token_scope_evidence_is_unambiguous() {
        for (raw, exact) in [
            (r#"{"access_token":"next","refresh_token":"rotated"}"#, true),
            (
                r#"{"access_token":"next","refresh_token":"rotated","scope":"read write"}"#,
                true,
            ),
            (
                r#"{"access_token":"next","refresh_token":"rotated","scope":null}"#,
                false,
            ),
            (
                r#"{"access_token":"next","refresh_token":"rotated","scope":"read","scope":"write"}"#,
                false,
            ),
            (
                r#"{"access_token":"next","refresh_token":"rotated","scope":"read read"}"#,
                false,
            ),
        ] {
            let token = decode_broker_token_grant(raw.as_bytes()).unwrap();
            assert_eq!(token.exact_scope_encoding, exact);
            assert_eq!(token.refresh_token.as_deref(), Some("rotated"));
        }
    }

    #[test]
    fn broker_retains_a_certain_rotation_even_without_a_usable_bearer() {
        for raw in [
            br#"{"refresh_token":"rotated"}"#.as_slice(),
            br#"{"access_token":7,"refresh_token":"rotated"}"#,
            br#"{"access_token":"new","token_type":"DPoP","refresh_token":"rotated"}"#,
            br#"{"access_token":"new","token_type":null,"refresh_token":"rotated"}"#,
        ] {
            let response = decode_broker_token_grant(raw).unwrap();
            assert!(response.access_token.is_empty());
            assert!(!response.exact_scope_encoding);
            assert_eq!(response.refresh_token.as_deref(), Some("rotated"));
        }
        for raw in [
            br#"{"access_token":"new","refresh_token":null}"#.as_slice(),
            br#"{"access_token":7}"#,
            br#"{"access_token":"new","scope":null}"#,
            br#"{"access_token":"new","token_type":"DPoP"}"#,
            br#"{"refresh_token":"one","refresh_token":"two"}"#,
        ] {
            assert!(decode_broker_token_grant(raw).is_err());
        }
    }

    #[test]
    fn ordinary_token_grants_keep_the_missing_expiry_fallback() {
        let before = now_unix();
        let response = decode_token_grant(
            br#"{"access_token":"access"}"#,
            TokenResponsePolicy::Ordinary,
        )
        .expect("ordinary grants allow an omitted expires_in");
        assert!(
            (before + NO_EXPIRY_LIFETIME_SECS..=now_unix() + NO_EXPIRY_LIFETIME_SECS)
                .contains(&response.expires_at)
        );
    }

    #[test]
    fn gmail_desktop_discovery_accepts_only_the_pinned_google_identifiers() {
        use super::super::gmail_desktop as desktop;
        for server in [desktop::ADVERTISED_AUTHORIZATION_SERVER, desktop::ISSUER] {
            let doc = serde_json::json!({
                "resource": desktop::RESOURCE,
                "authorization_servers": [server],
            });
            assert!(parse_gmail_desktop_resource_metadata(&doc).is_ok());
        }
        for (resource, server) in [
            (desktop::RESOURCE, "https://accounts.google.com/other"),
            (desktop::RESOURCE, "https://accounts.google.com.example/"),
            (
                "https://gmailmcp.googleapis.com/mcp/v1self",
                desktop::ADVERTISED_AUTHORIZATION_SERVER,
            ),
        ] {
            let doc = serde_json::json!({"resource": resource, "authorization_servers": [server]});
            assert!(parse_gmail_desktop_resource_metadata(&doc).is_err());
        }
    }

    #[test]
    fn gmail_desktop_authorize_url_requires_exact_metadata_and_s256() {
        use super::super::gmail_desktop as desktop;
        let doc = serde_json::json!({
            "issuer": desktop::ISSUER,
            "authorization_endpoint": desktop::AUTHORIZATION_ENDPOINT,
            "token_endpoint": desktop::TOKEN_ENDPOINT,
            "registration_endpoint": "https://example.invalid/register",
            "code_challenge_methods_supported": ["S256"],
        });
        for (field, bad) in [
            ("issuer", serde_json::json!("https://accounts.google.com/")),
            (
                "authorization_endpoint",
                serde_json::json!("https://example.invalid/auth"),
            ),
            (
                "token_endpoint",
                serde_json::json!("https://example.invalid/token"),
            ),
            (
                "code_challenge_methods_supported",
                serde_json::json!(["plain"]),
            ),
        ] {
            let mut changed = doc.clone();
            changed[field] = bad;
            assert!(
                parse_gmail_desktop_auth_metadata(&changed).is_err(),
                "accepted {field}"
            );
        }
        let metadata = parse_gmail_desktop_auth_metadata(&doc).unwrap();
        assert!(metadata.registration_endpoint.is_none());
        let callback = "http://127.0.0.1:43123/chosen-callback";
        let url = build_authorization_url(
            &metadata,
            &OAuthRegistrationRecord {
                client_id: "fixture-client".into(),
                auth_server: desktop::ISSUER.into(),
                client_secret: None,
                token_endpoint_auth_method: "client_secret_post".into(),
                redirect_uri: None,
            },
            callback,
            "state",
            "challenge",
            desktop::RESOURCE,
            &["fixture.scope".into()],
        )
        .unwrap();
        let url = reqwest::Url::parse(&url).unwrap();
        assert_eq!(
            url.as_str().split_once('?').unwrap().0,
            desktop::AUTHORIZATION_ENDPOINT
        );
        assert_eq!(
            url.query_pairs().into_owned().collect::<HashMap<_, _>>(),
            [
                ("client_id", "fixture-client"),
                ("redirect_uri", callback),
                ("response_type", "code"),
                ("state", "state"),
                ("code_challenge", "challenge"),
                ("code_challenge_method", "S256"),
                ("resource", desktop::RESOURCE),
                ("scope", "fixture.scope"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
        );
    }

    async fn fake_token_endpoint(
        status: &str,
        location: Option<String>,
        response_body: &str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake token endpoint");
        let address = listener.local_addr().expect("local address");
        let body = response_body.to_owned();
        let status = status.to_owned();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept request");
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let n = stream.read(&mut buffer).await.expect("read request");
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..n]);
                if let Some(header_end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if request.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
            }
            let location = location.map_or_else(String::new, |url| format!("Location: {url}\r\n"));
            let response = format!(
                "HTTP/1.1 {status}\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            String::from_utf8_lossy(&request).into_owned()
        });
        (format!("http://{address}/token"), handle)
    }

    #[tokio::test]
    async fn gmail_desktop_code_and_refresh_use_post_forms() {
        let (endpoint, request) = fake_token_endpoint(
            "200 OK",
            None,
            r#"{"access_token":"access","refresh_token":"refresh","expires_in":3600,"token_type":"Bearer"}"#,
        )
        .await;
        let response = gmail_desktop_code_request(
            gmail_desktop_token_client().expect("client"),
            &endpoint,
            "client-id",
            "client-secret",
            "http://127.0.0.1/callback",
            "auth-code",
            "pkce-verifier",
        )
        .await
        .expect("code exchange succeeds");
        assert_eq!(response.access_token, "access");
        assert_eq!(response.refresh_token.as_deref(), Some("refresh"));
        let debug = format!("{response:?}");
        assert!(!debug.contains("access") && !debug.contains("refresh"));
        let request = request.await.expect("server task");
        assert!(request.starts_with("POST /token HTTP/1.1\r\n"));
        assert!(request
            .to_ascii_lowercase()
            .contains("content-type: application/x-www-form-urlencoded"));
        for field in [
            "grant_type=authorization_code",
            "client_id=client-id",
            "client_secret=client-secret",
            "redirect_uri=http%3A%2F%2F127.0.0.1%2Fcallback",
            "code=auth-code",
            "code_verifier=pkce-verifier",
        ] {
            assert!(request.contains(field), "missing form field {field}");
        }
        let mut expected_resource = reqwest::Url::parse("http://local/").expect("test URL");
        expected_resource
            .query_pairs_mut()
            .append_pair("resource", super::super::gmail_desktop::RESOURCE);
        assert!(request.contains(expected_resource.query().expect("resource query")));
        assert!(!request
            .to_ascii_lowercase()
            .contains("authorization: basic"));

        let (endpoint, request) = fake_token_endpoint(
            "200 OK",
            None,
            r#"{"access_token":"new-access","expires_in":3600,"token_type":"Bearer"}"#,
        )
        .await;
        let response = gmail_desktop_refresh_request(
            gmail_desktop_token_client().expect("client"),
            &endpoint,
            "client-id",
            "client-secret",
            "old-refresh",
        )
        .await
        .expect("refresh succeeds");
        assert_eq!(response.access_token, "new-access");
        let request = request.await.expect("server task");
        assert!(request.starts_with("POST /token HTTP/1.1\r\n"));
        for field in [
            "grant_type=refresh_token",
            "client_id=client-id",
            "client_secret=client-secret",
            "refresh_token=old-refresh",
        ] {
            assert!(request.contains(field), "missing form field {field}");
        }
        let mut expected_resource = reqwest::Url::parse("http://local/").expect("test URL");
        expected_resource
            .query_pairs_mut()
            .append_pair("resource", super::super::gmail_desktop::RESOURCE);
        assert!(request.contains(expected_resource.query().expect("resource query")));
        assert!(!request.contains("redirect_uri="));
        assert!(!request.contains("code_verifier="));
    }

    #[tokio::test]
    async fn gmail_desktop_token_posts_do_not_follow_method_preserving_redirects() {
        for exchange in [true, false] {
            // Serve a response even if the redirect guard regresses, so the
            // negative assertion doesn't depend on a network timeout.
            let (target, attempted) = fake_token_endpoint("200 OK", None, "{}").await;
            let (endpoint, initial) =
                fake_token_endpoint("307 Temporary Redirect", Some(target), "{}").await;
            let client = gmail_desktop_token_client().unwrap();
            if exchange {
                assert_eq!(
                    gmail_desktop_code_request(
                        client,
                        &endpoint,
                        "client-id",
                        "secret",
                        "http://127.0.0.1/cb",
                        "code",
                        "verifier"
                    )
                    .await
                    .err(),
                    Some(OAuthCallbackError::TokenEndpoint(
                        TokenHttpClass::Redirect,
                        None
                    )),
                );
            } else {
                assert!(matches!(
                    gmail_desktop_refresh_request(
                        client,
                        &endpoint,
                        "client-id",
                        "secret",
                        "refresh"
                    )
                    .await,
                    Err(OAuthRequestError::Permanent(_))
                ));
            }
            assert!(initial.await.unwrap().contains("client_secret=secret"));
            assert!(!attempted.is_finished());
            attempted.abort();
        }
    }

    #[tokio::test]
    async fn gmail_desktop_token_failures_do_not_echo_provider_fields() {
        const BODY: &str = r#"{"error":"invalid_grant","error_description":"provider-marker secret-marker code-marker refresh-marker"}"#;
        let (endpoint, attempt) = fake_token_endpoint("400 Bad Request", None, BODY).await;
        let failure = gmail_desktop_code_request(
            gmail_desktop_token_client().unwrap(),
            &endpoint,
            "id",
            "secret-marker",
            "http://127.0.0.1/cb",
            "code-marker",
            "verifier",
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(
            failure,
            OAuthCallbackError::TokenEndpoint(TokenHttpClass::ClientError, Some(_))
        ));
        assert!(attempt.await.unwrap().contains("code=code-marker"));
        let (endpoint, attempt) = fake_token_endpoint("503 Service Unavailable", None, BODY).await;
        let refresh = gmail_desktop_refresh_request(
            gmail_desktop_token_client().unwrap(),
            &endpoint,
            "id",
            "secret-marker",
            "refresh-marker",
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(refresh, OAuthRequestError::Retryable { .. }));
        assert!(attempt
            .await
            .unwrap()
            .contains("refresh_token=refresh-marker"));
        for marker in [
            "provider-marker",
            "secret-marker",
            "code-marker",
            "refresh-marker",
        ] {
            assert!(!failure.to_string().contains(marker));
            assert!(!refresh.to_string().contains(marker));
        }
    }

    #[test]
    fn bounded_legacy_challenge_rejects_ambiguous_parameters() {
        let challenge = r#"Bearer resource_metadata="https://fixture.invalid/meta?hint=a,b", scope="read,events""#;
        assert_eq!(
            exact_legacy_bearer_challenge(challenge).unwrap()["scope"],
            "read,events"
        );
        for suffix in [
            r#", scope="read""#,
            r#", Scope="read""#,
            r#", Bearer scope="read""#,
            ", scope=\"unclosed",
        ] {
            assert!(exact_legacy_bearer_challenge(&format!("{challenge}{suffix}")).is_none());
        }
        let repeated = format!(r#"{challenge}, scope="read""#);
        assert_eq!(parse_bearer_challenge(&repeated)["scope"], "read");
    }

    #[test]
    fn bearer_challenge_parses_quoted_and_unquoted_params() {
        let params = parse_bearer_challenge(
            "Bearer realm=\"mcp\", resource_metadata=\"https://h/.well-known/oauth-protected-resource/mcp\", scope=\"a b\", error=insufficient_scope",
        );
        assert_eq!(params.get("realm").map(String::as_str), Some("mcp"));
        assert_eq!(
            params.get("resource_metadata").map(String::as_str),
            Some("https://h/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(params.get("scope").map(String::as_str), Some("a b"));
        assert_eq!(
            params.get("error").map(String::as_str),
            Some("insufficient_scope")
        );
        assert!(is_insufficient_scope_challenge(
            "Bearer error=insufficient_scope, scope=\"x\""
        ));
        assert!(!is_insufficient_scope_challenge("Bearer realm=\"mcp\""));
    }

    #[test]
    fn bearer_challenge_tolerates_other_schemes_and_garbage() {
        assert!(parse_bearer_challenge("Basic realm=\"x\"").is_empty());
        assert!(parse_bearer_challenge("").is_empty());
        let params = parse_bearer_challenge("Bearer");
        assert!(params.is_empty());
    }

    #[test]
    fn bearer_challenge_is_selected_among_multiple_schemes() {
        // Repeated headers, Bearer second.
        let values = ["Basic realm=\"legacy\"", "Bearer scope=\"a\""];
        assert_eq!(
            select_bearer_challenge(values.into_iter()).as_deref(),
            Some("Bearer scope=\"a\"")
        );

        // Both challenges combined in one header value.
        let combined = "Basic realm=\"legacy\", Bearer error=insufficient_scope, scope=\"w\"";
        let selected = select_bearer_challenge(std::iter::once(combined)).expect("bearer found");
        assert!(is_insufficient_scope_challenge(&selected));

        // Case-insensitive scheme; a `bearer`-prefixed parameter name or
        // token (`bearerish=1`) is not a scheme match.
        assert!(select_bearer_challenge(std::iter::once("bearer realm=\"x\"")).is_some());
        assert_eq!(
            select_bearer_challenge(std::iter::once("Basic bearerish=1")),
            None
        );
        assert_eq!(select_bearer_challenge(std::iter::empty()), None);
    }

    #[test]
    fn issuer_normalization_drops_trailing_slash() {
        assert_eq!(
            normalize_issuer("https://as.example/"),
            "https://as.example"
        );
        assert_eq!(normalize_issuer("https://as.example"), "https://as.example");
        assert_eq!(
            normalize_issuer("https://as.example/tenant/"),
            "https://as.example/tenant"
        );
    }

    #[test]
    fn advertised_issuer_strict_requires_exact_match() {
        // A trailing-slash difference is not a mismatch.
        assert_eq!(
            check_advertised_issuer(
                "https://as.example/",
                "https://as.example",
                IssuerTrust::Strict
            ),
            IssuerCheck::Ok
        );
        // A genuine mismatch is rejected under Strict (RFC 8414 §3.3 mix-up
        // defense) — the path a directly-named authorization server takes.
        assert!(matches!(
            check_advertised_issuer(
                "https://slack.com",
                "https://mcp.slack.com",
                IssuerTrust::Strict
            ),
            IssuerCheck::Rejected(_)
        ));
    }

    #[test]
    fn advertised_issuer_resource_advertised_accepts_mismatch() {
        // The resource pointed us here, so the metadata's self-declared issuer
        // is accepted even when it differs from the fetch URL (Slack serves AS
        // metadata from mcp.slack.com but issues under slack.com).
        assert_eq!(
            check_advertised_issuer(
                "https://slack.com",
                "https://mcp.slack.com",
                IssuerTrust::ResourceAdvertised
            ),
            IssuerCheck::Accepted
        );
        // An exact match is still the unremarkable Ok, not Accepted.
        assert_eq!(
            check_advertised_issuer(
                "https://mcp.slack.com",
                "https://mcp.slack.com",
                IssuerTrust::ResourceAdvertised
            ),
            IssuerCheck::Ok
        );
    }

    #[test]
    fn advertised_issuer_empty_always_rejected() {
        // An absent issuer cannot key a registration, under either trust mode.
        for trust in [IssuerTrust::Strict, IssuerTrust::ResourceAdvertised] {
            assert!(matches!(
                check_advertised_issuer("", "https://mcp.slack.com", trust),
                IssuerCheck::Rejected(_)
            ));
        }
    }

    #[test]
    fn canonical_resource_normalizes_case_port_and_fragment() {
        assert_eq!(
            canonical_resource("HTTPS://Example.COM:443/MCP/#frag"),
            "https://example.com/MCP/"
        );
        // Path bytes are preserved: a trailing slash names a different
        // resource, and only the bare root path normalizes away.
        assert_ne!(
            canonical_resource("https://host/mcp/"),
            canonical_resource("https://host/mcp")
        );
        assert_eq!(canonical_resource("https://host/"), "https://host");
        assert_eq!(
            canonical_resource("http://host:8080/mcp"),
            "http://host:8080/mcp"
        );
        assert_eq!(canonical_resource("https://host"), "https://host");
        // Path case is preserved — only scheme/host are case-insensitive.
        assert_eq!(
            canonical_resource("https://host/Path?x=1"),
            "https://host/Path?x=1"
        );
        // IPv6 literals keep their brackets.
        assert_eq!(
            canonical_resource("http://[::1]:8080/mcp"),
            "http://[::1]:8080/mcp"
        );
        assert_eq!(
            canonical_resource("https://[2001:DB8::1]/mcp"),
            "https://[2001:db8::1]/mcp"
        );
    }

    #[test]
    fn prm_candidates_prefer_path_aware_location() {
        assert_eq!(
            prm_well_known_candidates("https://h.example/mcp"),
            vec![
                "https://h.example/.well-known/oauth-protected-resource/mcp",
                "https://h.example/.well-known/oauth-protected-resource",
            ]
        );
        assert_eq!(
            prm_well_known_candidates("https://h.example/"),
            vec!["https://h.example/.well-known/oauth-protected-resource"]
        );
    }

    #[test]
    fn origin_from_resource_drives_same_origin_authorization_metadata_candidates() {
        let origin = origin_from_url("https://mcp.atlassian.com/v1/mcp").expect("origin");
        assert_eq!(origin, "https://mcp.atlassian.com");
        assert_eq!(
            as_metadata_candidates(&origin),
            vec![
                "https://mcp.atlassian.com/.well-known/oauth-authorization-server",
                "https://mcp.atlassian.com/.well-known/openid-configuration",
            ]
        );
    }

    #[test]
    fn auth_server_metadata_issuer_requires_core_fields() {
        let metadata = serde_json::json!({
            "issuer": "https://cf.mcp.atlassian.com",
            "authorization_endpoint": "https://mcp.atlassian.com/v1/authorize",
            "token_endpoint": "https://cf.mcp.atlassian.com/v1/token",
        });
        assert_eq!(
            auth_server_issuer_from_metadata(&metadata),
            Some("https://cf.mcp.atlassian.com")
        );

        let incomplete = serde_json::json!({
            "issuer": "https://cf.mcp.atlassian.com",
            "authorization_endpoint": "https://mcp.atlassian.com/v1/authorize",
        });
        assert_eq!(auth_server_issuer_from_metadata(&incomplete), None);
    }

    #[test]
    fn as_metadata_candidates_cover_8414_and_oidc_forms() {
        assert_eq!(
            as_metadata_candidates("https://as.example"),
            vec![
                "https://as.example/.well-known/oauth-authorization-server",
                "https://as.example/.well-known/openid-configuration",
            ]
        );
        assert_eq!(
            as_metadata_candidates("https://as.example/tenant"),
            vec![
                "https://as.example/.well-known/oauth-authorization-server/tenant",
                "https://as.example/.well-known/openid-configuration/tenant",
                "https://as.example/tenant/.well-known/openid-configuration",
            ]
        );
    }

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let pair = generate_pkce();
        assert!(pair.verifier.len() >= 43 && pair.verifier.len() <= 128);
        let digest = Sha256::digest(pair.verifier.as_bytes());
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
        assert_eq!(pair.challenge, expected);
        // Two flows never share a verifier or nonce.
        assert_ne!(generate_pkce().verifier, pair.verifier);
        assert_ne!(generate_state_nonce(), generate_state_nonce());
    }

    #[test]
    fn authorization_url_carries_pkce_state_resource_and_scopes() {
        let metadata = AuthServerMetadata {
            issuer: "https://as.example".to_string(),
            authorization_endpoint: "https://as.example/authorize".to_string(),
            token_endpoint: "https://as.example/token".to_string(),
            registration_endpoint: None,
            iss_parameter_supported: true,
        };
        let registration = OAuthRegistrationRecord {
            auth_server: "https://as.example".to_string(),
            client_id: "cid".to_string(),
            client_secret: None,
            token_endpoint_auth_method: "none".to_string(),
            redirect_uri: None,
        };
        let url = build_authorization_url(
            &metadata,
            &registration,
            "http://localhost:8031/api/mcp/oauth/callback",
            "nonce",
            "challenge",
            "https://mcp.example/mcp",
            &["read".to_string(), "write".to_string()],
        )
        .expect("url");
        let parsed = reqwest::Url::parse(&url).expect("valid url");
        let q: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(q.get("client_id").map(String::as_str), Some("cid"));
        assert_eq!(q.get("state").map(String::as_str), Some("nonce"));
        assert_eq!(
            q.get("code_challenge").map(String::as_str),
            Some("challenge")
        );
        assert_eq!(
            q.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            q.get("resource").map(String::as_str),
            Some("https://mcp.example/mcp")
        );
        assert_eq!(q.get("scope").map(String::as_str), Some("read write"));
    }
}
