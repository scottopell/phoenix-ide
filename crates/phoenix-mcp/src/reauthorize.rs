use super::{
    configured_oauth_scopes, matches_required_grant, oauth, prepare_oauth_flow, publish_oauth_flow,
    required_sign_in, supervisor::ReadyReplacement, FlowSnapshot, HttpRouting, McpClientManager,
    McpConnectionBinding, McpOAuthGrantId, McpOAuthRefreshTarget, McpServer, NativeDispatchGuard,
    NativeOAuthGrantCandidate, NativeSlotPurpose, OAuthBearer, OAuthTokenWrite,
    RetainedOAuthRequest, SupervisorState,
};
use crate::oauth::OAuthCallbackError;
use std::{sync::Arc, time::Duration};

const CONSENT_WINDOW: Duration = Duration::from_mins(25);
/// A consent link and a non-secret receipt for matching the owner's status row.
#[derive(serde::Serialize)]
pub struct ReadyReauthorizationStart {
    pub authorization_url: String,
    pub attempt_id: uuid::Uuid,
}

/// Bounded reasons a ready sign-in could not be started; never provider text.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadyReauthorizationStartError {
    ConnectionUnavailable,
    ProviderScopeConflict,
    StartFailed,
}

fn check_consent_scope(
    url: &str,
    expected: &[String],
) -> Result<(), ReadyReauthorizationStartError> {
    let url = reqwest::Url::parse(url).map_err(|_| ReadyReauthorizationStartError::StartFailed)?;
    let mut scopes = url
        .query_pairs()
        .filter(|(key, _)| key.eq_ignore_ascii_case("scope"));
    if scopes
        .next()
        .is_some_and(|(key, value)| key == "scope" && value == expected.join(" "))
        && scopes.next().is_none()
    {
        Ok(())
    } else {
        Err(ReadyReauthorizationStartError::ProviderScopeConflict)
    }
}

#[derive(Clone)]
pub(super) struct ReadyReauthorization {
    pub(super) login_expired: bool,
    binding: McpConnectionBinding,
    attempt_id: uuid::Uuid,
    predecessor: McpOAuthGrantId,
    scopes: Vec<String>,
    loopback_registration_id: Option<i64>,
    claimed: bool,
    invalidated: tokio_util::sync::CancellationToken,
    expires_at: Option<phoenix_time::timer::Instant>,
}

fn allowed_scopes(granted: &[String], ceiling: &[String], configured: &[String]) -> bool {
    !granted.is_empty()
        && granted
            .iter()
            .all(|s| oauth::is_exact_scope_token(s) && ceiling.contains(s))
        && configured.iter().all(|s| granted.contains(s))
}

impl McpClientManager {
    pub(super) fn ready_reauthorization_attempt_id(
        &self,
        name: &str,
        handle: &super::SupervisorHandle,
        epoch: u64,
    ) -> Option<uuid::Uuid> {
        self.oauth
            .pending
            .lock()
            .unwrap()
            .get(name)?
            .ready_reauthorization
            .as_ref()?
            .pending_id_on(handle, epoch)
    }

    pub(super) async fn ready_reauthorization_target(
        &self,
        name: &str,
    ) -> Option<ReadyReauthorization> {
        if self.oauth.pending.lock().unwrap().contains_key(name) {
            return None;
        }
        let binding = self.bind_connection(name).await.ok()?;
        let predecessor = self.current_replacement_predecessor(&binding).await?;
        let saved = self.oauth.store().token(name).await.ok()??;
        let login_expired = saved.is_expired();
        let scopes = saved.token.scopes;
        if saved.grant_id != predecessor
            || saved.token.refresh_target.is_some()
            || !allowed_scopes(&scopes, &scopes, configured_oauth_scopes(&binding.config))
        {
            return None;
        }
        let expires_at = super::oauth_config(&binding.config)
            .and_then(|config| config.callback.as_ref())
            .is_none()
            .then(|| phoenix_time::timer::Instant::now() + CONSENT_WINDOW);
        Some(ReadyReauthorization {
            login_expired,
            binding,
            attempt_id: uuid::Uuid::new_v4(),
            predecessor,
            scopes,
            loopback_registration_id: saved.token.loopback_registration_id,
            claimed: false,
            invalidated: tokio_util::sync::CancellationToken::new(),
            expires_at,
        })
    }

