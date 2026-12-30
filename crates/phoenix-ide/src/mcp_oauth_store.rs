//! Database-backed `OAuthStore` for the MCP client (REQ-MCP-010, REQ-MCP-012).
//!
//! The MCP manager lives in `phoenix-tools`, which does not depend on
//! `phoenix-db`; this adapter bridges the manager's `OAuthStore` trait onto
//! the `mcp_oauth_registrations` / `mcp_oauth_tokens` tables.

use crate::db::{
    Database, GmailDesktopBinding, McpOAuthGrantId, McpOAuthLoopbackRegistrationRow,
    McpOAuthRefreshTarget, McpOAuthRegistrationRow, McpOAuthTokenWrite, NativeOAuthGrantCandidate,
};
use crate::tools::mcp::oauth::{
    BrokerRotationSettlement, GmailDesktopManagementUpgrade, LoopbackRegistration,
    OAuthRegistrationRecord, OAuthStore, OAuthTokenRecord, OAuthTokenWrite,
};
use async_trait::async_trait;
use phoenix_core::mcp_oauth_grant::{ReadyReplacementScopeCeiling, RemovableGmailDesktopGrant};

#[cfg(all(test, target_os = "linux"))]
type RotationSavedGate = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[cfg(all(test, unix))]
type ReadySaveFailureGate = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

pub struct DbOAuthStore {
    db: Database,
    #[cfg(all(test, unix))]
    unavailable_token_read_slot: std::sync::Mutex<Option<String>>,
    #[cfg(all(test, unix))]
    ready_save_failure_gate: std::sync::Mutex<Option<ReadySaveFailureGate>>,
    #[cfg(all(test, target_os = "linux"))]
    broker_save_gate: std::sync::Mutex<Option<RotationSavedGate>>,
    #[cfg(all(test, target_os = "linux"))]
    broker_accept_gate: std::sync::Mutex<Option<RotationSavedGate>>,
    #[cfg(all(test, target_os = "linux"))]
    broker_proof_gate: std::sync::Mutex<Option<RotationSavedGate>>,
}

impl DbOAuthStore {
    pub fn new(db: Database) -> Self {
        Self {
            db,
            #[cfg(all(test, unix))]
            unavailable_token_read_slot: std::sync::Mutex::new(None),
            #[cfg(all(test, unix))]
            ready_save_failure_gate: std::sync::Mutex::new(None),
            #[cfg(all(test, target_os = "linux"))]
            broker_save_gate: std::sync::Mutex::new(None),
            #[cfg(all(test, target_os = "linux"))]
            broker_accept_gate: std::sync::Mutex::new(None),
            #[cfg(all(test, target_os = "linux"))]
            broker_proof_gate: std::sync::Mutex::new(None),
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn set_unavailable_token_read_slot(&self, slot: Option<&str>) {
        *self.unavailable_token_read_slot.lock().unwrap() = slot.map(str::to_owned);
    }

    #[cfg(all(test, unix))]
    pub(crate) fn hold_lost_ready_save_ack(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, wait) = tokio::sync::oneshot::channel();
        let (release, resume) = tokio::sync::oneshot::channel();
        assert!(self
            .ready_save_failure_gate
            .lock()
            .unwrap()
            .replace((arrived, resume))
            .is_none());
        (wait, release)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn hold_next_broker_save(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        Self::arm_gate(&self.broker_save_gate)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn hold_next_broker_acceptance(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        Self::arm_gate(&self.broker_accept_gate)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn hold_next_broker_predecessor_proof(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        Self::arm_gate(&self.broker_proof_gate)
    }

    #[cfg(all(test, target_os = "linux"))]
    fn arm_gate(
        gate: &std::sync::Mutex<Option<RotationSavedGate>>,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (ready, event) = tokio::sync::oneshot::channel();
        let (resume, wait) = tokio::sync::oneshot::channel();
        assert!(gate.lock().unwrap().replace((ready, wait)).is_none());
        (event, resume)
    }

    #[cfg(all(test, target_os = "linux"))]
    async fn pause_at_gate(gate: &std::sync::Mutex<Option<RotationSavedGate>>) {
        let gate = gate.lock().unwrap().take();
        if let Some((arrived, resume)) = gate {
            if arrived.send(()).is_ok() {
                let _ = resume.await;
            }
        }
    }
}

fn loopback_registration(row: McpOAuthLoopbackRegistrationRow) -> LoopbackRegistration {
    LoopbackRegistration {
        id: row.id,
        credentials: OAuthRegistrationRecord {
            auth_server: row.auth_server,
            redirect_uri: Some(row.redirect_uri),
            client_id: row.client_id,
            client_secret: row.client_secret,
            token_endpoint_auth_method: row.token_endpoint_auth_method,
        },
    }
}

fn registration_row(record: &OAuthRegistrationRecord) -> McpOAuthRegistrationRow {
    McpOAuthRegistrationRow {
        auth_server: record.auth_server.clone(),
        client_id: record.client_id.clone(),
        client_secret: record.client_secret.clone(),
        token_endpoint_auth_method: record.token_endpoint_auth_method.clone(),
        redirect_uri: record.redirect_uri.clone(),
    }
}

fn token_write(record: &OAuthTokenWrite) -> McpOAuthTokenWrite {
    McpOAuthTokenWrite {
        consent_request: record.consent_request.clone(),
        scope_observation: record.scope_observation,
        server_name: record.server_name.clone(),
        refresh_target: record.refresh_target.clone(),
        loopback_registration_id: record.loopback_registration_id,
        gmail_desktop_binding: record.gmail_desktop_binding,
        resource_uri: record.resource.clone(),
        scopes: record.scopes.join(" "),
        access_token: record.access_token.clone(),
        refresh_token: record.refresh_token.clone(),
        expires_at: record.expires_at,
    }
}

#[async_trait]
impl OAuthStore for DbOAuthStore {
    async fn registration(
        &self,
        auth_server: &str,
    ) -> Result<Option<OAuthRegistrationRecord>, String> {
        let row = self
            .db
            .get_mcp_oauth_registration(auth_server)
            .await
            .map_err(|e| e.to_string())?;
        Ok(row.map(|row| OAuthRegistrationRecord {
            auth_server: row.auth_server,
            client_id: row.client_id,
            client_secret: row.client_secret,
            token_endpoint_auth_method: row.token_endpoint_auth_method,
            redirect_uri: row.redirect_uri,
        }))
    }

    async fn upsert_registration(&self, record: &OAuthRegistrationRecord) -> Result<(), String> {
        self.db
            .upsert_mcp_oauth_registration(&registration_row(record))
            .await
            .map_err(|e| e.to_string())
    }

    async fn loopback_registration(
        &self,
        auth_server: &str,
        redirect_uri: &str,
    ) -> Result<Option<LoopbackRegistration>, String> {
        self.db
            .get_mcp_oauth_loopback_registration(auth_server, redirect_uri)
            .await
            .map(|row| row.map(loopback_registration))
            .map_err(|e| e.to_string())
    }

    async fn loopback_registration_by_id(&self, id: i64) -> Result<LoopbackRegistration, String> {
        self.db
            .get_mcp_oauth_loopback_registration_by_id(id)
            .await
            .map(loopback_registration)
            .map_err(|e| e.to_string())
    }

    async fn retain_loopback_registration(
        &self,
        record: &OAuthRegistrationRecord,
    ) -> Result<LoopbackRegistration, String> {
        self.db
            .retain_mcp_oauth_loopback_registration(&registration_row(record))
            .await
            .map(loopback_registration)
            .map_err(|e| e.to_string())
    }

    async fn token(&self, server_name: &str) -> Result<Option<OAuthTokenRecord>, String> {
        #[cfg(all(test, unix))]
        if self.unavailable_token_read_slot.lock().unwrap().as_deref() == Some(server_name) {
            return Err("synthetic OAuth token read unavailable".into());
        }
        let row = self
            .db
            .get_mcp_oauth_token(server_name)
            .await
            .map_err(|e| e.to_string())?;
        Ok(row.map(|row| OAuthTokenRecord {
            grant_id: row.grant_id,
            token: OAuthTokenWrite {
                consent_request: None,
                scope_observation: phoenix_core::domain::mcp_consent::ScopeObservation::Unproven,
                server_name: row.token.server_name,
                refresh_target: row.token.refresh_target,
                loopback_registration_id: row.token.loopback_registration_id,
                gmail_desktop_binding: row.token.gmail_desktop_binding,
                resource: row.token.resource_uri,
                scopes: if row.token.gmail_desktop_binding.is_some() {
                    row.token.scopes.split(' ').map(str::to_owned).collect()
                } else {
                    row.token
                        .scopes
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect()
                },
                access_token: row.token.access_token,
                refresh_token: row.token.refresh_token,
                expires_at: row.token.expires_at,
            },
        }))
    }

    async fn native_grant_candidate(
        &self,
        server_name: &str,
        resource: &str,
    ) -> Result<Option<NativeOAuthGrantCandidate>, String> {
        self.db
            .native_mcp_oauth_grant_candidate(
                server_name,
                resource,
                phoenix_time::utc_now().timestamp(),
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn ember_desktop_candidate(
        &self,
        server: &str,
        resource: &str,
        binding: GmailDesktopBinding,
        target: &McpOAuthRefreshTarget,
        scopes: &[String],
    ) -> Result<Option<NativeOAuthGrantCandidate>, String> {
        self.db
            .ember_desktop_oauth_candidate(
                server,
                resource,
                binding,
                target,
                scopes,
                phoenix_time::utc_now().timestamp(),
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn native_maintenance_candidate(
        &self,
        server_name: &str,
        resource: &str,
    ) -> Result<Option<NativeOAuthGrantCandidate>, String> {
        self.db
            .native_mcp_oauth_maintenance_candidate(
                server_name,
                resource,
                phoenix_time::utc_now().timestamp(),
            )
            .await
            .map_err(|e| e.to_string())
    }

    async fn replace_token(&self, record: &OAuthTokenWrite) -> Result<McpOAuthGrantId, String> {
        self.db
            .replace_mcp_oauth_token(&token_write(record))
            .await
            .map_err(|e| e.to_string())
    }

    async fn legacy_scope_snapshot(
        &self,
        name: &str,
        resource: &str,
        grant: McpOAuthGrantId,
    ) -> Result<Option<phoenix_core::domain::mcp_consent::LegacyScopeSnapshot>, String> {
        self.db
            .mcp_oauth_legacy_scope_snapshot(name, resource, grant)
            .await
            .map_err(|error| error.to_string())
    }

    async fn ready_replacement_grant(
        &self,
        server_name: &str,
        resource: &str,
        refresh_bound: bool,
    ) -> Result<Option<McpOAuthGrantId>, String> {
        self.db
            .native_mcp_ready_replacement_grant(server_name, resource, refresh_bound)
            .await
            .map_err(|e| e.to_string())
    }

    #[allow(clippy::too_many_arguments)]
    async fn replace_ready_token(
        &self,
        predecessor: McpOAuthGrantId,
        ceiling: ReadyReplacementScopeCeiling<'_>,
        expected_target: Option<&McpOAuthRefreshTarget>,
        registration: &OAuthRegistrationRecord,
        replacement: McpOAuthGrantId,
        record: &OAuthTokenWrite,
        can_commit: &(dyn Fn() -> bool + Sync),
    ) -> Result<bool, String> {
        let saved = self
            .db
            .replace_ready_mcp_oauth_token(
                predecessor,
                ceiling,
                expected_target,
                &registration_row(registration),
                replacement,
                &token_write(record),
                phoenix_time::utc_now().timestamp(),
                can_commit,
            )
            .await
            .map_err(|_| "could not save replacement OAuth grant".to_owned())?;
        #[cfg(all(test, unix))]
        if saved && self.ready_save_failure_gate.lock().unwrap().is_some() {
            return Err("synthetic save acknowledgment lost".into());
        }
        Ok(saved)
    }

    #[cfg(all(test, unix))]
    async fn after_ready_save_failed_for_test(&self) {
        let gate = self.ready_save_failure_gate.lock().unwrap().take();
        if let Some((arrived, resume)) = gate {
            let _ = arrived.send(());
            let _ = resume.await;
        }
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
        self.db
            .upgrade_gmail_desktop_grant(
                predecessor,
                expected_scopes,
                expected_target,
                upgrade,
                replacement,
                &token_write(token),
                phoenix_time::utc_now().timestamp(),
                can_commit,
            )
            .await
            .map_err(|_| "could not save Gmail Desktop management grant".to_owned())
    }

    async fn refresh_token(
        &self,
        predecessor: McpOAuthGrantId,
        record: &OAuthTokenWrite,
    ) -> Result<bool, String> {
        self.db
            .refresh_mcp_oauth_token(predecessor, &token_write(record))
            .await
            .map_err(|e| e.to_string())
    }

    async fn broker_scope_predecessor(
        &self,
        slot: &str,
        grant: McpOAuthGrantId,
    ) -> Result<Option<String>, String> {
        self.db
            .mcp_broker_scope_predecessor(slot, grant)
            .await
            .map_err(|_| "broker predecessor could not be read".into())
    }

    async fn refresh_broker_grant(
        &self,
        previous: &OAuthTokenRecord,
        previous_scope_text: &str,
        registration: &OAuthRegistrationRecord,
        token: &OAuthTokenWrite,
        settlement: BrokerRotationSettlement,
    ) -> Result<bool, String> {
        let staged = self
            .db
            .settle_mcp_broker_rotation(
                previous.grant_id,
                &token_write(&previous.token),
                previous_scope_text,
                &registration_row(registration),
                &token_write(token),
                settlement == BrokerRotationSettlement::BrokerHandoff,
            )
            .await
            .map_err(|_| "broker renewal could not be saved".to_owned())?;
        #[cfg(all(test, target_os = "linux"))]
        if staged && settlement == BrokerRotationSettlement::BrokerHandoff {
            Self::pause_at_gate(&self.broker_save_gate).await;
        }
        Ok(staged)
    }

    async fn retire_broker_refresh(
        &self,
        previous: &OAuthTokenRecord,
        raw_scopes: &str,
    ) -> Result<bool, String> {
        self.db
            .retire_mcp_broker_refresh(previous.grant_id, &token_write(&previous.token), raw_scopes)
            .await
            .map_err(|_| "broker refresh credential could not be retired".into())
    }

    async fn broker_predecessor_current(
        &self,
        current: &OAuthTokenRecord,
        raw_scopes: &str,
        registration: &OAuthRegistrationRecord,
    ) -> Result<bool, String> {
        let current = self
            .db
            .mcp_broker_predecessor_current(
                current.grant_id,
                &token_write(&current.token),
                raw_scopes,
                &registration_row(registration),
            )
            .await
            .map_err(|_| "broker predecessor could not be verified".to_owned())?;
        #[cfg(all(test, target_os = "linux"))]
        if current {
            Self::pause_at_gate(&self.broker_proof_gate).await;
        }
        Ok(current)
    }

    async fn accept_broker_rotation(
        &self,
        current: &OAuthTokenRecord,
        registration: &OAuthRegistrationRecord,
    ) -> Result<bool, String> {
        let accepted = self
            .db
            .accept_mcp_broker_rotation(
                current.grant_id,
                &token_write(&current.token),
                &registration_row(registration),
            )
            .await
            .map_err(|_| "broker rotation could not be accepted".to_owned())?;
        #[cfg(all(test, target_os = "linux"))]
        if accepted {
            Self::pause_at_gate(&self.broker_accept_gate).await;
        }
        Ok(accepted)
    }

    async fn approved_broker_rotation_current(
        &self,
        current: &OAuthTokenRecord,
        registration: &OAuthRegistrationRecord,
    ) -> Result<bool, String> {
        self.db
            .approved_mcp_broker_rotation_current(
                current.grant_id,
                &token_write(&current.token),
                &registration_row(registration),
            )
            .await
            .map_err(|_| "approved broker rotation could not be verified".into())
    }

    async fn delete_grant(
        &self,
        server_name: &str,
        predecessor: McpOAuthGrantId,
    ) -> Result<(), String> {
        self.db
            .delete_mcp_oauth_grant(server_name, predecessor)
            .await
            .map_err(|error| error.to_string())
    }

    async fn removable_gmail_desktop_grants(
        &self,
    ) -> Result<Vec<(String, RemovableGmailDesktopGrant)>, String> {
        self.db
            .removable_gmail_desktop_grants()
            .await
            .map_err(|error| error.to_string())
    }

    async fn remove_protected_gmail_desktop_grant(
        &self,
        server_name: &str,
        grant: RemovableGmailDesktopGrant,
    ) -> Result<bool, String> {
        self.db
            .remove_protected_gmail_desktop_grant(server_name, grant)
            .await
            .map_err(|error| error.to_string())
    }

    async fn delete_token(&self, server_name: &str) -> Result<(), String> {
        self.db
            .delete_non_management_mcp_oauth_token(server_name)
            .await
            .map_err(|e| e.to_string())
    }

    async fn record_removal(&self, name: &str) -> Result<(), String> {
        self.db
            .record_mcp_oauth_removal(name)
            .await
            .map_err(|e| e.to_string())
    }
    async fn pending_removals(&self) -> Result<Vec<String>, String> {
        self.db
            .pending_mcp_oauth_removals()
            .await
            .map_err(|e| e.to_string())
    }
    async fn cancel_removal(&self, name: &str) -> Result<(), String> {
        self.db
            .cancel_mcp_oauth_removal(name)
            .await
            .map_err(|e| e.to_string())
    }
    async fn complete_removal(&self, name: &str) -> Result<(), String> {
        self.db
            .complete_mcp_oauth_removal(name)
            .await
            .map_err(|e| e.to_string())
    }
}