    /// Start an owner-requested browser flow without changing the serving connection.
    ///
    /// # Errors
    /// Returns a bounded error when the target is ineligible, changes, or sign-in cannot start.
    ///
    /// # Panics
    /// Panics if the internal OAuth pending-flow lock is poisoned.
    pub async fn begin_ready_reauthorization(
        self: &Arc<Self>,
        name: &str,
    ) -> Result<ReadyReauthorizationStart, ReadyReauthorizationStartError> {
        use ReadyReauthorizationStartError::{ConnectionUnavailable, StartFailed};
        let target = self
            .ready_reauthorization_target(name)
            .await
            .ok_or(ConnectionUnavailable)?;
        let (mut flow, url) = phoenix_time::timer::timeout(
            super::CONNECT_TIMEOUT,
            prepare_oauth_flow(
                &self.oauth,
                name,
                &target.binding.config,
                None,
                Vec::new(),
                Some(RetainedOAuthRequest {
                    scopes: target.scopes.clone(),
                    loopback_registration_id: target.loopback_registration_id,
                }),
            ),
        )
        .await
        .map_err(|_| StartFailed)?
        .map_err(|_| StartFailed)?;
        check_consent_scope(&url, &target.scopes)?;
        let gate = self.oauth.mutation_gate(name);
        let _serial = gate.lock().await;
        let availability = self.oauth.ready_availability_gate(name);
        let _availability = availability.lock().await;
        let current = self
            .ready_reauthorization_target(name)
            .await
            .ok_or(ConnectionUnavailable)?;
        if !target.same_target(&current) {
            return Err(ConnectionUnavailable);
        }
        let nonce = flow.state_nonce.clone();
        let mut snapshots = current.binding.handle.subscribe();
        let epoch = current.binding.epoch;
        let deadline = current.expires_at;
        let attempt_id = current.attempt_id;
        let invalidated = current.invalidated.clone();
        flow.ready_reauthorization = Some(current);
        publish_oauth_flow(&self.oauth, name, flow)
            .await
            .map_err(|_| StartFailed)?;
        let manager = Arc::downgrade(self);
        tokio::spawn(async move {
            let superseded = async {
                loop {
                    let snapshot = snapshots.borrow_and_update().clone();
                    if snapshot.epoch != epoch
                        || !snapshot.is_ready()
                        || snapshots.changed().await.is_err()
                    {
                        return;
                    }
                }
            };
            tokio::select! {
                () = superseded => {},
                () = invalidated.cancelled() => {},
                () = async {
                    if let Some(deadline) = deadline {
                        phoenix_time::timer::sleep_until(deadline).await;
                    } else {
                        // The existing loopback listener owns both acceptance and completion grace.
                        std::future::pending::<()>().await;
                    }
                } => {},
            }
            if let Some(manager) = manager.upgrade() {
                let _ = manager
                    .cancel_oauth_authorization(&nonce, super::OAuthCancellation::ReadyAttemptEnded)
                    .await;
            }
        });
        Ok(ReadyReauthorizationStart {
            authorization_url: url,
            attempt_id,
        })
    }

    // A callback owns the attempt independently of the browser request lifetime.
    pub(super) async fn complete_ready_reauthorization(
        self: &Arc<Self>,
        nonce: &str,
        code: &str,
        iss: Option<&str>,
    ) -> Option<Result<super::CompletedOAuthAuthorization, OAuthCallbackError>> {
        let (name, flow, target) = {
            let mut flows = self.oauth.pending.lock().unwrap();
            let (name, pending) = flows
                .iter_mut()
                .find(|(_, flow)| flow.state_nonce == nonce)?;
            pending.ready_reauthorization.as_ref()?;
            if let Err(error) = pending.validate_callback_issuer(iss) {
                return Some(Err(error));
            }
            let flow = pending.snapshot();
            let target = pending.ready_reauthorization.as_mut()?;
            if target.claimed || target.invalidated.is_cancelled() {
                return Some(Err(OAuthCallbackError::Superseded));
            }
            target.claimed = true;
            let target = target.clone();
            (name.clone(), flow, target)
        };
        let manager = Arc::clone(self);
        let nonce = nonce.to_string();
        let code = code.to_string();
        let result = tokio::spawn(async move {
            let result = manager
                .finish_ready_reauthorization(&name, &nonce, &code, flow, target)
                .await;
            if result.is_err() {
                let _ = manager
                    .cancel_oauth_authorization(&nonce, super::OAuthCancellation::ReadyAttemptEnded)
                    .await;
            }
            result.map(
                |(grant_id, connection)| super::CompletedOAuthAuthorization {
                    server_name: name,
                    native_grant_id: Some(grant_id),
                    connection,
                },
            )
        })
        .await
        .unwrap_or(Err(OAuthCallbackError::ReadyOutcomeUnknown));
        Some(result)
    }

    async fn finish_ready_reauthorization(
        self: &Arc<Self>,
        name: &str,
        nonce: &str,
        code: &str,
        flow: FlowSnapshot,
        target: ReadyReauthorization,
    ) -> Result<(McpOAuthGrantId, super::OAuthCompletionConnection), OAuthCallbackError> {
        let binding = &target.binding;
        if !self.ready_attempt_current(name, nonce, &target).await {
            return Err(OAuthCallbackError::Superseded);
        }
        let response = flow.exchange_ordinary(code).await?;
        if !response.exact_scope_encoding {
            return Err(OAuthCallbackError::GrantValidation);
        }
        let registration = flow.registration.credentials().clone();
        let record = OAuthTokenWrite {
            server_name: name.to_owned(),
            refresh_target: Some(McpOAuthRefreshTarget {
                issuer: flow.issuer,
                token_endpoint: flow.token_endpoint,
                client_id: registration.client_id.clone(),
            }),
            resource: flow.resource,
            loopback_registration_id: flow.registration.loopback_id(),
            gmail_desktop_binding: None,
            scopes: response.scopes.unwrap_or(flow.scopes),
            access_token: response.access_token,
            refresh_token: response.refresh_token,
            expires_at: response.expires_at,
        };
        if !allowed_scopes(
            &record.scopes,
            &target.scopes,
            configured_oauth_scopes(&binding.config),
        ) || record.expires_at <= oauth::now_unix()
            || required_sign_in(&binding.config).is_some_and(|config| {
                super::oauth_resource_url(&binding.config)
                    .is_none_or(|url| !matches_required_grant(config, url, &record))
            })
        {
            return Err(OAuthCallbackError::GrantValidation);
        }

        let replacement = McpOAuthGrantId::generate();
        let candidate = McpServer::connect_with_routing(
            name,
            binding.config.clone(),
            Arc::clone(&self.pending_oauth_urls),
            Arc::new(std::sync::RwLock::new(Some(OAuthBearer::expiring(
                record.access_token.clone(),
                replacement,
                record.expires_at,
            )))),
            HttpRouting::Prepare,
        )
        .await
        .map_err(|_| OAuthCallbackError::ReadyHandshake)?;
        let guard = {
            let manager = Arc::clone(self);
            let name = name.to_owned();
            let nonce = nonce.to_owned();
            let target = target.clone();
            NativeDispatchGuard {
                grant: replacement,
                verify: Arc::new(move || {
                    let (manager, name, nonce, target) = (
                        Arc::clone(&manager),
                        name.clone(),
                        nonce.clone(),
                        target.clone(),
                    );
                    Box::pin(async move {
                        Ok(manager.ready_attempt_current(&name, &nonce, &target).await)
                    })
                }),
            }
        };
        if !matches!(
            phoenix_time::timer::timeout(
                super::CONNECT_TIMEOUT,
                candidate.handshake_guarded(Some(&guard))
            )
            .await,
            Ok(Ok(()))
        ) {
            Self::discard_ready_candidate(candidate).await;
            return Err(OAuthCallbackError::ReadyHandshake);
        }
        let connection = self
            .cut_over_ready_reauthorization(
                name,
                nonce,
                target,
                replacement,
                record,
                registration,
                candidate,
            )
            .await?;
        Ok((replacement, connection))
    }

    async fn ready_attempt_current(
        &self,
        name: &str,
        nonce: &str,
        target: &ReadyReauthorization,
    ) -> bool {
        let binding = &target.binding;
        if target.invalidated.is_cancelled()
            || target
                .expires_at
                .is_some_and(|deadline| deadline <= phoenix_time::timer::Instant::now())
            || self.disabled_servers.read().await.contains(name)
            || !self
                .oauth
                .pending
                .lock()
                .unwrap()
                .get(name)
                .is_some_and(|flow| {
                    flow.state_nonce == nonce && flow.ready_reauthorization.is_some()
                })
        {
            return false;
        }
        self.current_replacement_predecessor(binding).await == Some(target.predecessor)
    }

    async fn current_replacement_predecessor(
        &self,
        binding: &McpConnectionBinding,
    ) -> Option<McpOAuthGrantId> {
        let name = &binding.server_name;
        let config = &binding.config;
        super::oauth_config(config)?;
        if super::gmail_desktop_mode(config) != super::GmailDesktopMode::Off {
            return None;
        }
        let resource = oauth::canonical_resource(super::oauth_resource_url(config)?);
        let id = self
            .oauth
            .store()
            .legacy_replacement_grant(name, &resource)
            .await
            .ok()??;
        let snapshot = self
            .native_slot_access()
            .current_native_snapshot(
                &self.oauth,
                name,
                config,
                binding.handle.incarnation,
                binding.epoch,
            )
            .await?;
        let SupervisorState::Ready(old) = snapshot.state else {
            return None;
        };
        old.matches_replacement_predecessor(id).then_some(id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn cut_over_ready_reauthorization(
        self: &Arc<Self>,
        name: &str,
        nonce: &str,
        target: ReadyReauthorization,
        replacement: McpOAuthGrantId,
        record: OAuthTokenWrite,
        registration: oauth::OAuthRegistrationRecord,
        candidate: McpServer,
    ) -> Result<super::OAuthCompletionConnection, OAuthCallbackError> {
        let gate = self.oauth.mutation_gate(name);
        let serial = gate.lock_owned().await;
        let availability = self.oauth.ready_availability_gate(name);
        let enabled = availability.lock().await;
        let handle = target.binding.handle.clone();
        let epoch = target.binding.epoch;
        let predecessor = target.predecessor;
        let reset = Arc::clone(&candidate.session_reset);
        let resource = record.resource.clone();
        let commit = {
            let manager = Arc::clone(self);
            let name = name.to_owned();
            let nonce = nonce.to_owned();
            Box::pin(async move {
                if !manager.ready_attempt_current(&name, &nonce, &target).await
                    || record.expires_at <= oauth::now_unix()
                {
                    return Ok(false);
                }
                let saved = manager
                    .oauth
                    .store()
                    .replace_legacy_token(
                        predecessor,
                        &target.scopes,
                        &registration,
                        replacement,
                        &record,
                    )
                    .await?;
                if saved {
                    manager.cancel_pending_oauth_flow(&name).await;
                    manager
                        .oauth
                        .unpersisted_refresh_tokens
                        .lock()
                        .unwrap()
                        .remove(&name);
                }
                Ok(saved)
            })
        };
        let outcome = handle
            .replace_ready(epoch, predecessor, candidate, commit)
            .await;
        drop(enabled);
        drop(serial);
        match outcome {
            Ok(ReadyReplacement::Published(_epoch)) => {
                self.observe_session_reset(name.to_owned(), &handle, reset, None);
                Ok(super::OAuthCompletionConnection::Normal)
            }
            Ok(ReadyReplacement::Refused(candidate)) => {
                Self::discard_ready_candidate(candidate).await;
                Err(OAuthCallbackError::Superseded)
            }
            Ok(ReadyReplacement::SessionConflict(candidate)) => {
                Self::discard_ready_candidate(candidate).await;
                Err(OAuthCallbackError::ReadyHandshake)
            }
            Ok(ReadyReplacement::SaveFailed(candidate)) => {
                Self::discard_ready_candidate(candidate).await;
                Err(OAuthCallbackError::Persistence)
            }
            Ok(ReadyReplacement::CommittedButUnavailable(candidate, failed_epoch)) => {
                Self::discard_ready_candidate(candidate).await;
                self.recover_committed_reauthorization(name, handle, failed_epoch, replacement);
                Ok(super::OAuthCompletionConnection::ReadyReconnect)
            }
            Err(_) => {
                match self
                    .oauth
                    .store()
                    .native_maintenance_candidate(name, &resource)
                    .await
                {
                    Ok(Some(NativeOAuthGrantCandidate::RefreshBound(id))) if id == replacement => {
                        Ok(super::OAuthCompletionConnection::ReadyReconnect)
                    }
                    _ => Err(OAuthCallbackError::ReadyOutcomeUnknown),
                }
            }
        }
    }

    fn recover_committed_reauthorization(
        self: &Arc<Self>,
        name: &str,
        handle: super::SupervisorHandle,
        failed_epoch: u64,
        replacement: McpOAuthGrantId,
    ) {
        let manager = Arc::clone(self);
        let name = name.to_owned();
        self.track_background_task(tokio::spawn(async move {
            let gate = manager.oauth.mutation_gate(&name);
            let serial = gate.lock().await;
            let snapshot = handle.snapshot();
            if snapshot.epoch != failed_epoch || !matches!(snapshot.state, SupervisorState::Failed)
                || !matches!(manager.native_slot_access().current_candidate(
                    &name, &snapshot.config, handle.incarnation, failed_epoch, NativeSlotPurpose::Maintenance,
                ).await, Some((NativeOAuthGrantCandidate::RefreshBound(id), _)) if id == replacement)
            { return; }
            let Ok(epoch) = handle.reconfigure_from_source(snapshot.config.clone(), Some(true)).await else { return; };
            drop(serial);
            let _ = manager.connect_actor_owned(
                &name, &snapshot.config, &handle, epoch,
                super::OAuthHandshakeAction::Pinned(
                    super::NativeGrantPin { id: replacement, audience: super::NativeGrantAudience::Named },
                    super::PinnedRecoveryStep::Reconnect,
                ), None,
            ).await;
        }));
    }

    async fn discard_ready_candidate(candidate: McpServer) {
        if candidate.transport.shutdown_pinned().await.is_err() {
            tracing::warn!("Unpublished MCP OAuth candidate could not be retired");
        }
    }
}

impl ReadyReauthorization {
    pub(super) fn pending_id_on(
        &self,
        handle: &super::SupervisorHandle,
        epoch: u64,
    ) -> Option<uuid::Uuid> {
        (self.binding.handle.same_actor(handle)
            && self.binding.epoch == epoch
            && !self.invalidated.is_cancelled()
            && self
                .expires_at
                .is_none_or(|deadline| deadline > phoenix_time::timer::Instant::now()))
        .then_some(self.attempt_id)
    }

    pub(super) fn is_claimed(&self) -> bool {
        self.claimed
    }

    pub(super) fn invalidate(&self) {
        self.invalidated.cancel();
    }

    fn same_target(&self, other: &Self) -> bool {
        self.binding.handle.same_actor(&other.binding.handle)
            && self.binding.epoch == other.binding.epoch
            && self.binding.config == other.binding.config
            && self.predecessor == other.predecessor
            && self.scopes == other.scopes
            && self.loopback_registration_id == other.loopback_registration_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn finished_listener_status_cleanup_preserves_a_claimed_ready_callback() {
        let manager = McpClientManager::new();
        let config = super::super::McpServerConfig::Stdio {
            command: "unused".into(),
            args: Vec::new(),
            env: std::collections::HashMap::new(),
            tool_call_timeout: super::super::DEFAULT_TOOL_CALL_TIMEOUT,
        };
        let binding = McpConnectionBinding {
            server_name: "fixture".into(),
            handle: super::super::SupervisorHandle::connecting(config.clone()),
            epoch: 0,
            config: config.clone(),
            native_grant: None,
        };
        let mut finished = tokio::spawn(std::future::ready(()));
        (&mut finished).await.unwrap();
        manager
            .oauth
            .loopback_listeners
            .lock()
            .unwrap()
            .insert("fixture".into(), finished);
        manager.oauth.pending.lock().unwrap().insert(
            "fixture".into(),
            super::super::PendingAuthFlow {
                ready_reauthorization: Some(ReadyReauthorization {
                    login_expired: false,
                    binding,
                    attempt_id: uuid::Uuid::new_v4(),
                    predecessor: McpOAuthGrantId::generate(),
                    scopes: vec!["read".into()],
                    loopback_registration_id: None,
                    claimed: true,
                    invalidated: tokio_util::sync::CancellationToken::new(),
                    expires_at: None,
                }),
                owner: None,
                config,
                www_authenticate: None,
                state_nonce: "fixture-nonce".into(),
                pkce_verifier: "fixture-verifier".into(),
                redirect_uri: "http://localhost:3118/callback".into(),
                token_endpoint: "https://auth.example/token".into(),
                issuer: "https://auth.example".into(),
                iss_required: false,
                registration: super::super::Registration::Shared(oauth::OAuthRegistrationRecord {
                    auth_server: "https://auth.example".into(),
                    client_id: "fixture".into(),
                    client_secret: None,
                    token_endpoint_auth_method: "none".into(),
                    redirect_uri: None,
                }),
                resource: "https://mcp.example".into(),
                scopes: vec!["read".into()],
            },
        );
        manager.status().await;
        assert!(manager
            .oauth
            .pending
            .lock()
            .unwrap()
            .get("fixture")
            .is_some());
        manager
            .cancel_oauth_authorization(
                "fixture-nonce",
                super::super::OAuthCancellation::ReadyAttemptEnded,
            )
            .await
            .unwrap();
        assert!(manager.oauth.pending.lock().unwrap().is_empty());
        assert!(manager.oauth.loopback_listeners.lock().unwrap().is_empty());
    }
}
